use super::*;

/// Runs on the blocking pool: the store calls below are synchronous SQLite
/// reads and an audit write that must not stall Tokio's async workers.
pub(super) async fn graph(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    AxumQuery(params): AxumQuery<GraphParams>,
) -> Result<Response, ApiError> {
    let body = run_store(move || graph_blocking(&state, &principal, params)).await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

/// Returns the encoded response body: the size budget needs the exact encoded
/// length anyway, so those bytes are sent as they are instead of encoding the
/// response again for the reply.
fn graph_blocking(
    state: &AppState,
    principal: &Principal,
    params: GraphParams,
) -> Result<Vec<u8>, ApiError> {
    if params.include_derived && !principal.has_scope(MEMORY_SCOPE) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "memory scope required for derived graph projections".into(),
        ));
    }
    validate_document_scope("project", params.project.as_deref())?;
    validate_document_scope("source", params.source.as_deref())?;
    validate_document_query(params.query.as_deref())?;
    if let Some(id) = params.focus_document_id.as_deref() {
        validate_document_id(id)?;
        if params.cursor.is_some() || params.query.is_some() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "graph focus cannot be combined with cursor or query".into(),
            ));
        }
    }
    if params
        .min_confidence
        .is_some_and(|confidence| !confidence.is_finite() || !(0.0..=1.0).contains(&confidence))
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "minimum confidence must be between zero and one".into(),
        ));
    }
    let started = Instant::now();
    let acl = principal.visible_acl();
    let corpus_revision = state.store.corpus_revision().map_err(internal_error)?;
    let cursor_scope = graph_cursor_scope(&params, &acl, &state.graph_edge_kinds);
    let cursor = params
        .cursor
        .as_deref()
        .map(|value| decode_graph_cursor(value, corpus_revision, &cursor_scope))
        .transpose()?;
    let page_size = params.limit.clamp(1, GraphContract::MAX_PAGE_SIZE);
    let result = if let Some(id) = params.focus_document_id.as_deref() {
        state
            .store
            .document_summary_scoped(id, &acl)
            .map(|document| {
                let documents = document
                    .filter(|document| {
                        params
                            .project
                            .as_deref()
                            .is_none_or(|project| document.project == project)
                            && params
                                .source
                                .as_deref()
                                .is_none_or(|source| document.source == source)
                    })
                    .into_iter()
                    .collect();
                DocumentPage {
                    documents,
                    has_more: false,
                }
            })
    } else {
        state.store.list_documents_scoped(
            params.project.as_deref(),
            params.source.as_deref(),
            params.query.as_deref(),
            cursor.as_ref(),
            page_size,
            &acl,
        )
    };
    match result {
        Ok(page) => {
            let next_cursor = if page.has_more {
                page.documents
                    .last()
                    .map(|document| encode_graph_cursor(document, corpus_revision, &cursor_scope))
                    .transpose()?
            } else {
                None
            };
            let mut nodes = Vec::new();
            let mut edges = Vec::new();
            let mut workspaces = BTreeSet::new();
            let mut sources = BTreeSet::new();
            let mut document_nodes = BTreeSet::new();
            for document in &page.documents {
                let workspace_id = GraphNodeId::new(NodeKind::Workspace, &document.project)
                    .map_err(internal_error)?;
                let source_id = GraphNodeId::new(
                    NodeKind::Source,
                    serde_json::json!([document.project, document.source]).to_string(),
                )
                .map_err(internal_error)?;
                let document_id =
                    GraphNodeId::new(NodeKind::Document, &document.id).map_err(internal_error)?;
                let invalidation_key = format!(
                    "document:{}@sha256:{}",
                    document.id, document.content_revision
                );
                if workspaces.insert(workspace_id.clone()) {
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: workspace_id.clone(),
                        kind: NodeKind::Workspace,
                        label: document.project.clone(),
                        project: document.project.clone(),
                        source: None,
                        canonical_record_id: Some(document.project.clone()),
                        document_id: None,
                        updated_at: document.updated_at.clone(),
                        acl: Vec::new(),
                        content_revision: document.content_revision.clone(),
                        lifecycle_status: "active",
                        derived: None,
                    });
                }
                if sources.insert(source_id.clone()) {
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: source_id.clone(),
                        kind: NodeKind::Source,
                        label: document.source.clone(),
                        project: document.project.clone(),
                        source: Some(document.source.clone()),
                        canonical_record_id: Some(document.source.clone()),
                        document_id: None,
                        updated_at: document.updated_at.clone(),
                        acl: Vec::new(),
                        content_revision: document.content_revision.clone(),
                        lifecycle_status: "active",
                        derived: None,
                    });
                    edges.push(
                        GraphEdge::new(
                            workspace_id,
                            source_id.clone(),
                            EdgeKind::Contains,
                            EdgeOrigin::Explicit,
                            &document.updated_at,
                            &document.project,
                            document.acl.clone(),
                            RelationshipSupport {
                                record_ids: vec![document.id.clone()],
                                invalidation_keys: vec![invalidation_key.clone()],
                            },
                        )
                        .map_err(internal_error)?,
                    );
                }
                document_nodes.insert(document_id.clone());
                nodes.push(GraphNode {
                    contract_version: GraphContract::VERSION,
                    id: document_id.clone(),
                    kind: NodeKind::Document,
                    label: bounded_graph_label(&document.title),
                    project: document.project.clone(),
                    source: Some(document.source.clone()),
                    canonical_record_id: Some(document.id.clone()),
                    document_id: Some(document.id.clone()),
                    updated_at: document.updated_at.clone(),
                    acl: document.acl.clone(),
                    content_revision: document.content_revision.clone(),
                    lifecycle_status: "active",
                    derived: None,
                });
                edges.push(
                    GraphEdge::new(
                        source_id,
                        document_id,
                        EdgeKind::Contains,
                        EdgeOrigin::Explicit,
                        &document.updated_at,
                        &document.project,
                        document.acl.clone(),
                        RelationshipSupport {
                            record_ids: vec![document.id.clone()],
                            invalidation_keys: vec![invalidation_key],
                        },
                    )
                    .map_err(internal_error)?,
                );
            }
            let page_document_ids = page
                .documents
                .iter()
                .map(|document| document.id.clone())
                .collect::<Vec<_>>();
            let document_links = state
                .store
                .graph_document_links_scoped(&page_document_ids, &acl, DOCUMENT_PAGE_LINK_LIMIT)
                .map_err(internal_error)?;
            let mut graph_documents = page
                .documents
                .iter()
                .cloned()
                .map(|document| (document.id.clone(), document))
                .collect::<BTreeMap<_, _>>();
            for link in document_links {
                graph_documents
                    .entry(link.source.id.clone())
                    .or_insert_with(|| link.source.clone());
                graph_documents
                    .entry(link.target.id.clone())
                    .or_insert_with(|| link.target.clone());
                let source_id = GraphNodeId::new(NodeKind::Document, &link.source.id)
                    .map_err(internal_error)?;
                let target_id = GraphNodeId::new(NodeKind::Document, &link.target.id)
                    .map_err(internal_error)?;
                if document_nodes.insert(source_id.clone()) {
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: source_id.clone(),
                        kind: NodeKind::Document,
                        label: bounded_graph_label(&link.source.title),
                        project: link.source.project.clone(),
                        source: Some(link.source.source.clone()),
                        canonical_record_id: Some(link.source.id.clone()),
                        document_id: Some(link.source.id.clone()),
                        updated_at: link.source.updated_at.clone(),
                        acl: link.source.acl.clone(),
                        content_revision: link.source.content_revision.clone(),
                        lifecycle_status: "active",
                        derived: None,
                    });
                }
                if document_nodes.insert(target_id.clone()) {
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: target_id.clone(),
                        kind: NodeKind::Document,
                        label: bounded_graph_label(&link.target.title),
                        project: link.target.project.clone(),
                        source: Some(link.target.source.clone()),
                        canonical_record_id: Some(link.target.id.clone()),
                        document_id: Some(link.target.id.clone()),
                        updated_at: link.target.updated_at.clone(),
                        acl: link.target.acl.clone(),
                        content_revision: link.target.content_revision.clone(),
                        lifecycle_status: "active",
                        derived: None,
                    });
                }
                let Ok(relationship_acl) =
                    require_acl_intersection(&link.source.acl, &link.target.acl)
                else {
                    continue;
                };
                let support = RelationshipSupport {
                    record_ids: vec![link.source.id.clone(), link.target.id.clone()],
                    invalidation_keys: vec![
                        format!(
                            "document:{}@sha256:{}",
                            link.source.id, link.source.content_revision
                        ),
                        format!(
                            "document:{}@sha256:{}",
                            link.target.id, link.target.content_revision
                        ),
                    ],
                };
                edges.push(
                    GraphEdge::new(
                        source_id.clone(),
                        target_id.clone(),
                        EdgeKind::References,
                        EdgeOrigin::Explicit,
                        &link.source.updated_at,
                        &link.source.project,
                        relationship_acl.clone(),
                        support.clone(),
                    )
                    .map_err(internal_error)?,
                );
                edges.push(
                    GraphEdge::new(
                        target_id,
                        source_id,
                        EdgeKind::Backlink,
                        EdgeOrigin::Explicit,
                        &link.source.updated_at,
                        &link.source.project,
                        relationship_acl,
                        support,
                    )
                    .map_err(internal_error)?,
                );
            }
            let metadata_document_ids = graph_documents
                .keys()
                .take(GraphContract::MAX_NODES_PER_EXPANSION)
                .cloned()
                .collect::<Vec<_>>();
            let graph_metadata = state
                .store
                .graph_document_metadata_scoped(&metadata_document_ids, &acl)
                .map_err(internal_error)?;
            let mut entity_nodes = BTreeSet::new();
            let mut threads = BTreeMap::<String, Vec<String>>::new();
            for metadata in graph_metadata {
                let Some(document) = graph_documents.get(&metadata.document_id) else {
                    continue;
                };
                let document_id =
                    GraphNodeId::new(NodeKind::Document, &document.id).map_err(internal_error)?;
                let invalidation_key = format!(
                    "document:{}@sha256:{}",
                    document.id, document.content_revision
                );
                if let Some(thread_key) = metadata.thread_key {
                    threads
                        .entry(thread_key)
                        .or_default()
                        .push(document.id.clone());
                }
                for (kind, values) in [
                    (EdgeKind::AuthoredBy, metadata.authors),
                    (EdgeKind::Mentions, metadata.entities),
                ] {
                    for value in values {
                        let entity_id = GraphNodeId::new(
                            NodeKind::Entity,
                            serde_json::json!([kind, value.clone()]).to_string(),
                        )
                        .map_err(internal_error)?;
                        if entity_nodes.insert(entity_id.clone()) {
                            nodes.push(GraphNode {
                                contract_version: GraphContract::VERSION,
                                id: entity_id.clone(),
                                kind: NodeKind::Entity,
                                label: value.clone(),
                                project: document.project.clone(),
                                source: Some(document.source.clone()),
                                canonical_record_id: None,
                                document_id: None,
                                updated_at: document.updated_at.clone(),
                                acl: document.acl.clone(),
                                content_revision: document.content_revision.clone(),
                                lifecycle_status: "active",
                                derived: None,
                            });
                        }
                        edges.push(
                            GraphEdge::new(
                                document_id.clone(),
                                entity_id,
                                kind,
                                EdgeOrigin::Explicit,
                                &document.updated_at,
                                &document.project,
                                document.acl.clone(),
                                RelationshipSupport {
                                    record_ids: vec![document.id.clone()],
                                    invalidation_keys: vec![invalidation_key.clone()],
                                },
                            )
                            .map_err(internal_error)?,
                        );
                    }
                }
            }
            for document_ids in threads.values_mut() {
                document_ids.sort_by(|left, right| {
                    let left = graph_documents.get(left).expect("known thread document");
                    let right = graph_documents.get(right).expect("known thread document");
                    left.updated_at
                        .cmp(&right.updated_at)
                        .then_with(|| left.id.cmp(&right.id))
                });
                document_ids.dedup();
                for pair in document_ids.windows(2) {
                    let left = graph_documents
                        .get(&pair[0])
                        .expect("known thread document");
                    let right = graph_documents
                        .get(&pair[1])
                        .expect("known thread document");
                    let Ok(relationship_acl) = require_acl_intersection(&left.acl, &right.acl)
                    else {
                        continue;
                    };
                    edges.push(
                        GraphEdge::new(
                            GraphNodeId::new(NodeKind::Document, &left.id)
                                .map_err(internal_error)?,
                            GraphNodeId::new(NodeKind::Document, &right.id)
                                .map_err(internal_error)?,
                            EdgeKind::SameThread,
                            EdgeOrigin::Explicit,
                            &right.updated_at,
                            &right.project,
                            relationship_acl,
                            RelationshipSupport {
                                record_ids: vec![left.id.clone(), right.id.clone()],
                                invalidation_keys: vec![
                                    format!(
                                        "document:{}@sha256:{}",
                                        left.id, left.content_revision
                                    ),
                                    format!(
                                        "document:{}@sha256:{}",
                                        right.id, right.content_revision
                                    ),
                                ],
                            },
                        )
                        .map_err(internal_error)?,
                    );
                }
            }
            let mut source_documents = BTreeMap::<(String, String), Vec<&DocumentSummary>>::new();
            for document in graph_documents.values() {
                source_documents
                    .entry((document.project.clone(), document.source.clone()))
                    .or_default()
                    .push(document);
            }
            for documents in source_documents.values_mut() {
                documents.sort_by(|left, right| {
                    left.updated_at
                        .cmp(&right.updated_at)
                        .then_with(|| left.id.cmp(&right.id))
                });
                for pair in documents.windows(2) {
                    let older = pair[0];
                    let newer = pair[1];
                    let Ok(relationship_acl) = require_acl_intersection(&older.acl, &newer.acl)
                    else {
                        continue;
                    };
                    let support = RelationshipSupport {
                        record_ids: vec![older.id.clone(), newer.id.clone()],
                        invalidation_keys: vec![
                            format!("document:{}@sha256:{}", older.id, older.content_revision),
                            format!("document:{}@sha256:{}", newer.id, newer.content_revision),
                        ],
                    };
                    let older_id =
                        GraphNodeId::new(NodeKind::Document, &older.id).map_err(internal_error)?;
                    let newer_id =
                        GraphNodeId::new(NodeKind::Document, &newer.id).map_err(internal_error)?;
                    for (source_id, target_id, kind) in [
                        (older_id.clone(), newer_id.clone(), EdgeKind::Temporal),
                        (older_id.clone(), newer_id.clone(), EdgeKind::Nearby),
                        (newer_id, older_id, EdgeKind::Nearby),
                    ] {
                        edges.push(
                            GraphEdge::new(
                                source_id,
                                target_id,
                                kind,
                                EdgeOrigin::Derived,
                                &newer.updated_at,
                                &newer.project,
                                relationship_acl.clone(),
                                support.clone(),
                            )
                            .map_err(internal_error)?,
                        );
                    }
                }
            }
            if params.include_derived {
                let derived = derive_authorized_memories(
                    state,
                    principal,
                    params.project.as_deref(),
                    params.limit,
                )
                .map_err(internal_error)?;
                let mut memory_nodes = BTreeSet::new();
                for representation in derived.representations {
                    let node_kind = match representation.kind {
                        crate::derived::DerivedKind::Experience => NodeKind::Memory,
                        crate::derived::DerivedKind::Observation => NodeKind::Observation,
                        crate::derived::DerivedKind::MentalModel => NodeKind::MentalModel,
                        crate::derived::DerivedKind::Belief => NodeKind::MentalModel,
                    };
                    let derived_id =
                        GraphNodeId::new(node_kind, &representation.id).map_err(internal_error)?;
                    let supporting_memory_ids = representation.supporting_memory_ids.clone();
                    let contradicting_memory_ids = representation.contradicting_memory_ids.clone();
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: derived_id.clone(),
                        kind: node_kind,
                        label: bounded_graph_label(&representation.statement),
                        project: representation.project.clone(),
                        source: None,
                        canonical_record_id: None,
                        document_id: None,
                        updated_at: representation.freshness.clone(),
                        acl: representation.acl.clone(),
                        content_revision: representation.provenance.support_digest.clone(),
                        lifecycle_status: "active",
                        derived: Some(GraphDerivedMetadata {
                            representation_contract_version: representation.contract_version,
                            derivation_version: representation.provenance.engine_version,
                            memory_revision: representation.memory_revision,
                            supporting_memory_ids,
                            contradicting_memory_ids,
                            citation_authority: representation.citation_authority,
                        }),
                    });
                    for memory_id in representation.supporting_memory_ids {
                        let node_id = GraphNodeId::new(NodeKind::Memory, &memory_id)
                            .map_err(internal_error)?;
                        if memory_nodes.insert(node_id.clone()) {
                            nodes.push(GraphNode {
                                contract_version: GraphContract::VERSION,
                                id: node_id.clone(),
                                kind: NodeKind::Memory,
                                label: memory_id.clone(),
                                project: representation.project.clone(),
                                source: None,
                                canonical_record_id: Some(memory_id.clone()),
                                document_id: None,
                                updated_at: representation.freshness.clone(),
                                acl: representation.acl.clone(),
                                content_revision: representation.memory_revision.to_string(),
                                lifecycle_status: "active",
                                derived: None,
                            });
                        }
                        edges.push(
                            GraphEdge::new(
                                node_id,
                                derived_id.clone(),
                                EdgeKind::Supports,
                                EdgeOrigin::Derived,
                                &representation.freshness,
                                &representation.project,
                                representation.acl.clone(),
                                RelationshipSupport {
                                    record_ids: vec![memory_id.clone()],
                                    invalidation_keys: vec![format!(
                                        "memory:{memory_id}@revision:{}",
                                        representation.memory_revision
                                    )],
                                },
                            )
                            .and_then(|edge| edge.with_confidence(representation.confidence))
                            .map_err(internal_error)?,
                        );
                    }
                    for memory_id in representation.contradicting_memory_ids {
                        let node_id = GraphNodeId::new(NodeKind::Memory, &memory_id)
                            .map_err(internal_error)?;
                        if memory_nodes.insert(node_id.clone()) {
                            nodes.push(GraphNode {
                                contract_version: GraphContract::VERSION,
                                id: node_id.clone(),
                                kind: NodeKind::Memory,
                                label: memory_id.clone(),
                                project: representation.project.clone(),
                                source: None,
                                canonical_record_id: Some(memory_id.clone()),
                                document_id: None,
                                updated_at: representation.freshness.clone(),
                                acl: representation.acl.clone(),
                                content_revision: representation.memory_revision.to_string(),
                                lifecycle_status: "active",
                                derived: None,
                            });
                        }
                        edges.push(
                            GraphEdge::new(
                                node_id,
                                derived_id.clone(),
                                EdgeKind::Contradicts,
                                EdgeOrigin::Derived,
                                &representation.freshness,
                                &representation.project,
                                representation.acl.clone(),
                                RelationshipSupport {
                                    record_ids: vec![memory_id.clone()],
                                    invalidation_keys: vec![format!(
                                        "memory:{memory_id}@revision:{}",
                                        representation.memory_revision
                                    )],
                                },
                            )
                            .and_then(|edge| edge.with_confidence(representation.confidence))
                            .map_err(internal_error)?,
                        );
                    }
                }
                for relation in derived.relations {
                    let relation_id = GraphNodeId::new(NodeKind::MentalModel, &relation.id)
                        .map_err(internal_error)?;
                    let supporting_memory_ids = relation.supporting_memory_ids.clone();
                    nodes.push(GraphNode {
                        contract_version: GraphContract::VERSION,
                        id: relation_id.clone(),
                        kind: NodeKind::MentalModel,
                        label: bounded_graph_label(&format!(
                            "{}: {}",
                            relation.predicate, relation.object
                        )),
                        project: relation.project.clone(),
                        source: None,
                        canonical_record_id: None,
                        document_id: None,
                        updated_at: relation.freshness.clone(),
                        acl: relation.acl.clone(),
                        content_revision: relation.provenance.support_digest.clone(),
                        lifecycle_status: "active",
                        derived: Some(GraphDerivedMetadata {
                            representation_contract_version: relation.contract_version,
                            derivation_version: relation.provenance.engine_version,
                            memory_revision: relation.memory_revision,
                            supporting_memory_ids,
                            contradicting_memory_ids: Vec::new(),
                            citation_authority: relation.citation_authority,
                        }),
                    });
                    for memory_id in relation.supporting_memory_ids {
                        let node_id = GraphNodeId::new(NodeKind::Memory, &memory_id)
                            .map_err(internal_error)?;
                        if memory_nodes.insert(node_id.clone()) {
                            nodes.push(GraphNode {
                                contract_version: GraphContract::VERSION,
                                id: node_id.clone(),
                                kind: NodeKind::Memory,
                                label: memory_id.clone(),
                                project: relation.project.clone(),
                                source: None,
                                canonical_record_id: Some(memory_id.clone()),
                                document_id: None,
                                updated_at: relation.freshness.clone(),
                                acl: relation.acl.clone(),
                                content_revision: relation.memory_revision.to_string(),
                                lifecycle_status: "active",
                                derived: None,
                            });
                        }
                        edges.push(
                            GraphEdge::new(
                                node_id,
                                relation_id.clone(),
                                EdgeKind::Derives,
                                EdgeOrigin::Derived,
                                &relation.freshness,
                                &relation.project,
                                relation.acl.clone(),
                                RelationshipSupport {
                                    record_ids: vec![memory_id.clone()],
                                    invalidation_keys: vec![format!(
                                        "memory:{memory_id}@revision:{}",
                                        relation.memory_revision
                                    )],
                                },
                            )
                            .and_then(|edge| edge.with_confidence(relation.confidence))
                            .map_err(internal_error)?,
                        );
                    }
                }
            }
            edges.retain(|edge| state.graph_edge_kinds.contains(&edge.kind));
            if let Some(kind) = params.edge_kind {
                edges.retain(|edge| edge.kind == kind);
            }
            if let Some(origin) = params.origin {
                edges.retain(|edge| edge.origin == origin);
            }
            if let Some(minimum) = params.min_confidence {
                edges.retain(|edge| edge.confidence.is_some_and(|value| value >= minimum));
            }
            if params.edge_kind.is_some()
                || params.origin.is_some()
                || params.min_confidence.is_some()
            {
                let connected = edges
                    .iter()
                    .flat_map(|edge| [edge.source.clone(), edge.target.clone()])
                    .collect::<BTreeSet<_>>();
                nodes.retain(|node| connected.contains(&node.id));
            }
            let mut edge_keys = BTreeSet::new();
            edges.retain(|edge| {
                edge_keys.insert((
                    edge.source.clone(),
                    edge.target.clone(),
                    edge.kind,
                    edge.origin,
                ))
            });
            let mut truncated = next_cursor.is_some();
            if edges.len() > GraphContract::MAX_EDGES_PER_EXPANSION {
                edges.truncate(GraphContract::MAX_EDGES_PER_EXPANSION);
                truncated = true;
            }
            if nodes.len() > GraphContract::MAX_NODES_PER_EXPANSION {
                nodes.truncate(GraphContract::MAX_NODES_PER_EXPANSION);
                truncated = true;
                let visible = nodes
                    .iter()
                    .map(|node| node.id.clone())
                    .collect::<BTreeSet<_>>();
                edges.retain(|edge| {
                    visible.contains(&edge.source) && visible.contains(&edge.target)
                });
            }
            record_audit(
                state,
                principal,
                "graph.read",
                params.project.as_deref(),
                params.source.as_deref(),
                "succeeded",
                Some(page.documents.len()),
                started,
            );
            let mut response = GraphResponse {
                contract_version: GraphContract::VERSION,
                corpus_revision,
                response_bytes: 0,
                nodes,
                edges,
                next_cursor,
                truncated,
                limits: GraphResponseLimits {
                    page_size,
                    max_nodes: GraphContract::MAX_NODES_PER_EXPANSION,
                    max_edges: GraphContract::MAX_EDGES_PER_EXPANSION,
                    max_response_bytes: MAX_GRAPH_RESPONSE_BYTES,
                },
                derivation: GraphDerivationStatus {
                    version: GraphContract::DEFAULT_DERIVATION_VERSION,
                    mode: "request-derived",
                    semantic_neighbors_enabled: false,
                    enabled_edge_kinds: state.graph_edge_kinds.iter().copied().collect(),
                    disabled_edge_kinds: EdgeKind::ALL
                        .into_iter()
                        .filter(|kind| !state.graph_edge_kinds.contains(kind))
                        .collect(),
                    rebuild_required: false,
                    failures: Vec::new(),
                },
            };
            // Almost every page fits on its first encoding; only an oversized
            // one pays for per-item sizing and trimming.
            let mut body = encode_graph_response(&mut response).map_err(internal_error)?;
            if body.len() > MAX_GRAPH_RESPONSE_BYTES {
                fit_graph_response(&mut response, MAX_GRAPH_RESPONSE_BYTES)
                    .map_err(internal_error)?;
                loop {
                    body = encode_graph_response(&mut response).map_err(internal_error)?;
                    if body.len() <= MAX_GRAPH_RESPONSE_BYTES {
                        break;
                    }
                    response.truncated = true;
                    if response.edges.pop().is_some() {
                        continue;
                    }
                    if response.nodes.pop().is_none() {
                        return Err(ApiError::new(
                            StatusCode::INSUFFICIENT_STORAGE,
                            "graph response cannot fit the configured byte budget".into(),
                        ));
                    }
                }
            }
            Ok(body)
        }
        Err(error) => {
            record_audit(
                state,
                principal,
                "graph.read",
                params.project.as_deref(),
                params.source.as_deref(),
                "failed",
                None,
                started,
            );
            state.metrics.record(principal, PrincipalMetric::Error);
            Err(internal_error(error).into())
        }
    }
}

