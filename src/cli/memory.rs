use super::*;

pub(crate) fn manage_memory(config: &Config, store: &Store, action: &MemoryAction) -> Result<()> {
    let started = Instant::now();
    match action {
        MemoryAction::Remember {
            kind,
            content_type,
            retention_tier,
            scope,
            project,
            title,
            content,
            source,
            source_id,
            dedupe_key,
            confidence,
            importance,
            acl,
            provenance,
            supersedes_id,
            valid_until,
        } => {
            let provenance = provenance
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .context("--provenance must be a valid JSON value")?
                .unwrap_or_else(|| {
                    serde_json::json!({
                        "principal": "local-cli",
                        "interface": "cli"
                    })
                });
            let axes = cortana::memory::MemoryAxes::with_overrides(
                kind,
                content_type.as_deref(),
                retention_tier.as_deref(),
                scope.as_deref(),
            )?;
            let result = store.remember_scoped_with_axes(
                &MemoryInput {
                    kind: kind.clone(),
                    project: project.clone(),
                    title: title.clone(),
                    content: content.clone(),
                    source: source.clone(),
                    source_id: source_id.clone(),
                    dedupe_key: dedupe_key.clone(),
                    confidence: confidence.unwrap_or(config.memory.default_confidence),
                    importance: importance.unwrap_or(config.memory.default_importance),
                    acl: acl.clone(),
                    provenance,
                    supersedes_id: supersedes_id.clone(),
                    valid_until: valid_until.clone(),
                },
                &["*".into()],
                true,
                axes,
            );
            match result {
                Ok(record) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "remember",
                        Some(project),
                        Some(source),
                        "succeeded",
                        Some(1),
                        started,
                    );
                    println!("{}", serde_json::to_string_pretty(&record)?);
                    Ok(())
                }
                Err(error) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "remember",
                        Some(project),
                        Some(source),
                        "invalid",
                        None,
                        started,
                    );
                    Err(error)
                }
            }
        }
        MemoryAction::Recall {
            query,
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
        } => {
            let result = store.recall_memories_with_axes_as_owner(
                query,
                project.as_deref(),
                kind.as_deref(),
                content_type.as_deref(),
                retention_tier.as_deref(),
                scope.as_deref(),
                *limit,
            );
            match result {
                Ok(records) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "recall",
                        project.as_deref(),
                        None,
                        "succeeded",
                        Some(records.len()),
                        started,
                    );
                    println!("{}", serde_json::to_string_pretty(&records)?);
                    Ok(())
                }
                Err(error) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "recall",
                        project.as_deref(),
                        None,
                        "failed",
                        None,
                        started,
                    );
                    Err(error)
                }
            }
        }
        MemoryAction::Forget { id } => {
            let result = store.forget_memory(id);
            match result {
                Ok(true) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "forget",
                        None,
                        None,
                        "succeeded",
                        Some(1),
                        started,
                    );
                    println!("{}", serde_json::json!({"id": id, "forgotten": true}));
                    Ok(())
                }
                // The CLI acts as the owner, so a memory that is already
                // retracted is an idempotent repeat rather than an error.
                Ok(false)
                    if store
                        .memory(id)?
                        .is_some_and(|memory| memory.status == "retracted") =>
                {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "forget",
                        None,
                        None,
                        "already_forgotten",
                        Some(1),
                        started,
                    );
                    println!(
                        "{}",
                        serde_json::json!({"id": id, "forgotten": true, "already_forgotten": true})
                    );
                    Ok(())
                }
                Ok(false) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "forget",
                        None,
                        None,
                        "not_found",
                        Some(0),
                        started,
                    );
                    anyhow::bail!("memory not found or no longer active: {id}");
                }
                Err(error) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "forget",
                        None,
                        None,
                        "failed",
                        None,
                        started,
                    );
                    Err(error)
                }
            }
        }
        MemoryAction::Export {
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
        } => {
            let result = store.export_memories_with_axes_as_owner(
                project.as_deref(),
                kind.as_deref(),
                content_type.as_deref(),
                retention_tier.as_deref(),
                scope.as_deref(),
                *limit,
            );
            match result {
                Ok(records) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "export",
                        project.as_deref(),
                        None,
                        "succeeded",
                        Some(records.len()),
                        started,
                    );
                    println!("{}", serde_json::to_string_pretty(&records)?);
                    Ok(())
                }
                Err(error) => {
                    record_cli_memory_audit(
                        store,
                        config.auth.audit_max_events,
                        "export",
                        project.as_deref(),
                        None,
                        "failed",
                        None,
                        started,
                    );
                    Err(error)
                }
            }
        }
        MemoryAction::Reflect {
            objective,
            project,
            kind,
            content_type,
            retention_tier,
            scope,
            limit,
            token_budget,
            deadline_ms,
        } => {
            let request = cortana::reflection::ReflectRequest {
                objective: objective.clone(),
                project: project.clone(),
                memory: cortana::reflection::MemoryReflectFilter {
                    kind: kind.clone(),
                    content_type: content_type.clone(),
                    retention_tier: retention_tier.clone(),
                    scope: scope.clone(),
                    limit: *limit,
                },
                include_evidence: false,
                include_derived: false,
                token_budget: *token_budget,
                provider_policy: cortana::reflection::ProviderPolicy::DeterministicOnly,
                deadline_ms: *deadline_ms,
                source: None,
            };
            let response = cortana::reflection::reflect_authorized_memory_only(
                store,
                &request,
                &["*".into()],
                true,
            )?;
            record_cli_memory_audit(
                store,
                config.auth.audit_max_events,
                "reflect",
                project.as_deref(),
                None,
                "succeeded",
                Some(response.metrics.memories_included),
                started,
            );
            println!("{}", serde_json::to_string_pretty(&response)?);
            Ok(())
        }
        MemoryAction::Candidate { action } => match action {
            MemoryCandidateAction::Propose {
                observation_kind,
                content_type,
                retention_tier,
                scope,
                project,
                title,
                content,
                source,
                source_id,
                dedupe_key,
                confidence,
                importance,
                sensitivity,
                acl,
                provenance,
                expires_at,
            } => {
                let provenance = serde_json::from_str(provenance)
                    .context("--provenance must be a valid JSON object")?;
                let result = store.propose_memory_candidate(
                    &ObservationCandidateInput {
                        observation_kind: observation_kind.clone(),
                        content_type: content_type.clone(),
                        retention_tier: retention_tier.clone(),
                        scope: scope.clone(),
                        project: project.clone(),
                        title: title.clone(),
                        content: content.clone(),
                        source: source.clone(),
                        source_id: source_id.clone(),
                        dedupe_key: dedupe_key.clone(),
                        confidence: *confidence,
                        importance: *importance,
                        sensitivity: sensitivity.clone(),
                        acl: acl.clone(),
                        provenance,
                        expires_at: expires_at.clone(),
                    },
                    "owner",
                    &["*".into()],
                    true,
                );
                match result {
                    Ok(candidate) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.create",
                            Some(project),
                            Some(source),
                            "succeeded",
                            Some(1),
                            started,
                        );
                        println!("{}", serde_json::to_string_pretty(&candidate)?);
                        Ok(())
                    }
                    Err(error) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.create",
                            Some(project),
                            Some(source),
                            "rejected",
                            None,
                            started,
                        );
                        Err(error)
                    }
                }
            }
            MemoryCandidateAction::List {
                project,
                observation_kind,
                scope,
                limit,
            }
            | MemoryCandidateAction::Export {
                project,
                observation_kind,
                scope,
                limit,
            } => {
                let export = matches!(action, MemoryCandidateAction::Export { .. });
                let ceiling = if export {
                    cortana::observation::MAX_CANDIDATE_EXPORT_LIMIT
                } else {
                    cortana::observation::MAX_CANDIDATE_LIST_LIMIT
                };
                let result = store
                    .export_memory_candidates_page(
                        project.as_deref(),
                        observation_kind.as_deref(),
                        scope.as_deref(),
                        limit.unwrap_or(ceiling).min(ceiling),
                        "owner",
                        &["*".into()],
                        true,
                    )
                    .and_then(|page| requested_candidates(page, *limit));
                match result {
                    Ok(candidates) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            if export {
                                "candidate.export"
                            } else {
                                "candidate.list"
                            },
                            project.as_deref(),
                            None,
                            "succeeded",
                            Some(candidates.len()),
                            started,
                        );
                        let stdout = std::io::stdout();
                        let mut stdout = stdout.lock();
                        write_bounded_candidate_json(&mut stdout, &candidates)
                    }
                    Err(error) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            if export {
                                "candidate.export"
                            } else {
                                "candidate.list"
                            },
                            project.as_deref(),
                            None,
                            "failed",
                            None,
                            started,
                        );
                        Err(error)
                    }
                }
            }
            MemoryCandidateAction::Cancel { id } | MemoryCandidateAction::Redact { id } => {
                let redact = matches!(action, MemoryCandidateAction::Redact { .. });
                let operation = if redact {
                    "candidate.redact"
                } else {
                    "candidate.cancel"
                };
                let result = if redact {
                    store.redact_memory_candidate_scoped(id, "owner", &["*".into()], true)
                } else {
                    store.cancel_memory_candidate_scoped(id, "owner", &["*".into()], true)
                };
                match result {
                    Ok(true) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            operation,
                            None,
                            None,
                            "succeeded",
                            Some(1),
                            started,
                        );
                        println!("{}", serde_json::json!({"id": id, "updated": true}));
                        Ok(())
                    }
                    Ok(false) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            operation,
                            None,
                            None,
                            "not_found",
                            Some(0),
                            started,
                        );
                        anyhow::bail!("pending candidate not found: {id}")
                    }
                    Err(error) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            operation,
                            None,
                            None,
                            "failed",
                            None,
                            started,
                        );
                        Err(error)
                    }
                }
            }
            MemoryCandidateAction::Classify { id } => {
                match store.classify_memory_candidate(id, "owner", &["*".into()], true) {
                    Ok(classification) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.classify",
                            None,
                            None,
                            "succeeded",
                            Some(1),
                            started,
                        );
                        println!("{}", serde_json::to_string_pretty(&classification)?);
                        Ok(())
                    }
                    Err(error) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.classify",
                            None,
                            None,
                            "failed",
                            None,
                            started,
                        );
                        Err(error)
                    }
                }
            }
            MemoryCandidateAction::Consolidate {
                id,
                enabled,
                approve,
            } => {
                let policy = cortana::consolidation::ConsolidationPolicy {
                    enabled: *enabled,
                    ..Default::default()
                };
                match store.consolidate_memory_candidate(
                    id,
                    &policy,
                    "owner",
                    &["*".into()],
                    true,
                    *approve,
                ) {
                    Ok(outcome) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.consolidate",
                            None,
                            None,
                            &outcome.status,
                            Some(1),
                            started,
                        );
                        println!("{}", serde_json::to_string_pretty(&outcome)?);
                        Ok(())
                    }
                    Err(error) => {
                        record_cli_memory_audit(
                            store,
                            config.auth.audit_max_events,
                            "candidate.consolidate",
                            None,
                            None,
                            "failed",
                            None,
                            started,
                        );
                        Err(error)
                    }
                }
            }
        },
    }
}

