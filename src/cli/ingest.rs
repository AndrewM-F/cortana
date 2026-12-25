use super::*;
use cortana::connectors::SourceStop;

pub(crate) async fn ingest(store: &Store, embedder: &dyn Embedder, input: &str) -> Result<()> {
    let reader: Box<dyn BufRead> = if input == "-" {
        Box::new(std::io::BufReader::new(std::io::stdin()))
    } else {
        Box::new(std::io::BufReader::new(
            std::fs::File::open(input).with_context(|| format!("failed to open {input}"))?,
        ))
    };
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: DIRECT_INGEST_MAX_DOCUMENTS,
            max_bytes: DIRECT_INGEST_MAX_BYTES,
            max_seconds: DIRECT_INGEST_MAX_SECONDS,
            document_batch_size: 64,
            request_concurrency: embedder.request_concurrency().max(1),
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let mut reader = reader;
    let mut documents = Vec::with_capacity(64);
    let started = Instant::now();
    let mut document_count = 0usize;
    let mut content_bytes = 0u64;
    let mut line = Vec::new();
    while read_bounded_line(&mut reader, &mut line, MAX_JSONL_LINE_BYTES)? {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let mut document: Document =
            serde_json::from_slice(&line).context("invalid Document JSONL")?;
        // The web app and API cannot list documents without a project.
        if document.project.is_empty() {
            document.project = "default".into();
        }
        document_count = document_count.saturating_add(1);
        anyhow::ensure!(
            document_count <= DIRECT_INGEST_MAX_DOCUMENTS,
            "direct ingest exceeds the {DIRECT_INGEST_MAX_DOCUMENTS} document safety limit"
        );
        content_bytes = content_bytes.saturating_add(document.content.len() as u64);
        anyhow::ensure!(
            content_bytes <= DIRECT_INGEST_MAX_BYTES,
            "direct ingest exceeds the {DIRECT_INGEST_MAX_BYTES} byte safety limit"
        );
        anyhow::ensure!(
            started.elapsed() <= Duration::from_secs(DIRECT_INGEST_MAX_SECONDS),
            "direct ingest exceeded the {DIRECT_INGEST_MAX_SECONDS} second safety limit"
        );
        documents.push(document);
        if documents.len() == 64 {
            ingest_documents_controlled(
                store,
                embedder,
                std::mem::take(&mut documents),
                "direct-ingest",
                cortana::config::SecretPolicy::Redact,
                &control,
            )
            .await?;
        }
    }
    if !documents.is_empty() {
        ingest_documents_controlled(
            store,
            embedder,
            documents,
            "direct-ingest",
            cortana::config::SecretPolicy::Redact,
            &control,
        )
        .await?;
    }
    cancellation.stop();
    Ok(())
}

