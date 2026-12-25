use super::*;

impl Store {
    /// Store a bounded observation proposal outside canonical memory. This
    /// path intentionally never calls `bump_memory_revision` and therefore
    /// cannot invalidate or populate the durable-memory recall cache.
    pub fn propose_memory_candidate(
        &self,
        input: &ObservationCandidateInput,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<ObservationCandidate> {
        let validated = observation::validate_input(input)?;
        let observation_kind = validated.observation_kind;
        let content_type = validated.content_type;
        let retention_tier = validated.retention_tier;
        let scope = validated.scope;
        let sensitivity = validated.sensitivity;
        let acl = validated.acl;
        let provenance = validated.provenance;
        let expires_at = validated.expires_at;
        anyhow::ensure!(
            sensitivity == observation::CandidateSensitivity::Normal,
            "candidate rejected: sensitive observations require explicit review and are not accepted by the bounded capture path"
        );
        anyhow::ensure!(
            scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global candidate scope requires owner authorization"
        );
        anyhow::ensure!(
            scope != memory::MemoryScope::Session,
            "session candidate scope requires a session identity binding and is not yet supported"
        );
        anyhow::ensure!(
            !principal_id.trim().is_empty(),
            "candidate principal is required"
        );
        anyhow::ensure!(
            owner || acl_allows(&acl, principal_acl),
            "candidate ACL denied"
        );
        self.expire_memory_candidates()?;
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        if let Some(dedupe_key) = input.dedupe_key.as_deref()
            && let Some(existing) = transaction
                .query_row(
                    "SELECT id,observation_kind,content_type,retention_tier,scope,created_by,project,title,content,
                            source,source_id,dedupe_key,confidence,importance,sensitivity,status,acl_json,
                            provenance_json,expires_at,rejection_reason,created_at,updated_at
                     FROM memory_candidates
                     WHERE project=?1 AND scope=?2 AND created_by=?3 AND dedupe_key=?4",
                    params![input.project, scope.as_str(), principal_id, dedupe_key],
                    observation_candidate_from_row,
                )
                .optional()?
        {
            anyhow::ensure!(
                existing.status == "pending"
                    && existing.observation_kind == observation_kind.as_str()
                    && existing.content_type == content_type.as_str()
                    && existing.retention_tier == retention_tier.as_str()
                    && existing.scope == scope.as_str()
                    && existing.title == input.title
                    && existing.content == input.content
                    && existing.source == input.source
                    && existing.source_id == input.source_id
                    && existing.confidence == input.confidence
                    && existing.importance == input.importance
                    && existing.sensitivity == sensitivity.as_str()
                    && existing.acl == acl
                    && existing.provenance == provenance
                    && existing.expires_at == expires_at,
                "candidate dedupe key already belongs to a different proposal"
            );
            transaction.commit()?;
            return Ok(existing);
        }
        let active_count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM memory_candidates
             WHERE project=?1 AND status='pending' AND julianday(expires_at)>julianday(?2)",
            params![input.project, now],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            active_count < observation::MAX_CANDIDATES_PER_PROJECT as i64,
            "candidate limit reached for project; review, cancel, or expire pending observations"
        );
        // The text range uses idx_memory_candidates_creator_recent; it starts
        // a minute early so rows written with another RFC 3339 precision are
        // not missed, and julianday() keeps the exact one-hour boundary.
        let recent_floor = (Utc::now() - chrono::Duration::minutes(61))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let recent_count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM memory_candidates
             WHERE created_by=?1 AND created_at>=?3
               AND julianday(created_at)>=julianday(?2,'-1 hour')",
            params![principal_id, now, recent_floor],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            recent_count < observation::MAX_CANDIDATES_PER_PRINCIPAL_PER_HOUR as i64,
            "candidate rate limit reached; retry after the bounded review window"
        );
        let id = uuid::Uuid::new_v4().to_string();
        transaction.execute(
            "INSERT INTO memory_candidates(
               id,observation_kind,content_type,retention_tier,scope,created_by,project,title,content,
               source,source_id,dedupe_key,confidence,importance,sensitivity,status,acl_json,
               provenance_json,expires_at,rejection_reason,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,'pending',?16,?17,?18,NULL,?19,?19)",
            params![
                id,
                observation_kind.as_str(),
                content_type.as_str(),
                retention_tier.as_str(),
                scope.as_str(),
                principal_id,
                input.project,
                input.title,
                input.content,
                input.source,
                input.source_id,
                input.dedupe_key,
                f64::from(input.confidence),
                f64::from(input.importance),
                sensitivity.as_str(),
                serde_json::to_string(&acl)?,
                serde_json::to_string(&provenance)?,
                expires_at,
                now,
            ],
        )?;
        transaction.commit()?;
        self.memory_candidate(&id).and_then(|candidate| {
            candidate.ok_or_else(|| anyhow::anyhow!("candidate disappeared after commit"))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_memory_candidates(
        &self,
        project: Option<&str>,
        observation_kind: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Vec<ObservationCandidate>> {
        let page = self.query_memory_candidates(
            project,
            observation_kind,
            scope,
            limit,
            principal_id,
            principal_acl,
            owner,
            observation::MAX_CANDIDATE_LIST_LIMIT,
        )?;
        anyhow::ensure!(
            !page.truncated,
            "memory candidate list was truncated; narrow the project or scope filter"
        );
        Ok(page.candidates)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn list_memory_candidate_reviews(
        &self,
        project: Option<&str>,
        observation_kind: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        query: Option<&str>,
        status: Option<&str>,
    ) -> Result<BoundedMemoryCandidates<MemoryCandidateReview>> {
        self.expire_memory_candidates()?;
        let requested_limit = limit.clamp(1, observation::MAX_CANDIDATE_REVIEW_LIMIT);
        let normalized_query = query.map(str::trim).filter(|value| !value.is_empty());
        if let Some(value) = normalized_query {
            anyhow::ensure!(value.len() <= 256, "candidate search exceeds 256 bytes");
            anyhow::ensure!(
                !value.chars().any(char::is_control),
                "candidate search contains control characters"
            );
        }
        if let Some(value) = status {
            anyhow::ensure!(
                matches!(
                    value,
                    "pending"
                        | "approved"
                        | "auto-retained"
                        | "rejected"
                        | "expired"
                        | "failed"
                        | "dead-letter"
                ),
                "unsupported candidate review status"
            );
        }
        let normalized_kind = observation_kind
            .map(observation::ObservationKind::parse)
            .transpose()?
            .map(|kind| kind.as_str().to_string());
        let normalized_scope = scope
            .map(memory::MemoryScope::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        if normalized_scope.as_deref() == Some("owner-global") && !owner {
            bail!("owner-global candidate scope requires owner authorization");
        }
        let search_pattern = normalized_query.map(|value| {
            let escaped = value
                .to_lowercase()
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{escaped}%")
        });
        let acl_json = serde_json::to_string(principal_acl)?;
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT c.id,c.observation_kind,c.content_type,c.retention_tier,c.scope,c.created_by,c.project,c.title,c.content,
                    c.source,c.source_id,c.dedupe_key,c.confidence,c.importance,c.sensitivity,c.status,c.acl_json,
                    c.provenance_json,c.expires_at,c.rejection_reason,c.created_at,c.updated_at,
                    j.status,j.decision,j.classification,j.policy_version,j.attempts,j.memory_id,j.last_error,j.updated_at,
                    j.reason_code,j.explanation,j.supporting_memory_ids_json
             FROM memory_candidates c
             LEFT JOIN memory_consolidation_jobs j ON j.id=(
               SELECT latest.id FROM memory_consolidation_jobs latest
               WHERE latest.candidate_id=c.id ORDER BY latest.updated_at DESC,latest.id DESC LIMIT 1)
             WHERE (?1 IS NULL OR c.project=?1)
               AND (?2 IS NULL OR c.observation_kind=?2)
               AND (?3 IS NULL OR c.scope=?3)
               AND (?4 OR c.scope<>'owner-global')
               AND (c.scope<>'principal' OR c.created_by=?5)
               AND (json_array_length(c.acl_json)=0 OR EXISTS(
                 SELECT 1 FROM json_each(?6) principal_acl
                 WHERE principal_acl.value='*' OR EXISTS(
                   SELECT 1 FROM json_each(c.acl_json) candidate_acl
                   WHERE candidate_acl.value=principal_acl.value)))
               AND (?7 IS NULL OR cortana_lower(c.title) LIKE ?7 ESCAPE '\\'
                    OR cortana_lower(c.content) LIKE ?7 ESCAPE '\\'
                    OR cortana_lower(c.project) LIKE ?7 ESCAPE '\\'
                    OR cortana_lower(c.source) LIKE ?7 ESCAPE '\\')
               AND (?8 IS NULL OR ?8=(CASE
                    WHEN c.status='expired' THEN 'expired'
                    WHEN c.status='accepted' AND j.decision='auto-retain' THEN 'auto-retained'
                    WHEN c.status='accepted' THEN 'approved'
                    WHEN c.status IN ('cancelled','rejected','redacted') THEN 'rejected'
                    WHEN j.status='dead-letter' THEN 'dead-letter'
                    WHEN j.status='retry' THEN 'failed'
                    ELSE 'pending' END))
             ORDER BY c.created_at DESC,c.id DESC LIMIT ?9",
        )?;
        let rows = statement.query_map(
            params![
                project,
                normalized_kind.as_deref(),
                normalized_scope.as_deref(),
                owner,
                principal_id,
                acl_json,
                search_pattern.as_deref(),
                status,
                i64::try_from(requested_limit.saturating_add(1)).unwrap_or(i64::MAX),
            ],
            |row| {
                let candidate = observation_candidate_from_row(row)?;
                let consolidation = row
                    .get::<_, Option<String>>(22)?
                    .map(|job_status| {
                        Ok::<ConsolidationJobReview, rusqlite::Error>(ConsolidationJobReview {
                            status: job_status,
                            decision: row.get(23)?,
                            classification: row.get(24)?,
                            policy_version: row.get(25)?,
                            attempts: row.get(26)?,
                            memory_id: row.get(27)?,
                            last_error: row.get(28)?,
                            updated_at: row.get(29)?,
                            reason_code: row.get(30)?,
                            explanation: row.get(31)?,
                            supporting_memory_ids: row
                                .get::<_, Option<String>>(32)?
                                .map(|value| serde_json::from_str(&value))
                                .transpose()
                                .map_err(|error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        32,
                                        Type::Text,
                                        Box::new(error),
                                    )
                                })?
                                .unwrap_or_default(),
                        })
                    })
                    .transpose()?;
                Ok(MemoryCandidateReview {
                    candidate,
                    consolidation,
                })
            },
        )?;
        let mut reviews = Vec::new();
        let mut response_bytes = CANDIDATE_PAGE_RESPONSE_OVERHEAD_BYTES;
        let mut truncated = false;
        for row in rows {
            let review = row?;
            if reviews.len() == requested_limit {
                truncated = true;
                break;
            }
            let bytes = serde_json::to_vec(&review)?.len().saturating_add(1);
            if response_bytes.saturating_add(bytes) > observation::MAX_CANDIDATE_RESPONSE_BYTES {
                truncated = true;
                break;
            }
            response_bytes = response_bytes.saturating_add(bytes);
            reviews.push(review);
        }
        Ok(BoundedMemoryCandidates {
            candidates: reviews,
            truncated,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn export_memory_candidates(
        &self,
        project: Option<&str>,
        observation_kind: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Vec<ObservationCandidate>> {
        let page = self.export_memory_candidates_page(
            project,
            observation_kind,
            scope,
            limit,
            principal_id,
            principal_acl,
            owner,
        )?;
        anyhow::ensure!(
            !page.truncated,
            "memory candidate export was truncated; narrow the project or scope filter"
        );
        Ok(page.candidates)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn export_memory_candidates_page(
        &self,
        project: Option<&str>,
        observation_kind: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<BoundedMemoryCandidates<ObservationCandidate>> {
        self.query_memory_candidates(
            project,
            observation_kind,
            scope,
            limit,
            principal_id,
            principal_acl,
            owner,
            observation::MAX_CANDIDATE_EXPORT_LIMIT,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn query_memory_candidates(
        &self,
        project: Option<&str>,
        observation_kind: Option<&str>,
        scope: Option<&str>,
        limit: usize,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        max_limit: usize,
    ) -> Result<BoundedMemoryCandidates<ObservationCandidate>> {
        self.expire_memory_candidates()?;
        let requested_limit = limit.clamp(1, max_limit);
        let normalized_kind = observation_kind
            .map(observation::ObservationKind::parse)
            .transpose()?
            .map(|kind| kind.as_str().to_string());
        let normalized_scope = scope
            .map(memory::MemoryScope::parse)
            .transpose()?
            .map(|value| value.as_str().to_string());
        if normalized_scope.as_deref() == Some("owner-global") && !owner {
            bail!("owner-global candidate scope requires owner authorization");
        }
        let connection = self.reader();
        let acl_json = serde_json::to_string(principal_acl)?;
        let mut statement = connection.prepare(
            "SELECT id,observation_kind,content_type,retention_tier,scope,created_by,project,title,content,
                    source,source_id,dedupe_key,confidence,importance,sensitivity,status,acl_json,
                    provenance_json,expires_at,rejection_reason,created_at,updated_at
             FROM memory_candidates
             WHERE (?1 IS NULL OR project=?1)
               AND (?2 IS NULL OR observation_kind=?2)
               AND (?3 IS NULL OR scope=?3)
               AND (?4 OR scope<>'owner-global')
               AND (scope<>'principal' OR created_by=?5)
               AND (json_array_length(acl_json)=0 OR EXISTS(
                 SELECT 1 FROM json_each(?6) principal_acl
                 WHERE principal_acl.value='*' OR EXISTS(
                   SELECT 1 FROM json_each(acl_json) candidate_acl
                   WHERE candidate_acl.value=principal_acl.value)))
             ORDER BY created_at DESC,id DESC LIMIT ?7",
        )?;
        let rows = statement.query_map(
            params![
                project,
                normalized_kind.as_deref(),
                normalized_scope.as_deref(),
                owner,
                principal_id,
                acl_json,
                i64::try_from(requested_limit.saturating_add(1)).unwrap_or(i64::MAX),
            ],
            observation_candidate_from_row,
        )?;
        let mut result = Vec::new();
        let mut response_bytes = CANDIDATE_PAGE_RESPONSE_OVERHEAD_BYTES;
        let mut truncated = false;
        for row in rows {
            let candidate = row?;
            if result.len() == requested_limit {
                truncated = true;
                break;
            }
            let candidate_bytes = serde_json::to_vec(&candidate)?.len().saturating_add(1);
            if response_bytes.saturating_add(candidate_bytes)
                > observation::MAX_CANDIDATE_RESPONSE_BYTES
            {
                truncated = true;
                break;
            }
            response_bytes = response_bytes.saturating_add(candidate_bytes);
            result.push(candidate);
        }
        Ok(BoundedMemoryCandidates {
            candidates: result,
            truncated,
        })
    }

    pub fn memory_candidate(&self, id: &str) -> Result<Option<ObservationCandidate>> {
        let connection = self.reader();
        connection
            .query_row(
                "SELECT id,observation_kind,content_type,retention_tier,scope,created_by,project,title,content,
                        source,source_id,dedupe_key,confidence,importance,sensitivity,status,acl_json,
                        provenance_json,expires_at,rejection_reason,created_at,updated_at
                 FROM memory_candidates WHERE id=?1",
                [id],
                observation_candidate_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Classify a visible pending candidate against canonical memory without
    /// mutating either table or advancing `memory_revision`.
    pub fn classify_memory_candidate(
        &self,
        id: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<CandidateClassification> {
        self.expire_memory_candidates()?;
        let candidate = self
            .memory_candidate(id)?
            .ok_or_else(|| anyhow::anyhow!("memory candidate not found"))?;
        self.classify_loaded_memory_candidate(&candidate, principal_id, principal_acl, owner)
    }

    /// Classify a candidate the caller has already loaded (after expiring
    /// stale candidates), so consolidation does not repeat both steps.
    fn classify_loaded_memory_candidate(
        &self,
        candidate: &ObservationCandidate,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<CandidateClassification> {
        anyhow::ensure!(
            owner || acl_allows(&candidate.acl, principal_acl),
            "candidate ACL denied"
        );
        anyhow::ensure!(
            candidate.sensitivity == observation::CandidateSensitivity::Normal.as_str(),
            "sensitive candidates require explicit review and cannot be classified"
        );
        let scope = memory::MemoryScope::parse(&candidate.scope)?;
        anyhow::ensure!(
            scope != memory::MemoryScope::Principal
                || candidate.created_by == principal_id
                || owner,
            "candidate ACL denied"
        );
        if scope == memory::MemoryScope::OwnerGlobal {
            anyhow::ensure!(
                owner,
                "owner-global candidate scope requires owner authorization"
            );
        }
        let memories = if owner {
            self.export_memories_with_axes_as_owner(
                Some(&candidate.project),
                None,
                Some(&candidate.content_type),
                Some(&candidate.retention_tier),
                Some(&candidate.scope),
                memory::MAX_MEMORY_EXPORT_LIMIT,
            )?
        } else {
            self.export_memories_with_axes(
                Some(&candidate.project),
                None,
                Some(&candidate.content_type),
                Some(&candidate.retention_tier),
                Some(&candidate.scope),
                memory::MAX_MEMORY_EXPORT_LIMIT,
                principal_acl,
            )?
        };
        Ok(classification::classify(candidate, &memories))
    }

    /// Evaluate and, when permitted, atomically promote a pending candidate.
    ///
    /// The candidate status, canonical memory, FTS row, memory revision, and
    /// consolidation job are committed together.  A retry of the same
    /// candidate and policy is idempotent and returns the original outcome.
    /// Consolidation is opt-in; a disabled policy never changes explicit
    /// memory or source retrieval behavior.
    pub fn consolidate_memory_candidate(
        &self,
        id: &str,
        policy: &ConsolidationPolicy,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        explicit_approval: bool,
    ) -> Result<ConsolidationOutcome> {
        self.consolidate_memory_candidate_with_action(
            id,
            policy,
            principal_id,
            principal_acl,
            owner,
            explicit_approval,
            false,
        )
    }

    pub fn supersede_memory_candidate(
        &self,
        id: &str,
        policy: &ConsolidationPolicy,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<ConsolidationOutcome> {
        self.consolidate_memory_candidate_with_action(
            id,
            policy,
            principal_id,
            principal_acl,
            owner,
            true,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn consolidate_memory_candidate_with_action(
        &self,
        id: &str,
        policy: &ConsolidationPolicy,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        explicit_approval: bool,
        explicit_supersession: bool,
    ) -> Result<ConsolidationOutcome> {
        policy.validate()?;
        self.expire_memory_candidates()?;
        loop {
            let candidate = self
                .memory_candidate(id)?
                .ok_or_else(|| anyhow::anyhow!("memory candidate not found"))?;
            if let Some(outcome) = self.consolidate_loaded_memory_candidate(
                &candidate,
                policy,
                principal_id,
                principal_acl,
                owner,
                explicit_approval,
                explicit_supersession,
            )? {
                return Ok(outcome);
            }
            // Edited since it was read: judge what it says now.
        }
    }

    /// Consolidate `candidate` as the caller read it. Returns `None`, having
    /// changed nothing, when the stored candidate is no longer that one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn consolidate_loaded_memory_candidate(
        &self,
        candidate: &ObservationCandidate,
        policy: &ConsolidationPolicy,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        explicit_approval: bool,
        explicit_supersession: bool,
    ) -> Result<Option<ConsolidationOutcome>> {
        let id = candidate.id.as_str();
        anyhow::ensure!(
            owner || acl_allows(&candidate.acl, principal_acl),
            "candidate ACL denied"
        );
        let candidate_scope = memory::MemoryScope::parse(&candidate.scope)?;
        anyhow::ensure!(
            candidate_scope != memory::MemoryScope::Principal
                || candidate.created_by == principal_id
                || owner,
            "candidate ACL denied"
        );
        anyhow::ensure!(
            candidate_scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global candidate scope requires owner authorization"
        );
        let classification =
            self.classify_loaded_memory_candidate(candidate, principal_id, principal_acl, owner)?;
        let mut report = consolidation::evaluate(
            candidate,
            &classification,
            policy,
            &PolicyContext {
                explicit_approval,
                explicit_supersession,
                same_scope: candidate_scope != memory::MemoryScope::Principal
                    || candidate.created_by == principal_id,
                reviewer: None,
            },
        )?;
        let active_ceiling = policy
            .ceilings
            .max_active
            .min(self.memory_max_active.load(AtomicOrdering::Acquire));
        let now = memory::now();
        let supporting_memory_ids_json =
            serde_json::to_string(&classification.supporting_memory_ids)?;
        let policy_identity = policy.identity()?;
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let paused: bool = transaction.query_row(
            "SELECT paused FROM memory_consolidation_control WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        anyhow::ensure!(!paused, "memory consolidation is paused");
        let unchanged: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM memory_candidates
             WHERE id=?1 AND title=?2 AND content=?3 AND retention_tier=?4 AND status=?5)",
            params![
                id,
                candidate.title,
                candidate.content,
                candidate.retention_tier,
                candidate.status
            ],
            |row| row.get(0),
        )?;
        if !unchanged {
            transaction.rollback()?;
            return Ok(None);
        }
        if super::memories::active_memories_at_least(&transaction, &now, active_ceiling)?
            && matches!(
                report.decision,
                ConsolidationDecision::AutoRetain
                    | ConsolidationDecision::Approve
                    | ConsolidationDecision::Working
            )
        {
            report.decision = ConsolidationDecision::Review;
            report.reason_code = "capacity".into();
            report.explanation = "active memory capacity is full; review, expire, forget, or supersede a record first".into();
        }
        let stale_jobs = transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='cancelled',last_error='superseded-policy',updated_at=?3
             WHERE candidate_id=?1 AND policy_version<>?2
               AND status IN ('queued','running','retry','paused')",
            params![id, policy_identity, now],
        )?;
        if stale_jobs > 0 {
            record_audit_in_transaction(
                &transaction,
                "system",
                "memory.consolidation.policy",
                Some(&candidate.project),
                Some("candidate"),
                "cancelled",
                Some(stale_jobs),
                self.audit_max_events(),
            );
        }
        let legacy_terminal: Option<(String, i64, Option<String>)> = transaction
            .query_row(
                "SELECT status,attempts,memory_id FROM memory_consolidation_jobs
                 WHERE candidate_id=?1 AND policy_version=?2
                   AND status IN ('complete','cancelled','dead-letter')",
                params![id, policy.version],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if candidate.status != "pending" {
            let reconciled_status = if candidate.status == "accepted" {
                "cancelled"
            } else {
                "dead-letter"
            };
            transaction.execute(
                "UPDATE memory_consolidation_jobs
                 SET status=?3,last_error=?4,updated_at=?5
                 WHERE candidate_id=?1 AND policy_version=?2
                   AND status IN ('queued','running','retry','paused')",
                params![
                    id,
                    policy_identity,
                    reconciled_status,
                    format!("candidate-terminal:{}", candidate.status),
                    now
                ],
            )?;
            if let Some((status, attempts, memory_id)) = legacy_terminal {
                transaction.commit()?;
                drop(connection);
                self.record_audit(
                    "system",
                    "memory.consolidation.reconcile",
                    Some(&candidate.project),
                    Some("candidate"),
                    &status,
                    Some(1),
                    0,
                    self.audit_max_events(),
                )?;
                return Ok(Some(ConsolidationOutcome {
                    candidate_id: id.into(),
                    status,
                    decision: report,
                    memory_id,
                    attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                }));
            }
            // Jobs the UPDATE above just reconciled are terminal now and are
            // reported (with their attempts and memory id) by this lookup.
            let current_terminal: Option<(String, i64, Option<String>)> = transaction
                .query_row(
                    "SELECT status,attempts,memory_id FROM memory_consolidation_jobs
                     WHERE candidate_id=?1 AND policy_version=?2
                       AND status IN ('complete','cancelled','dead-letter')",
                    params![id, policy_identity],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((status, attempts, memory_id)) = current_terminal {
                transaction.commit()?;
                drop(connection);
                self.record_audit(
                    "system",
                    "memory.consolidation.reconcile",
                    Some(&candidate.project),
                    Some("candidate"),
                    &status,
                    Some(1),
                    0,
                    self.audit_max_events(),
                )?;
                return Ok(Some(ConsolidationOutcome {
                    candidate_id: id.into(),
                    status,
                    decision: report,
                    memory_id,
                    attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                }));
            }
            transaction.execute(
                "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,reason_code,explanation,supporting_memory_ids_json,created_at,updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,0,?8,NULL,?9,?10,?11,?12,?12)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    id,
                    policy_identity,
                    report.classification,
                    report.decision.as_str(),
                    reconciled_status,
                    i64::from(report.queue_priority),
                    format!("candidate-terminal:{}", candidate.status),
                    report.reason_code,
                    report.explanation,
                    supporting_memory_ids_json,
                    now,
                ],
            )?;
            transaction.commit()?;
            drop(connection);
            self.record_audit(
                "system",
                "memory.consolidation.reconcile",
                Some(&candidate.project),
                Some("candidate"),
                reconciled_status,
                Some(1),
                0,
                self.audit_max_events(),
            )?;
            return Ok(Some(ConsolidationOutcome {
                candidate_id: id.into(),
                status: reconciled_status.into(),
                decision: report,
                memory_id: None,
                attempts: 0,
            }));
        }
        transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='cancelled',last_error='legacy-policy-identity-unknown',updated_at=?3
             WHERE candidate_id=?1 AND policy_version=?2
               AND status IN ('queued','running','retry','paused')",
            params![id, policy.version, now],
        )?;
        let existing_job: Option<ExistingConsolidationJob> = transaction
            .query_row(
                "SELECT id,status,decision,attempts,priority,memory_id,updated_at
                 FROM memory_consolidation_jobs
                 WHERE candidate_id=?1 AND policy_version=?2",
                params![id, policy_identity],
                |row| {
                    Ok(ExistingConsolidationJob {
                        id: row.get(0)?,
                        status: row.get(1)?,
                        attempts: row.get(3)?,
                        memory_id: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?;
        let job_id = if let Some(existing) = existing_job {
            let ExistingConsolidationJob {
                id: job_id,
                status,
                attempts,
                memory_id,
                updated_at,
            } = existing;
            if status == "retry" && report.decision != ConsolidationDecision::Review {
                let retry_ready = DateTime::parse_from_rfc3339(&updated_at)
                    .map(|value| {
                        value.with_timezone(&Utc)
                            + chrono::TimeDelta::seconds(
                                i64::try_from(policy.retry_backoff_seconds).unwrap_or(i64::MAX),
                            )
                            <= Utc::now()
                    })
                    .unwrap_or(false);
                if !retry_ready {
                    transaction.commit()?;
                    return Ok(Some(ConsolidationOutcome {
                        candidate_id: id.into(),
                        status,
                        decision: report,
                        memory_id,
                        attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                    }));
                }
            }
            let promotable = matches!(
                report.decision,
                ConsolidationDecision::AutoRetain
                    | ConsolidationDecision::Approve
                    | ConsolidationDecision::Working
            );
            if status == "retry"
                || status == "queued"
                || status == "running"
                || (explicit_approval && status == "paused" && promotable)
            {
                transaction.execute(
                    "UPDATE memory_consolidation_jobs
                     SET status='queued',classification=?2,decision=?3,last_error=NULL,updated_at=?4,
                         reason_code=?5,explanation=?6,supporting_memory_ids_json=?7
                     WHERE id=?1",
                    params![job_id, report.classification, report.decision.as_str(), now,
                        report.reason_code, report.explanation, supporting_memory_ids_json],
                )?;
                job_id
            } else {
                transaction.commit()?;
                return Ok(Some(ConsolidationOutcome {
                    candidate_id: id.into(),
                    status,
                    decision: report,
                    memory_id,
                    attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                }));
            }
        } else {
            let queued_count: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM memory_consolidation_jobs
                 WHERE status IN ('queued','running','retry','paused')",
                [],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                queued_count < i64::try_from(policy.max_queue).unwrap_or(i64::MAX),
                "consolidation queue is full"
            );
            let job_id = uuid::Uuid::new_v4().to_string();
            transaction.execute(
                "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,reason_code,explanation,supporting_memory_ids_json,created_at,updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,0,NULL,NULL,?8,?9,?10,?11,?11)",
                params![
                    job_id,
                    id,
                    policy_identity,
                    report.classification,
                    report.decision.as_str(),
                    if matches!(
                        report.decision,
                        ConsolidationDecision::AutoRetain
                            | ConsolidationDecision::Approve
                            | ConsolidationDecision::Working
                            | ConsolidationDecision::Reject
                    ) {
                        "queued"
                    } else {
                        "paused"
                    },
                    i64::from(report.queue_priority),
                    report.reason_code,
                    report.explanation,
                    supporting_memory_ids_json,
                    now,
                ],
            )?;
            job_id
        };

        if report.decision == ConsolidationDecision::Review {
            transaction.execute(
                "UPDATE memory_consolidation_jobs
                 SET status='paused',classification=?2,decision=?3,updated_at=?4,
                     reason_code=?5,explanation=?6,supporting_memory_ids_json=?7
                 WHERE id=?1 AND status IN ('queued','retry','running','paused')",
                params![
                    job_id,
                    report.classification,
                    report.decision.as_str(),
                    now,
                    report.reason_code,
                    report.explanation,
                    supporting_memory_ids_json
                ],
            )?;
            transaction.commit()?;
            drop(connection);
            self.record_audit(
                "system",
                "memory.consolidation",
                Some(&candidate.project),
                Some("candidate"),
                "review",
                Some(1),
                0,
                self.audit_max_events(),
            )?;
            return Ok(Some(ConsolidationOutcome {
                candidate_id: id.into(),
                status: "review".into(),
                decision: report,
                memory_id: None,
                attempts: 0,
            }));
        }

        // Persist scheduling before work begins. A crash leaves a recoverable
        // queued row rather than losing the request or duplicating memory.
        transaction.commit()?;
        let transaction = connection.transaction()?;
        let attempts: i64 = transaction.query_row(
            "SELECT attempts FROM memory_consolidation_jobs WHERE id=?1",
            [&job_id],
            |row| row.get(0),
        )?;
        let next_attempt = attempts.saturating_add(1);
        let claimed = transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='running',attempts=?2,updated_at=?3
             WHERE id=?1 AND status IN ('queued','retry')",
            params![job_id, next_attempt, now],
        )?;
        anyhow::ensure!(
            claimed == 1,
            "consolidation job was paused or cancelled before execution"
        );

        let mut memory_id = None;
        let status = match report.decision {
            ConsolidationDecision::AutoRetain
            | ConsolidationDecision::Approve
            | ConsolidationDecision::Working => {
                let axes = memory::MemoryAxes::with_overrides(
                    &candidate.content_type,
                    Some(&candidate.content_type),
                    Some(if report.decision == ConsolidationDecision::Working {
                        "working"
                    } else {
                        &candidate.retention_tier
                    }),
                    Some(&candidate.scope),
                )?;
                let provenance = serde_json::json!({
                    "candidate": candidate.provenance,
                    "cortana_consolidation": {
                        "policy_version": report.policy_version,
                        "classification": report.classification,
                        "decision": report.decision.as_str(),
                        "reason_code": report.reason_code,
                    }
                });
                let input = MemoryInput {
                    kind: axes.legacy_kind().into(),
                    project: candidate.project.clone(),
                    title: candidate.title.clone(),
                    content: candidate.content.clone(),
                    source: candidate.source.clone(),
                    source_id: candidate.source_id.clone(),
                    dedupe_key: candidate.dedupe_key.clone(),
                    confidence: candidate.confidence,
                    importance: candidate.importance,
                    acl: candidate.acl.clone(),
                    provenance,
                    supersedes_id: if matches!(
                        classification.classification.as_str(),
                        "supersession"
                    ) {
                        classification.supporting_memory_ids.first().cloned()
                    } else {
                        None
                    },
                    valid_until: report.expires_at.clone(),
                };
                let canonical_id = match self.remember_in_transaction(
                    &transaction,
                    &input,
                    principal_acl,
                    owner,
                    axes,
                ) {
                    Ok(id) => id,
                    Err(error) => {
                        transaction.rollback()?;
                        // Storage errors may clear on retry. Anything else is
                        // the canonical write refusing the record (ACL,
                        // scope, active-memory limit, supersession target),
                        // which a retry repeats: dead-letter it with the reason.
                        let transient = error.downcast_ref::<rusqlite::Error>().is_some();
                        let (retry_status, last_error) = if !transient {
                            let reason = error.to_string();
                            let reason = reason
                                .char_indices()
                                .nth(200)
                                .map_or(reason.as_str(), |(end, _)| &reason[..end]);
                            ("dead-letter", format!("canonical-write-rejected: {reason}"))
                        } else if next_attempt > i64::from(policy.max_retries) {
                            ("dead-letter", "canonical-write-failed".to_string())
                        } else {
                            ("retry", "canonical-write-failed".to_string())
                        };
                        connection.execute(
                            "UPDATE memory_consolidation_jobs
                             SET status=?2,last_error=?4,updated_at=?3
                             WHERE id=?1",
                            params![job_id, retry_status, memory::now(), last_error],
                        )?;
                        drop(connection);
                        self.record_audit(
                            "system",
                            "memory.consolidation",
                            Some(&candidate.project),
                            Some("candidate"),
                            retry_status,
                            Some(1),
                            0,
                            self.audit_max_events(),
                        )?;
                        return Ok(Some(ConsolidationOutcome {
                            candidate_id: id.into(),
                            status: retry_status.into(),
                            decision: report,
                            memory_id: None,
                            attempts: u32::try_from(next_attempt).unwrap_or(u32::MAX),
                        }));
                    }
                };
                let changed = transaction.execute(
                    "UPDATE memory_candidates SET status='accepted',updated_at=?2 WHERE id=?1 AND status='pending'",
                    params![id, now],
                )?;
                anyhow::ensure!(
                    changed == 1,
                    "candidate changed state before consolidation committed"
                );
                transaction.execute(
                    "UPDATE memory_consolidation_jobs SET status='complete',memory_id=?2,updated_at=?3 WHERE id=?1",
                    params![job_id, canonical_id, now],
                )?;
                memory_id = Some(canonical_id);
                "accepted"
            }
            ConsolidationDecision::Reject => {
                let changed = transaction.execute(
                    "UPDATE memory_candidates SET status='rejected',rejection_reason=?2,updated_at=?3 WHERE id=?1 AND status='pending'",
                    params![id, report.reason_code, now],
                )?;
                anyhow::ensure!(
                    changed == 1,
                    "candidate changed state before consolidation committed"
                );
                transaction.execute(
                    "UPDATE memory_consolidation_jobs SET status='dead-letter',last_error=?2,updated_at=?3 WHERE id=?1",
                    params![job_id, report.reason_code, now],
                )?;
                "rejected"
            }
            ConsolidationDecision::Review => "review",
        };
        transaction.commit()?;
        drop(connection);
        self.record_audit(
            "system",
            "memory.consolidation",
            Some(&candidate.project),
            Some("candidate"),
            status,
            Some(1),
            0,
            self.audit_max_events(),
        )?;
        Ok(Some(ConsolidationOutcome {
            candidate_id: id.into(),
            status: status.into(),
            decision: report,
            memory_id,
            attempts: u32::try_from(next_attempt).unwrap_or(u32::MAX),
        }))
    }

    /// Recover and consume a bounded batch from the persistent consolidation
    /// queue. This is the worker entry point after restart; failed items keep
    /// their retry/dead-letter lifecycle in SQLite.
    pub fn process_pending_memory_consolidation(
        &self,
        policy: &ConsolidationPolicy,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        limit: usize,
    ) -> Result<Vec<ConsolidationOutcome>> {
        anyhow::ensure!(owner, "consolidation recovery requires owner authorization");
        policy.validate()?;
        let policy_identity = policy.identity()?;
        let candidate_jobs = {
            let connection = self.reader();
            let mut statement = connection.prepare(
                "SELECT candidate_id,decision FROM memory_consolidation_jobs
                 WHERE policy_version=?1 AND status IN ('queued','retry','running')
                 ORDER BY priority DESC,created_at ASC,id ASC LIMIT ?2",
            )?;
            statement
                .query_map(
                    params![
                        policy_identity,
                        i64::try_from(limit.clamp(1, policy.max_queue)).unwrap_or(i64::MAX)
                    ],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut outcomes = Vec::new();
        for (candidate_id, decision) in candidate_jobs {
            let outcome = self.consolidate_memory_candidate(
                &candidate_id,
                policy,
                principal_id,
                principal_acl,
                owner,
                decision == ConsolidationDecision::Approve.as_str(),
            );
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.record_audit(
                        principal_id,
                        "memory.consolidation.recovery",
                        None,
                        Some("candidate"),
                        "failed",
                        None,
                        0,
                        self.audit_max_events(),
                    )?;
                    return Err(error);
                }
            };
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }

    /// Pause queued consolidation jobs without affecting explicit memory or
    /// source retrieval. The state is persisted so a restart remains safe.
    pub fn pause_memory_consolidation(&self) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        transaction.execute(
            "UPDATE memory_consolidation_control SET paused=1,updated_at=?1 WHERE singleton=1",
            [memory::now()],
        )?;
        let changed = transaction.execute(
            "UPDATE memory_consolidation_jobs SET status='paused',updated_at=?1 WHERE status IN ('queued','retry','running')",
            [memory::now()],
        )?;
        transaction.commit()?;
        drop(connection);
        self.record_audit(
            "system",
            "memory.consolidation.pause",
            None,
            None,
            "paused",
            Some(changed),
            0,
            self.audit_max_events(),
        )?;
        Ok(changed)
    }

    pub fn memory_consolidation_paused(&self) -> Result<bool> {
        let connection = self.reader();
        connection
            .query_row(
                "SELECT paused FROM memory_consolidation_control WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Resume explicitly paused consolidation jobs. They return to the
    /// persistent queue and remain subject to their original policy version.
    pub fn resume_memory_consolidation(&self) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        transaction.execute(
            "UPDATE memory_consolidation_control SET paused=0,updated_at=?1 WHERE singleton=1",
            [memory::now()],
        )?;
        let changed = transaction.execute(
            "UPDATE memory_consolidation_jobs SET status='queued',updated_at=?1 WHERE status='paused'",
            [memory::now()],
        )?;
        transaction.commit()?;
        drop(connection);
        self.record_audit(
            "system",
            "memory.consolidation.resume",
            None,
            None,
            "queued",
            Some(changed),
            0,
            self.audit_max_events(),
        )?;
        Ok(changed)
    }

    pub fn cancel_memory_candidate_scoped(
        &self,
        id: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<bool> {
        self.update_memory_candidate_status(
            id,
            "cancelled",
            principal_id,
            principal_acl,
            owner,
            false,
        )
    }

    pub fn redact_memory_candidate_scoped(
        &self,
        id: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<bool> {
        self.update_memory_candidate_status(
            id,
            "redacted",
            principal_id,
            principal_acl,
            owner,
            true,
        )
    }

    pub fn edit_memory_candidate_scoped(
        &self,
        id: &str,
        title: &str,
        content: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Option<ObservationCandidate>> {
        self.expire_memory_candidates()?;
        let candidate = match self.memory_candidate(id)? {
            Some(candidate) => candidate,
            None => return Ok(None),
        };
        anyhow::ensure!(
            owner || acl_allows(&candidate.acl, principal_acl),
            "candidate ACL denied"
        );
        let candidate_scope = memory::MemoryScope::parse(&candidate.scope)?;
        anyhow::ensure!(
            candidate_scope != memory::MemoryScope::Principal
                || candidate.created_by == principal_id
                || owner,
            "candidate ACL denied"
        );
        anyhow::ensure!(
            candidate_scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global candidate scope requires owner authorization"
        );
        observation::validate_input(&ObservationCandidateInput {
            observation_kind: candidate.observation_kind.clone(),
            content_type: candidate.content_type.clone(),
            retention_tier: candidate.retention_tier.clone(),
            scope: candidate.scope.clone(),
            project: candidate.project.clone(),
            title: title.into(),
            content: content.into(),
            source: candidate.source.clone(),
            source_id: candidate.source_id.clone(),
            dedupe_key: candidate.dedupe_key.clone(),
            confidence: candidate.confidence,
            importance: candidate.importance,
            sensitivity: candidate.sensitivity.clone(),
            acl: candidate.acl.clone(),
            provenance: candidate.provenance.clone(),
            expires_at: candidate.expires_at.clone(),
        })?;
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE memory_candidates SET title=?2,content=?3,updated_at=?4
             WHERE id=?1 AND status='pending'",
            params![id, title, content, now],
        )?;
        if changed == 0 {
            transaction.rollback()?;
            return Ok(None);
        }
        transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='cancelled',last_error='candidate-edited',updated_at=?2
             WHERE candidate_id=?1 AND status IN ('queued','running','retry','paused')",
            params![id, now],
        )?;
        transaction.commit()?;
        drop(connection);
        self.memory_candidate(id)
    }

    pub fn set_memory_candidate_working_scoped(
        &self,
        id: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<Option<ObservationCandidate>> {
        self.expire_memory_candidates()?;
        let candidate = match self.memory_candidate(id)? {
            Some(candidate) => candidate,
            None => return Ok(None),
        };
        anyhow::ensure!(
            owner || acl_allows(&candidate.acl, principal_acl),
            "candidate ACL denied"
        );
        let scope = memory::MemoryScope::parse(&candidate.scope)?;
        anyhow::ensure!(
            scope != memory::MemoryScope::Principal
                || candidate.created_by == principal_id
                || owner,
            "candidate ACL denied"
        );
        anyhow::ensure!(
            scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global candidate scope requires owner authorization"
        );
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE memory_candidates SET retention_tier='working',updated_at=?2 WHERE id=?1 AND status='pending'",
            params![id, now],
        )?;
        if changed == 0 {
            transaction.rollback()?;
            return Ok(None);
        }
        transaction.execute(
            "UPDATE memory_consolidation_jobs SET status='cancelled',last_error='candidate-retention-changed',updated_at=?2 WHERE candidate_id=?1 AND status IN ('queued','running','retry','paused')",
            params![id, now],
        )?;
        transaction.commit()?;
        drop(connection);
        self.memory_candidate(id)
    }

    pub fn retry_memory_candidate_scoped(
        &self,
        id: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
    ) -> Result<bool> {
        let mut connection = self.writer();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let paused: bool = transaction.query_row(
            "SELECT paused FROM memory_consolidation_control WHERE singleton=1",
            [],
            |row| row.get(0),
        )?;
        anyhow::ensure!(!paused, "memory consolidation is paused");
        let candidate = transaction
            .query_row(
                "SELECT id,observation_kind,content_type,retention_tier,scope,created_by,project,title,content,
                        source,source_id,dedupe_key,confidence,importance,sensitivity,status,acl_json,
                        provenance_json,expires_at,rejection_reason,created_at,updated_at
                 FROM memory_candidates WHERE id=?1",
                [id],
                observation_candidate_from_row,
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("memory candidate not found"))?;
        anyhow::ensure!(
            candidate.status == "pending",
            "candidate is no longer pending"
        );
        let expires_at = DateTime::parse_from_rfc3339(&candidate.expires_at)
            .context("candidate expiry is invalid")?
            .with_timezone(&Utc);
        anyhow::ensure!(expires_at > Utc::now(), "candidate is expired");
        anyhow::ensure!(
            owner || acl_allows(&candidate.acl, principal_acl),
            "candidate ACL denied"
        );
        let scope = memory::MemoryScope::parse(&candidate.scope)?;
        anyhow::ensure!(
            scope != memory::MemoryScope::Principal
                || candidate.created_by == principal_id
                || owner,
            "candidate ACL denied"
        );
        anyhow::ensure!(
            scope != memory::MemoryScope::OwnerGlobal || owner,
            "owner-global candidate scope requires owner authorization"
        );
        let changed = transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='queued',attempts=0,last_error=NULL,updated_at=?2
             WHERE id=(SELECT id FROM memory_consolidation_jobs
                       WHERE candidate_id=?1 AND status IN ('dead-letter','retry')
                       ORDER BY updated_at DESC,id DESC LIMIT 1)",
            params![id, memory::now()],
        )? == 1;
        transaction.commit()?;
        Ok(changed)
    }

    fn update_memory_candidate_status(
        &self,
        id: &str,
        status: &str,
        principal_id: &str,
        principal_acl: &[String],
        owner: bool,
        redact: bool,
    ) -> Result<bool> {
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let authorization: Option<(String, String, String)> = transaction
            .query_row(
                "SELECT scope,created_by,acl_json FROM memory_candidates WHERE id=?1 AND status='pending'",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((scope, created_by, acl_json)) = authorization else {
            transaction.commit()?;
            return Ok(false);
        };
        let acl: Vec<String> = serde_json::from_str(&acl_json)?;
        anyhow::ensure!(
            (owner || scope != "owner-global")
                && (scope != "principal" || created_by == principal_id)
                && (owner || acl_allows(&acl, principal_acl)),
            "candidate ACL denied"
        );
        let changed = if redact {
            transaction.execute("UPDATE memory_candidates SET status=?2,content='',provenance_json='{}',rejection_reason='redacted',updated_at=?3 WHERE id=?1 AND status='pending'", params![id, status, now])?
        } else {
            transaction.execute("UPDATE memory_candidates SET status=?2,updated_at=?3 WHERE id=?1 AND status='pending'", params![id, status, now])?
        };
        if changed == 1 {
            transaction.execute(
                "UPDATE memory_consolidation_jobs
                 SET status='cancelled',last_error=?2,updated_at=?3
                 WHERE candidate_id=?1 AND status IN ('queued','retry','paused','running')",
                params![id, status, now],
            )?;
        }
        transaction.commit()?;
        Ok(changed == 1)
    }

    fn expire_memory_candidates(&self) -> Result<usize> {
        let now = memory::now();
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        transaction.execute(
            "UPDATE memory_consolidation_jobs
             SET status='dead-letter',last_error='candidate-expired',updated_at=?1
             WHERE status IN ('queued','retry','paused','running')
               AND candidate_id IN (
                 SELECT id FROM memory_candidates
                 WHERE status='pending' AND julianday(expires_at)<=julianday(?1))",
            [&now],
        )?;
        let changed = transaction.execute(
            "UPDATE memory_candidates SET status='expired',updated_at=?1
             WHERE status='pending' AND julianday(expires_at)<=julianday(?1)",
            [&now],
        )?;
        transaction.commit()?;
        drop(connection);
        if changed > 0 {
            self.record_audit(
                "system",
                "memory.candidate.expire",
                None,
                None,
                "succeeded",
                Some(changed),
                0,
                self.audit_max_events(),
            )?;
        }
        Ok(changed)
    }
}

fn observation_candidate_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<ObservationCandidate> {
    let acl_json: String = row.get(16)?;
    let provenance_json: String = row.get(17)?;
    Ok(ObservationCandidate {
        id: row.get(0)?,
        observation_kind: row.get(1)?,
        content_type: row.get(2)?,
        retention_tier: row.get(3)?,
        scope: row.get(4)?,
        created_by: row.get(5)?,
        project: row.get(6)?,
        title: row.get(7)?,
        content: row.get(8)?,
        source: row.get(9)?,
        source_id: row.get(10)?,
        dedupe_key: row.get(11)?,
        confidence: row.get(12)?,
        importance: row.get(13)?,
        sensitivity: row.get(14)?,
        status: row.get(15)?,
        acl: serde_json::from_str(&acl_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(16, Type::Text, Box::new(error))
        })?,
        provenance: serde_json::from_str(&provenance_json).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(17, Type::Text, Box::new(error))
        })?,
        expires_at: row.get(18)?,
        rejection_reason: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    })
}
