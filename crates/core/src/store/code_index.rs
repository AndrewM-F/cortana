use super::*;

impl Store {
    /// Search the rebuildable code-symbol projection after applying document ACLs.
    /// Exact identifiers rank before qualified-name, signature, and documentation matches.
    pub fn search_code_symbols(
        &self,
        query: &str,
        project: Option<&str>,
        source: Option<&str>,
        filters: &CodeSymbolFilters,
        principal_acl: &[String],
        limit: usize,
    ) -> Result<Vec<SymbolSearchHit>> {
        let limit = limit.clamp(1, crate::model::MAX_RESULT_LIMIT);
        let query = query.trim().to_ascii_lowercase();
        anyhow::ensure!(!query.is_empty(), "code symbol query is empty");
        let reader = self.reader();
        // The scan-budget count and the scan read one snapshot.
        let connection = reader.unchecked_transaction()?;
        let scope = document_scope_filter(project, source);
        let code_branch = self.code_branch.as_ref();
        let branch = CodeBranch::name(code_branch);
        let branch_filter = CodeBranch::filter(code_branch, 3);
        let index_count: i64 = connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM code_indexes ci JOIN documents d ON d.id=ci.document_id
                 WHERE {scope} AND {branch_filter}"
            ),
            params![project, source, branch],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            usize::try_from(index_count).unwrap_or(usize::MAX) <= MAX_CODE_INDEX_SCAN,
            "code symbol index scan budget exceeded"
        );
        // A symbol matches only when the query occurs in one of its text
        // fields, and those fields are stored verbatim in `output_json`
        // whenever the query has no character JSON escapes. Such a query
        // skips every projection that cannot contain it without parsing it
        // (400 code files of 21 KB: 17.7 -> 2.5 ms). A space could join two
        // fields in the match below; ASCII makes `LIKE`'s case folding the
        // same as `to_ascii_lowercase`. `_` and `%` in the query only widen
        // the pattern, which is safe for a prefilter, and the length bound
        // stays far below SQLite's LIKE pattern limit.
        let prefilter = query.len() <= 1024
            && query.is_ascii()
            && !query
                .chars()
                .any(|character| matches!(character, '"' | '\\' | ' ') || character.is_control());
        let mut statement = connection.prepare(&format!(
            "SELECT ci.document_id,ci.output_json,d.acl_json FROM code_indexes ci
             JOIN documents d ON d.id=ci.document_id
             WHERE {scope} AND {branch_filter} AND (?4 IS NULL OR ci.output_json LIKE ?4)"
        ))?;
        let pattern = prefilter.then(|| format!("%{query}%"));
        let mut rows = statement.query(params![project, source, branch, pattern])?;
        let mut acl_decisions = HashMap::<String, Option<bool>>::new();
        let mut matches = Vec::new();
        let mut scanned = 0_usize;
        while let Some(row) = rows.next()? {
            let Some(output) =
                visible_code_index_output::<ParseOutput>(row, &mut acl_decisions, principal_acl)?
            else {
                continue;
            };
            for symbol in output.symbols {
                scanned = scanned.saturating_add(1);
                anyhow::ensure!(
                    scanned <= MAX_CODE_SYMBOL_SCAN,
                    "code symbol scan budget exceeded"
                );
                if filters
                    .repository_id
                    .as_deref()
                    .is_some_and(|value| symbol.repository_id.as_deref() != Some(value))
                    || filters
                        .revision
                        .as_deref()
                        .is_some_and(|value| symbol.revision.as_deref() != Some(value))
                    || filters
                        .language
                        .is_some_and(|value| symbol.language != value)
                    || filters
                        .file
                        .as_deref()
                        .is_some_and(|value| symbol.file != value)
                    || filters
                        .qualified_name
                        .as_deref()
                        .is_some_and(|value| symbol.qualified_name != value)
                {
                    continue;
                }
                let exact = symbol.name.eq_ignore_ascii_case(&query)
                    || symbol.qualified_name.eq_ignore_ascii_case(&query);
                let searchable = format!(
                    "{} {} {} {}",
                    symbol.name,
                    symbol.qualified_name,
                    symbol.signature,
                    symbol.documentation.as_deref().unwrap_or_default()
                )
                .to_ascii_lowercase();
                if exact || searchable.contains(&query) {
                    matches.push((exact, symbol));
                }
            }
        }
        matches.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.qualified_name.cmp(&right.1.qualified_name))
                .then_with(|| left.1.file.cmp(&right.1.file))
        });
        let exact_count = matches.iter().filter(|(exact, _)| *exact).count();
        Ok(matches
            .into_iter()
            .take(limit)
            .map(|(exact, symbol)| SymbolSearchHit {
                symbol,
                exact,
                ambiguous: exact && exact_count > 1,
            })
            .collect())
    }

    /// Return a bounded, ACL-filtered graph page. Resolution and traversal operate only over
    /// visible indexes, are repository/revision scoped, and never guess ambiguous targets.
    #[allow(clippy::too_many_arguments)]
    pub fn code_relations(
        &self,
        symbol_id: &str,
        project: Option<&str>,
        principal_acl: &[String],
        query: RelationQuery,
        depth: usize,
        after_id: Option<&str>,
        limit: usize,
    ) -> Result<RelationPage> {
        let limit = limit.clamp(1, crate::model::MAX_RESULT_LIMIT);
        let reader = self.reader();
        // The scan-budget count and the scan read one snapshot.
        let connection = reader.unchecked_transaction()?;
        let scope = document_scope_filter(project, None);
        let code_branch = self.code_branch.as_ref();
        let branch = CodeBranch::name(code_branch);
        let branch_filter = CodeBranch::filter(code_branch, 3);
        let index_count: i64 = connection.query_row(
            &format!(
                "SELECT COUNT(*) FROM code_indexes ci JOIN documents d ON d.id=ci.document_id
                 WHERE {scope} AND {branch_filter}"
            ),
            params![project, Option::<&str>::None, branch],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            usize::try_from(index_count).unwrap_or(usize::MAX) <= MAX_CODE_INDEX_SCAN,
            "code relation index scan budget exceeded"
        );
        let mut statement = connection.prepare(&format!(
            "SELECT ci.document_id,ci.output_json,d.acl_json FROM code_indexes ci
             JOIN documents d ON d.id=ci.document_id WHERE {scope} AND {branch_filter}"
        ))?;
        let mut rows = statement.query(params![project, Option::<&str>::None, branch])?;
        let mut acl_decisions = HashMap::<String, Option<bool>>::new();
        let mut relations = Vec::<CodeRelation>::new();
        let mut symbols = HashMap::<(Option<String>, Option<String>, String), Vec<String>>::new();
        while let Some(row) = rows.next()? {
            let Some(output) = visible_code_index_output::<RelationScanOutput>(
                row,
                &mut acl_decisions,
                principal_acl,
            )?
            else {
                continue;
            };
            for symbol in output.symbols {
                for name in [symbol.name, symbol.qualified_name] {
                    symbols
                        .entry((symbol.repository_id.clone(), symbol.revision.clone(), name))
                        .or_default()
                        .push(symbol.id.clone());
                }
            }
            anyhow::ensure!(
                relations.len().saturating_add(output.relations.len()) <= MAX_CODE_RELATION_SCAN,
                "code relation scan budget exceeded"
            );
            relations.extend(output.relations);
        }

        for relation in &mut relations {
            if relation.to_symbol_id.is_some() {
                continue;
            }
            let key = (
                relation.repository_id.clone(),
                relation.revision.clone(),
                relation.to_name.clone(),
            );
            if let Some(candidates) = symbols.get(&key) {
                let unique = candidates.iter().collect::<HashSet<_>>();
                if unique.len() == 1 {
                    relation.to_symbol_id = unique.into_iter().next().cloned();
                    relation.resolved = true;
                    relation.origin = RelationOrigin::Resolved;
                    relation.confidence = relation.confidence.max(0.9);
                } else if unique.len() > 1 {
                    relation.origin = RelationOrigin::Ambiguous;
                    relation.resolved = false;
                    relation.confidence = relation.confidence.min(0.5);
                }
            }
        }

        let max_depth = match query {
            RelationQuery::Impact => depth.clamp(1, 3),
            _ => 1,
        };
        let mut frontier = HashSet::from([symbol_id.to_string()]);
        let mut visited = frontier.clone();
        let mut selected = Vec::<CodeRelation>::new();
        let mut selected_ids = HashSet::<String>::new();
        for _ in 0..max_depth {
            let mut next = HashSet::<String>::new();
            for relation in &relations {
                let from = relation.from_symbol_id.as_deref();
                let to = relation.to_symbol_id.as_deref();
                let include = match query {
                    RelationQuery::Neighborhood => {
                        from.is_some_and(|id| frontier.contains(id))
                            || to.is_some_and(|id| frontier.contains(id))
                    }
                    RelationQuery::Callers => {
                        relation.kind == RelationKind::Call
                            && to.is_some_and(|id| frontier.contains(id))
                    }
                    RelationQuery::Callees => {
                        relation.kind == RelationKind::Call
                            && from.is_some_and(|id| frontier.contains(id))
                    }
                    RelationQuery::Dependencies => {
                        matches!(
                            relation.kind,
                            RelationKind::Import | RelationKind::Dependency
                        ) && from.is_some_and(|id| frontier.contains(id))
                    }
                    RelationQuery::Impact => to.is_some_and(|id| frontier.contains(id)),
                };
                if !include {
                    continue;
                }
                if selected_ids.insert(relation.id.clone()) {
                    selected.push(relation.clone());
                }
                for adjacent in [from, to].into_iter().flatten() {
                    if !visited.contains(adjacent) {
                        next.insert(adjacent.to_string());
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            visited.extend(next.iter().cloned());
            frontier = next;
        }
        selected.sort_by(|left, right| left.id.cmp(&right.id));
        let total = selected.len();
        let start = after_id
            .and_then(|after| {
                selected
                    .iter()
                    .position(|relation| relation.id.as_str() > after)
            })
            .unwrap_or(0);
        let page = selected
            .iter()
            .skip(start)
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        let next_anchor = page.last().map(|relation| relation.id.clone());
        let truncated = start + page.len() < total;
        Ok(RelationPage {
            relations: page,
            next_cursor: truncated.then_some(next_anchor).flatten(),
            truncated,
        })
    }
}

/// Decode one `(document_id, output_json, acl_json)` row of a code-index
/// scan when the principal may see it. A row whose ACL or projection does
/// not parse is skipped with a warning instead of failing every symbol and
/// relation query; `StoredDocumentState` reports such a document as stale,
/// so the next sync of it rebuilds the row.
fn visible_code_index_output<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    acl_decisions: &mut HashMap<String, Option<bool>>,
    principal_acl: &[String],
) -> Result<Option<T>> {
    let acl_json = row.get_ref(2)?.as_str()?;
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
    match decision {
        Some(true) => {}
        Some(false) => return Ok(None),
        None => {
            tracing::warn!(
                document_id = row.get_ref(0)?.as_str()?,
                "skipping code index of a document with an unreadable ACL"
            );
            return Ok(None);
        }
    }
    match serde_json::from_str::<T>(row.get_ref(1)?.as_str()?) {
        Ok(output) => Ok(Some(output)),
        Err(error) => {
            tracing::warn!(
                document_id = row.get_ref(0)?.as_str()?,
                %error,
                "skipping unreadable code index projection; it is rebuilt on the next sync"
            );
            Ok(None)
        }
    }
}

/// The part of a stored [`ParseOutput`] that relation queries read. Symbol
/// signatures, documentation, spans and diagnostics are skipped by the
/// parser instead of being allocated for every visible file on every query
/// (400 files of 21 KB each).
#[derive(serde::Deserialize)]
struct RelationScanOutput {
    symbols: Vec<RelationScanSymbol>,
    relations: Vec<CodeRelation>,
}

#[derive(serde::Deserialize)]
struct RelationScanSymbol {
    id: String,
    name: String,
    qualified_name: String,
    repository_id: Option<String>,
    revision: Option<String>,
}

/// Time for parsing again a file whose first parse ran out of time. That one
/// runs inside a write transaction, on a machine that may be busy; this one
/// holds no lock.
const CODE_INDEX_RETRY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

impl Store {
    /// Parse a file again whose stored projection was cut short by the parser
    /// time budget. Its content is current, so nothing else would.
    pub(super) fn retry_timed_out_code_index(
        &self,
        document_id: &str,
        document: &Document,
    ) -> Result<()> {
        let timed_out = self
            .reader()
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM code_indexes
                 WHERE document_id=?1 AND status='timedout')",
            )?
            .query_row([document_id], |row| row.get::<_, bool>(0))?;
        if !timed_out {
            return Ok(());
        }
        let limits = ParseLimits {
            timeout: CODE_INDEX_RETRY_TIMEOUT,
            ..ParseLimits::default()
        };
        let mut output = TreeSitterParser.parse(document, &limits, &AtomicBool::new(false));
        if output.status == crate::code_intelligence::ParseStatus::TimedOut {
            return Ok(());
        }
        // The projection is what the ordinary limits give with enough time.
        output.cache_key = TreeSitterParser.cache_key(document, &ParseLimits::default());
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        // Another process may have stored other content since.
        let replaced = transaction.execute(
            "DELETE FROM code_indexes
             WHERE document_id=?1 AND status='timedout' AND cache_key=?2",
            params![document_id, output.cache_key],
        )?;
        if replaced == 1 {
            insert_code_index(&transaction, document_id, document, &output)?;
            bump_corpus_revision(&transaction)?;
        }
        transaction.commit()?;
        Ok(())
    }
}