#[derive(Deserialize)]
struct EmbeddedImportChunk {
    content: String,
    embedding: Vec<f32>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EmbeddedImportLine {
    Document {
        embedding_fingerprint: String,
        document: Box<Document>,
        chunks: Vec<EmbeddedImportChunk>,
    },
    Complete {
        records: usize,
    },
}

pub(crate) fn import_embeddings(
    store: &Store,
    embedder: &dyn Embedder,
    input: &str,
    dimension: usize,
    cache_max_entries: usize,
    reconcile: bool,
) -> Result<()> {
    let reader: Box<dyn BufRead> = if input == "-" {
        Box::new(std::io::BufReader::new(std::io::stdin()))
    } else {
        Box::new(std::io::BufReader::new(
            std::fs::File::open(input).with_context(|| format!("failed to open {input}"))?,
        ))
    };
    let expected_fingerprint = embedder.fingerprint();
    let mut imported = 0_usize;
    let mut unchanged = 0_usize;
    let mut secret_documents_skipped = 0_usize;
    let mut completed = false;
    let mut identities = std::collections::HashSet::<(String, String)>::new();
    let mut seen = std::collections::HashMap::<(String, String), Vec<String>>::new();
    for (line_number, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let record: EmbeddedImportLine = serde_json::from_str(&line)
            .with_context(|| format!("invalid embedded JSONL at line {}", line_number + 1))?;
        let (embedding_fingerprint, document, embedded_chunks) = match record {
            EmbeddedImportLine::Document {
                embedding_fingerprint,
                document,
                chunks,
            } => (embedding_fingerprint, document, chunks),
            EmbeddedImportLine::Complete { records } => {
                anyhow::ensure!(
                    !completed,
                    "duplicate embedded import completion record at line {}",
                    line_number + 1
                );
                anyhow::ensure!(
                    records == imported + unchanged + secret_documents_skipped,
                    "embedded import is incomplete: expected {records} records, received {}",
                    imported + unchanged + secret_documents_skipped
                );
                completed = true;
                continue;
            }
        };
        anyhow::ensure!(
            !completed,
            "embedded import contains data after its completion record at line {}",
            line_number + 1
        );
        anyhow::ensure!(
            embedding_fingerprint == expected_fingerprint,
            "embedding fingerprint mismatch at line {}: expected {}",
            line_number + 1,
            expected_fingerprint
        );
        anyhow::ensure!(
            !embedded_chunks.is_empty(),
            "embedded record has no chunks at line {}",
            line_number + 1
        );
        anyhow::ensure!(
            !document.source.trim().is_empty()
                && !document.source_id.trim().is_empty()
                && !document.source.contains('\0')
                && !document.source_id.contains('\0'),
            "embedded document identity is empty or contains NUL at line {}",
            line_number + 1
        );
        // Stored identity is (source, source_id), independent of project.
        // A repeated identity can otherwise move a row or disguise a missing
        // record while the completion count still passes.
        anyhow::ensure!(
            identities.insert((document.source.clone(), document.source_id.clone())),
            "duplicate embedded document identity at line {}",
            line_number + 1
        );
        let mut scanned_document = (*document).clone();
        let document_scan = cortana::secret_scanning::redact_document(&mut scanned_document);
        let contains_secret_chunk = embedded_chunks
            .iter()
            .any(|chunk| cortana::secret_scanning::contains_secret(&chunk.content));
        if document_scan.findings > 0 || contains_secret_chunk {
            store.apply_secret_scan_cleanup(&[(
                document.source.clone(),
                document.project.clone(),
                document.source_id.clone(),
            )])?;
            secret_documents_skipped = secret_documents_skipped.saturating_add(1);
            store.record_secret_scan_audit(0, 1)?;
            continue;
        }
        let chunks = embedded_chunks
            .into_iter()
            .map(|chunk| {
                anyhow::ensure!(
                    !chunk.content.trim().is_empty(),
                    "embedded record has an empty chunk at line {}",
                    line_number + 1
                );
                anyhow::ensure!(
                    chunk.embedding.len() == dimension,
                    "embedding dimension mismatch at line {}: expected {}",
                    line_number + 1,
                    dimension
                );
                Ok((chunk.content, chunk.embedding))
            })
            .collect::<Result<Vec<_>>>()?;
        let key = (document.source.clone(), document.project.clone());
        seen.entry(key)
            .or_default()
            .push(document.source_id.clone());
        let changed = store.upsert_preserving_project_with_fingerprint(
            &document,
            &chunks,
            &expected_fingerprint,
        )?;
        if changed {
            imported += 1;
        } else {
            unchanged += 1;
        }
        if (imported + unchanged).is_multiple_of(1_000) {
            eprintln!("imported embedded records: changed={imported} unchanged={unchanged}");
        }
    }
    anyhow::ensure!(
        completed,
        "embedded import ended without a valid completion record; no reconciliation was performed"
    );
    let mut deleted = 0_usize;
    if reconcile {
        for ((source, project), source_ids) in seen {
            deleted += store.reconcile(&source, &project, &source_ids)?;
        }
    }
    store.prune_embedding_cache(cache_max_entries)?;
    println!(
        "imported embeddings changed={imported} unchanged={unchanged} skipped_secrets={secret_documents_skipped} deleted={deleted}"
    );
    Ok(())
}

#[cfg(test)]
pub(super) async fn ingest_documents(
    store: &Store,
    embedder: &dyn Embedder,
    documents: Vec<Document>,
) -> Result<()> {
    let cancellation = Cancellation::inert();
    let control = SourceControl {
        limits: SourceLimits {
            max_documents: usize::MAX,
            max_bytes: u64::MAX,
            max_seconds: 24 * 60 * 60,
            document_batch_size: usize::MAX,
            request_concurrency: embedder.request_concurrency().max(1),
        },
        started: Instant::now(),
        cancellation: &cancellation,
        progress: None,
    };
    let result = ingest_documents_controlled(
        store,
        embedder,
        documents,
        "direct-ingest",
        cortana::config::SecretPolicy::Redact,
        &control,
    )
    .await;
    cancellation.stop();
    result
}

pub(super) async fn ingest_documents_controlled(
    store: &Store,
    embedder: &dyn Embedder,
    documents: Vec<Document>,
    source: &str,
    secret_policy: cortana::config::SecretPolicy,
    control: &SourceControl<'_>,
) -> Result<()> {
    let mut documents_to_ingest = Vec::with_capacity(documents.len());
    let mut identities_to_delete = Vec::new();
    let mut secret_documents_redacted = 0_usize;
    let mut secret_documents_skipped = 0_usize;
    let mut processed_documents = 0_usize;
    let mut processed_bytes = 0_u64;
    for mut document in documents {
        control.check(source)?;
        processed_documents = processed_documents.saturating_add(1);
        processed_bytes = processed_bytes
            .saturating_add(u64::try_from(document.content.len()).unwrap_or(u64::MAX));
        let report =
            match cortana::secret_scanning::redact_document_with_cancellation(&mut document, || {
                control.check(source).is_err()
            }) {
                Some(report) => report,
                None => {
                    control.check(source)?;
                    anyhow::bail!("source {source} secret scan was interrupted")
                }
            };
        if report.findings > 0 {
            let skipped =
                report.unsafe_identity || secret_policy == cortana::config::SecretPolicy::Skip;
            // Removing a copy also clears the caches of every source, so
            // leave one that was stored after redaction in place.
            if skipped || store.stored_copy_holds_secret(&document.source, &document.source_id)? {
                identities_to_delete.push((
                    document.source.clone(),
                    document.project.clone(),
                    document.source_id.clone(),
                ));
            }
            if skipped {
                secret_documents_skipped = secret_documents_skipped.saturating_add(1);
                continue;
            }
            secret_documents_redacted = secret_documents_redacted.saturating_add(1);
        }
        documents_to_ingest.push(document);
    }
    if secret_documents_redacted > 0 || secret_documents_skipped > 0 {
        if !identities_to_delete.is_empty() {
            store.apply_secret_scan_cleanup(&identities_to_delete)?;
        }
        store.record_secret_scan_audit(secret_documents_redacted, secret_documents_skipped)?;
        if let Some(progress) = &control.progress {
            progress.store.record_sync_secret_scan(
                &progress.run_id,
                secret_documents_redacted,
                secret_documents_skipped,
            )?;
        }
    }

    let mut changed = 0_usize;
    let mut unchanged = 0_usize;
    let mut pending = Vec::new();
    let mut pending_chunks = 0;
    for document in documents_to_ingest {
        control.check(source)?;
        if !store.needs_structured_update(&document)? {
            store.refresh_timestamp(&document)?;
            unchanged += 1;
            if unchanged.is_multiple_of(64) {
                control.record_progress(processed_documents, processed_bytes)?;
            }
            continue;
        }
        let chunks = chunk_document(&document);
        pending_chunks += chunks.len();
        pending.push((document, chunks));
        if pending_chunks >= EMBEDDING_REQUEST_SIZE * control.limits.request_concurrency {
            flush_ingest_batch(
                store,
                embedder,
                &mut pending,
                &mut changed,
                &mut unchanged,
                source,
                control,
            )
            .await?;
            control.record_progress(processed_documents, processed_bytes)?;
            pending_chunks = 0;
        }
    }
    flush_ingest_batch(
        store,
        embedder,
        &mut pending,
        &mut changed,
        &mut unchanged,
        source,
        control,
    )
    .await?;
    control.record_progress(processed_documents, processed_bytes)?;
    println!("ingested changed={changed} unchanged={unchanged}");
    Ok(())
}

pub(super) async fn flush_ingest_batch(
    store: &Store,
    embedder: &dyn Embedder,
    pending: &mut Vec<(Document, Vec<ChunkSpec>)>,
    changed: &mut usize,
    unchanged: &mut usize,
    source: &str,
    control: &SourceControl<'_>,
) -> Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    control.check(source)?;
    // Move the batch out while embedding. This lets us commit documents as
    // soon as all of their chunks are available and put only the unfinished
    // tail back into `pending` when a provider timeout/cancellation occurs.
    // A retry can then use `needs_update` to skip the already-committed prefix
    // instead of re-embedding the entire batch.
    let documents = std::mem::take(pending);
    let input = documents
        .iter()
        .flat_map(|(_, chunks)| chunks.iter().map(|chunk| chunk.content.clone()))
        .collect::<Vec<_>>();
    let mut vectors = vec![None; input.len()];
    let mut committed_documents = 0usize;
    let mut vector_offset = 0usize;
    let embedding_requests = stream::iter(input.chunks(EMBEDDING_REQUEST_SIZE).enumerate())
        .map(|(request_index, request)| async move {
            let start = request_index * EMBEDDING_REQUEST_SIZE;
            let expected = request.len();
            let vectors = embedder.embed(request).await?;
            anyhow::ensure!(
                vectors.len() == expected,
                "embedding provider returned {} vectors for a request containing {} inputs",
                vectors.len(),
                expected
            );
            Ok::<_, anyhow::Error>((start, vectors))
        })
        .buffer_unordered(control.limits.request_concurrency);
    let embed_and_commit = async {
        tokio::pin!(embedding_requests);
        // Empty documents do not produce embedding requests, but they still
        // need to replace any previously indexed chunks. Commit that prefix
        // before waiting on the provider so an all-empty batch is valid too.
        while committed_documents < documents.len() && documents[committed_documents].1.is_empty() {
            let chunks = Vec::new();
            if store.upsert_structured(&documents[committed_documents].0, &chunks)? {
                *changed += 1;
            } else {
                *unchanged += 1;
            }
            committed_documents += 1;
        }
        while let Some((start, request_vectors)) = embedding_requests.try_next().await? {
            for (offset, vector) in request_vectors.into_iter().enumerate() {
                vectors[start + offset] = Some(vector);
            }

            while committed_documents < documents.len() {
                let specs = &documents[committed_documents].1;
                let end = vector_offset + specs.len();
                anyhow::ensure!(
                    end <= vectors.len(),
                    "embedding provider returned vectors outside the input range"
                );
                if vectors[vector_offset..end].iter().any(Option::is_none) {
                    break;
                }
                let chunks = specs
                    .iter()
                    .enumerate()
                    .map(|(offset, spec)| {
                        Ok::<_, anyhow::Error>((
                            spec.clone(),
                            vectors[vector_offset + offset]
                                .take()
                                .context("embedding vector disappeared before commit")?,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                if store.upsert_structured(&documents[committed_documents].0, &chunks)? {
                    *changed += 1;
                } else {
                    *unchanged += 1;
                }
                committed_documents += 1;
                vector_offset = end;
                if committed_documents.is_multiple_of(100) || committed_documents == documents.len()
                {
                    tracing::info!(
                        committed_documents,
                        remaining_documents = documents.len().saturating_sub(committed_documents),
                        "ingestion progress"
                    );
                }
            }
        }
        anyhow::ensure!(
            committed_documents == documents.len(),
            "embedding provider completed without enough vectors for every document"
        );
        Ok::<_, anyhow::Error>(())
    };
    let remaining = control.remaining(source)?;
    let cancellation = wait_for_cancellation(control.cancellation);
    let result: Result<()> = tokio::select! {
        result = tokio::time::timeout(remaining, embed_and_commit) => {
            result
                .map_err(|_| SourceStop::BudgetExceeded(format!("source {source} exceeded its duration budget during embedding")))??;
            Ok(())
        }
        () = cancellation => {
            Err(SourceStop::Cancelled(format!("source {source} cancelled during embedding before reconciliation")).into())
        }
    };
    if let Err(error) = result {
        pending.extend(documents.into_iter().skip(committed_documents));
        return Err(error);
    }
    control.check(source)?;
    Ok(())
}

async fn wait_for_cancellation(cancellation: &Cancellation) {
    while !cancellation.is_requested() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Read one line into `line` without its terminator, refusing a line longer
/// than `maximum` bytes before buffering more than that. Returns `false` at
/// the end of input.
fn read_bounded_line(reader: &mut dyn BufRead, line: &mut Vec<u8>, maximum: usize) -> Result<bool> {
    line.clear();
    let read = reader
        .take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1))
        .read_until(b'\n', line)?;
    if read == 0 {
        return Ok(false);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    anyhow::ensure!(
        line.len() <= maximum,
        "direct ingest JSONL line exceeds the {maximum} byte safety limit"
    );
    Ok(true)
}