pub(super) fn bounded_graph_label(value: &str) -> String {
    if value.len() <= MAX_GRAPH_LABEL_BYTES {
        return value.to_string();
    }
    let mut end = MAX_GRAPH_LABEL_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// Trims edges, then nodes, from the end until the response fits `budget`,
/// sizing each item once instead of re-serializing the whole response per
/// popped item. The estimate is conservative (it assumes the widest
/// `response_bytes` and `truncated` values), so the exact check that follows
/// normally passes on its first iteration.
pub(super) fn fit_graph_response(response: &mut GraphResponse, budget: usize) -> Result<()> {
    fn json_array_bytes(sizes: &[usize]) -> usize {
        sizes.iter().sum::<usize>() + sizes.len().saturating_sub(1)
    }
    let nodes = std::mem::take(&mut response.nodes);
    let edges = std::mem::take(&mut response.edges);
    let (truncated, response_bytes) = (response.truncated, response.response_bytes);
    response.truncated = false;
    response.response_bytes = usize::MAX;
    let base = serde_json::to_vec(&*response).map(|encoded| encoded.len());
    response.truncated = truncated;
    response.response_bytes = response_bytes;
    response.nodes = nodes;
    response.edges = edges;
    let base = base?;
    let mut node_sizes = response
        .nodes
        .iter()
        .map(|node| serde_json::to_vec(node).map(|encoded| encoded.len()))
        .collect::<serde_json::Result<Vec<_>>>()?;
    let mut edge_sizes = response
        .edges
        .iter()
        .map(|edge| serde_json::to_vec(edge).map(|encoded| encoded.len()))
        .collect::<serde_json::Result<Vec<_>>>()?;
    let total =
        |nodes: &[usize], edges: &[usize]| base + json_array_bytes(nodes) + json_array_bytes(edges);
    if total(&node_sizes, &edge_sizes) <= budget {
        return Ok(());
    }
    response.truncated = true;
    while total(&node_sizes, &edge_sizes) > budget && edge_sizes.pop().is_some() {}
    while total(&node_sizes, &edge_sizes) > budget && node_sizes.pop().is_some() {}
    response.edges.truncate(edge_sizes.len());
    response.nodes.truncate(node_sizes.len());
    Ok(())
}

#[cfg(test)]
pub(super) fn graph_response_bytes(response: &mut GraphResponse) -> Result<usize> {
    encode_graph_response(response).map(|body| body.len())
}

/// Encodes the response once, with `response_bytes` set to the length of
/// that encoding. The field is written as `0` and then replaced by the final
/// length, whose digit count is folded into the length it reports.
pub(super) fn encode_graph_response(response: &mut GraphResponse) -> Result<Vec<u8>> {
    const PLACEHOLDER: &[u8] = b",\"response_bytes\":0,";
    response.response_bytes = 0;
    let mut body = serde_json::to_vec(response)?;
    // The field follows the constant contract version and the numeric
    // revision, so its first occurrence is near the start of the body.
    let Some(at) = body
        .windows(PLACEHOLDER.len())
        .take(256)
        .position(|window| window == PLACEHOLDER)
    else {
        anyhow::bail!("graph response encoding has no response_bytes field");
    };
    let without_value = body.len() - 1;
    let mut bytes = body.len();
    loop {
        let next = without_value + decimal_digits(bytes);
        if next == bytes {
            break;
        }
        bytes = next;
    }
    let value = at + PLACEHOLDER.len() - 2;
    body.splice(value..=value, bytes.to_string().into_bytes());
    debug_assert_eq!(body.len(), bytes);
    response.response_bytes = bytes;
    Ok(body)
}

fn decimal_digits(value: usize) -> usize {
    value
        .checked_ilog10()
        .map_or(1, |digits| digits as usize + 1)
}

fn graph_cursor_scope(
    params: &GraphParams,
    acl: &[String],
    enabled_edge_kinds: &BTreeSet<EdgeKind>,
) -> String {
    let mut acl = acl.to_vec();
    acl.sort();
    acl.dedup();
    let payload = serde_json::json!({
        "project": params.project,
        "source": params.source,
        "query": params.query,
        "edge_kind": params.edge_kind,
        "origin": params.origin,
        "min_confidence": params.min_confidence,
        "include_derived": params.include_derived,
        "acl": acl,
        "enabled_edge_kinds": enabled_edge_kinds.iter().copied().collect::<Vec<_>>(),
    });
    let digest = Sha256::digest(payload.to_string().as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_graph_cursor(
    value: &str,
    corpus_revision: u64,
    scope_hash: &str,
) -> Result<DocumentCursor, ApiError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid graph cursor".into()))?;
    if bytes.len() > 1024 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid graph cursor".into(),
        ));
    }
    let cursor: EncodedGraphCursor = serde_json::from_slice(&bytes)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid graph cursor".into()))?;
    if cursor.contract_version != GraphContract::VERSION
        || cursor.scope_hash != scope_hash
        || cursor.corpus_revision != corpus_revision
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "stale graph cursor".into(),
        ));
    }
    validate_document_id(&cursor.id)
        .map_err(|_| (StatusCode::BAD_REQUEST, "invalid graph cursor".into()))?;
    if cursor.updated_at.len() > 64
        || chrono::DateTime::parse_from_rfc3339(&cursor.updated_at).is_err()
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid graph cursor".into(),
        ));
    }
    Ok(DocumentCursor {
        updated_at: cursor.updated_at,
        id: cursor.id,
    })
}

fn encode_graph_cursor(
    document: &DocumentSummary,
    corpus_revision: u64,
    scope_hash: &str,
) -> Result<String, ApiError> {
    serde_json::to_vec(&EncodedGraphCursor {
        contract_version: GraphContract::VERSION.into(),
        corpus_revision,
        scope_hash: scope_hash.into(),
        updated_at: document.updated_at.clone(),
        id: document.id.clone(),
    })
    .map(|value| URL_SAFE_NO_PAD.encode(value))
    .map_err(|error| ApiError::from(internal_error(error.into())))
}