pub(super) fn replace_code_index(
    transaction: &Transaction<'_>,
    document_id: &str,
    document: &Document,
) -> Result<()> {
    transaction
        .prepare_cached("DELETE FROM code_indexes WHERE document_id=?1")?
        .execute([document_id])?;
    if document.metadata.get("code").is_none() {
        return Ok(());
    }
    let output = TreeSitterParser.parse(document, &ParseLimits::default(), &AtomicBool::new(false));
    insert_code_index(transaction, document_id, document, &output)
}

fn insert_code_index(
    transaction: &Transaction<'_>,
    document_id: &str,
    document: &Document,
    output: &ParseOutput,
) -> Result<()> {
    let repository_id = document
        .metadata
        .get("code")
        .and_then(|value| value.get("repository_id"))
        .and_then(Value::as_str);
    let revision = document
        .metadata
        .get("code")
        .and_then(|value| value.get("revision"))
        .and_then(Value::as_str);
    let output_json = serde_json::to_string(output)?;
    transaction.execute(
        "INSERT INTO code_indexes(document_id,repository_id,revision,language,parser_version,content_hash,status,output_json,cache_key)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![document_id, repository_id, revision, output.language.as_str(), &output.parser_version,
            &output.content_hash, format!("{:?}", output.status).to_ascii_lowercase(), output_json,
            &output.cache_key],
    )?;
    Ok(())
}