/// Record metadata-only audit events for owner-local memory commands. Memory
/// titles, content, queries, and IDs never enter the audit trail.
#[allow(clippy::too_many_arguments)]
fn record_cli_memory_audit(
    store: &Store,
    max_events: usize,
    action: &str,
    project: Option<&str>,
    source: Option<&str>,
    outcome: &str,
    result_count: Option<usize>,
    started: Instant,
) {
    if let Err(error) = store.record_audit(
        "local-cli",
        &format!("local-cli/memory/{action}"),
        project,
        source,
        outcome,
        result_count,
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        max_events,
    ) {
        tracing::warn!(%error, "CLI memory audit write failed");
    }
}

/// The rows of a candidate page. A page that holds as many rows as the person
/// asked for is complete; any other page cut short by the row or byte ceiling
/// is an error, because the printed array cannot say that rows are missing.
fn requested_candidates(
    page: cortana::store::BoundedMemoryCandidates<cortana::observation::ObservationCandidate>,
    requested: Option<usize>,
) -> Result<Vec<cortana::observation::ObservationCandidate>> {
    anyhow::ensure!(
        !page.truncated || requested.is_some_and(|limit| page.candidates.len() >= limit),
        "more memory candidates match than one command can print; pass a smaller --limit or narrow the project or scope filter"
    );
    Ok(page.candidates)
}

pub(super) fn write_bounded_candidate_json<W: Write, T: serde::Serialize>(
    writer: &mut W,
    candidates: &T,
) -> Result<()> {
    let output = serde_json::to_vec(candidates)?;
    anyhow::ensure!(
        output.len().saturating_add(1) <= cortana::observation::MAX_CANDIDATE_RESPONSE_BYTES,
        "memory candidate output exceeded the response byte limit; narrow the project or scope filter"
    );
    writer.write_all(&output)?;
    writer.write_all(b"\n")?;
    Ok(())
}