/// Freshness columns of a stored code projection.
pub(super) struct StoredCodeIndex {
    pub(super) parser_version: String,
    /// `None` for rows written before the column existed and not backfilled;
    /// such a projection is rebuilt.
    pub(super) cache_key: Option<String>,
    /// Whether `output_json` holds a JSON object with symbol and relation
    /// arrays. A damaged projection is rebuilt even when its key matches.
    pub(super) readable: bool,
}

/// Compare the stored projection's columns with the document's parser cache
/// key, without parsing the stored projection JSON.
pub(super) fn code_index_current(document: &Document, stored: Option<&StoredCodeIndex>) -> bool {
    if document.metadata.get("code").is_none() {
        return stored.is_none();
    }
    stored.is_some_and(|stored| {
        stored.readable
            && stored.parser_version == TreeSitterParser.version()
            && stored.cache_key.as_deref()
                == Some(
                    TreeSitterParser
                        .cache_key(document, &ParseLimits::default())
                        .as_str(),
                )
    })
}

/// Fill `code_indexes.cache_key` from the stored projections once, so rows
/// written before the column existed are not all rebuilt on the next sync.
pub(super) fn backfill_code_index_cache_keys(connection: &mut Connection) -> Result<()> {
    ensure_column(connection, "code_indexes", "cache_key", "TEXT")?;
    let done = connection
        .query_row(
            "SELECT value FROM meta WHERE key='code_index_cache_key_schema'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .as_deref()
        == Some("1");
    if done {
        return Ok(());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "UPDATE code_indexes SET cache_key=json_extract(output_json,'$.cache_key')
         WHERE cache_key IS NULL AND json_valid(output_json)",
        [],
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES('code_index_cache_key_schema','1')
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [],
    )?;
    transaction.commit()?;
    Ok(())
}
