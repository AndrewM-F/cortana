//! Store and retrieval benchmark on a realistic synthetic corpus.
//!
//! Ignored by default. Run with:
//! `cargo test --release -p cortana-retrieval --test store_bench -- --ignored --nocapture`
//! `CORTANA_BENCH_DOCS` sets the corpus size (default 16000 documents, each
//! with four 384-dimension chunks) and `CORTANA_BENCH_MEMORIES` the number of
//! stored memories (default 2000).

use std::collections::HashSet;
use std::hint::black_box;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use cortana_retrieval::code_intelligence::{CodeSymbolFilters, RelationQuery};
use cortana_retrieval::memory::MemoryInput;
use cortana_retrieval::model::Document;
use cortana_retrieval::retrieval;
use cortana_retrieval::store::Store;

const DIMENSION: usize = 384;
const CHUNKS_PER_DOCUMENT: usize = 4;
const PROJECTS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
const SOURCES: [&str; 3] = ["notes", "mail", "wiki"];
const WORDS: [&str; 48] = [
    "deploy",
    "kernel",
    "budget",
    "invoice",
    "latency",
    "cache",
    "rollout",
    "schema",
    "vector",
    "index",
    "replica",
    "quorum",
    "ticket",
    "review",
    "release",
    "branch",
    "metric",
    "alert",
    "pager",
    "runbook",
    "tenant",
    "backup",
    "restore",
    "shard",
    "token",
    "router",
    "gateway",
    "queue",
    "worker",
    "cron",
    "billing",
    "contract",
    "vendor",
    "roadmap",
    "design",
    "sprint",
    "incident",
    "postmortem",
    "capacity",
    "storage",
    "network",
    "firewall",
    "certificate",
    "migration",
    "pipeline",
    "artifact",
    "compiler",
    "profiler",
];

/// Deterministic xorshift so every run builds the same corpus.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32 - 0.5
    }
}

fn embedding(rng: &mut Rng) -> Vec<f32> {
    (0..DIMENSION).map(|_| rng.unit()).collect()
}

fn prose(rng: &mut Rng, words: usize) -> String {
    let mut text = String::new();
    for index in 0..words {
        if index > 0 {
            text.push(' ');
        }
        text.push_str(WORDS[rng.below(WORDS.len())]);
    }
    text
}

fn acl_for(index: usize) -> Vec<String> {
    match index % 5 {
        0 => Vec::new(),
        1 | 2 => vec!["team-a".into()],
        3 => vec!["team-b".into()],
        _ => vec!["team-a".into(), "team-b".into()],
    }
}

fn prose_document(index: usize, rng: &mut Rng) -> (Document, Vec<(String, Vec<f32>)>) {
    let project = PROJECTS[index % PROJECTS.len()];
    let source = SOURCES[(index / PROJECTS.len()) % SOURCES.len()];
    let chunks = (0..CHUNKS_PER_DOCUMENT)
        .map(|_| (prose(rng, 70), embedding(rng)))
        .collect::<Vec<_>>();
    let content = chunks
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    // A third of documents link to an earlier document of the same source.
    let metadata = if index.is_multiple_of(3) && index > 12 {
        serde_json::json!({
            "links": [format!("doc-{}", index - 12)],
            "author": format!("author-{}", index % 17),
            "entities": [WORDS[index % WORDS.len()], WORDS[(index * 7) % WORDS.len()]],
            "thread_id": format!("thread-{}", index % 101),
        })
    } else {
        serde_json::json!({"author": format!("author-{}", index % 17)})
    };
    let document = Document {
        source: source.into(),
        source_id: format!("doc-{index}"),
        title: format!("{} {}", WORDS[index % WORDS.len()], index),
        content,
        uri: Some(format!("https://example.invalid/{source}/doc-{index}")),
        updated_at: Utc
            .timestamp_opt(1_700_000_000 + (index as i64) * 600, 0)
            .single()
            .expect("timestamp"),
        project: project.into(),
        acl: acl_for(index),
        metadata,
    };
    (document, chunks)
}

fn code_document(index: usize, rng: &mut Rng) -> (Document, Vec<(String, Vec<f32>)>) {
    let mut content = String::new();
    for function in 0..12 {
        let callee = (function + 1) % 12;
        content.push_str(&format!(
            "/// Handles {} for module {index}.\npub fn handler_{index}_{function}(value: u32) -> u32 {{\n    helper_{callee}(value) + shared_helper(value)\n}}\n\n",
            WORDS[(index + function) % WORDS.len()]
        ));
    }
    content.push_str("pub fn shared_helper(value: u32) -> u32 { value }\n");
    let document = Document {
        source: "code".into(),
        source_id: format!("repo:src/module_{index}.rs"),
        title: format!("src/module_{index}.rs"),
        content: content.clone(),
        uri: None,
        updated_at: Utc
            .timestamp_opt(1_700_000_000 + (index as i64) * 60, 0)
            .single()
            .expect("timestamp"),
        project: "alpha".into(),
        acl: acl_for(index),
        metadata: serde_json::json!({
            "code": {"repository_id": "repo", "revision": "abc:main:committed"}
        }),
    };
    (document, vec![(content, embedding(rng))])
}

fn measure<T>(label: &str, iterations: usize, mut work: impl FnMut(usize) -> T) {
    let mut iteration = 0;
    measure_after(
        label,
        iterations,
        || {},
        || {
            iteration += 1;
            work(iteration - 1)
        },
    );
}

/// Time `work`, running the untimed `setup` before each sample.
fn measure_after<T>(
    label: &str,
    iterations: usize,
    mut setup: impl FnMut(),
    mut work: impl FnMut() -> T,
) {
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        setup();
        let started = Instant::now();
        black_box(work());
        samples.push(started.elapsed());
    }
    samples.sort();
    let median = samples[samples.len() / 2];
    let p90 = samples[(samples.len() * 9 / 10).min(samples.len() - 1)];
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    println!(
        "BENCH {label:<40} median {:>9.3} ms   min {:>9.3} ms   p90 {:>9.3} ms   p95 {:>9.3} ms   (n={iterations})",
        millis(median),
        millis(samples[0]),
        millis(p90),
        millis(p95)
    );
}

/// This process's resident set size, where `/proc` reports it.
fn resident_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Measure the pre-chunking decision for unchanged documents. Fixture creation,
/// chunking and synthetic vectors are outside the timed loop.
#[test]
#[ignore = "benchmark; run explicitly in release mode"]
fn structured_update_check_benchmark() {
    use cortana_retrieval::chunking::chunk_document;

    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("checks.sqlite3")).expect("store");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for entities in [0, 16, 64] {
        let mut documents = Vec::new();
        for index in 0..128 {
            let (mut document, _) = prose_document(index, &mut rng);
            document.metadata["entities"] = serde_json::json!(
                (0..entities)
                    .map(|i| format!("entity-{i}"))
                    .collect::<Vec<_>>()
            );
            let chunks = chunk_document(&document)
                .into_iter()
                .map(|spec| (spec, embedding(&mut rng)))
                .collect::<Vec<_>>();
            assert!(store.upsert_structured(&document, &chunks).expect("write"));
            documents.push(document);
        }
        measure(
            &format!("128 unchanged checks ({entities} entities)"),
            101,
            |_| {
                for document in &documents {
                    assert!(!store.needs_structured_update(document).expect("check"));
                }
            },
        );
    }
}

#[test]
#[ignore = "benchmark; run explicitly in release mode"]
fn store_and_retrieval_benchmark() {
    let documents = std::env::var("CORTANA_BENCH_DOCS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(16_000);
    let code_documents = 400;
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("bench.sqlite3")).expect("open store");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);

    let started = Instant::now();
    let mut replay = Vec::new();
    for index in 0..documents {
        let (document, chunks) = prose_document(index, &mut rng);
        store.upsert(&document, &chunks).expect("upsert");
        if replay.len() < 64 && index % 4 != 1 {
            replay.push((document, chunks));
        }
    }
    for index in 0..code_documents {
        let (document, chunks) = code_document(index, &mut rng);
        store.upsert(&document, &chunks).expect("upsert code");
    }
    println!(
        "BENCH {:<40} total {:>9.1} ms   ({documents} docs x {CHUNKS_PER_DOCUMENT} chunks + {code_documents} code docs)",
        "ingest",
        millis(started.elapsed())
    );

    let memories = std::env::var("CORTANA_BENCH_MEMORIES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(2_000);
    let started = Instant::now();
    let mut last_hundred = Instant::now();
    for index in 0..memories {
        if index + 100 == memories {
            last_hundred = Instant::now();
        }
        let input = MemoryInput {
            kind: "semantic".into(),
            project: PROJECTS[index % PROJECTS.len()].into(),
            title: format!("memory {}", WORDS[index % WORDS.len()]),
            content: prose(&mut rng, 30),
            source: "bench".into(),
            source_id: String::new(),
            dedupe_key: Some(format!("memory-{index}")),
            confidence: 0.8,
            importance: 0.5,
            acl: acl_for(index),
            provenance: serde_json::json!({}),
            supersedes_id: None,
            valid_until: None,
        };
        store.remember(&input).expect("remember");
    }
    println!(
        "BENCH {:<40} total {:>9.1} ms   ({memories} memories; last 100: {:.3} ms each)",
        "remember",
        millis(started.elapsed()),
        millis(last_hundred.elapsed()) / 100.0
    );

    let queries = (0..32)
        .map(|_| (prose(&mut rng, 3), embedding(&mut rng)))
        .collect::<Vec<_>>();
    let team_a = vec!["team-a".to_string()];
    let owner = vec!["*".to_string()];

    measure("hybrid search (owner, unfiltered)", 32, |iteration| {
        let (query, vector) = &queries[iteration % queries.len()];
        retrieval::search(&store, query, vector, None, None, 10).expect("search")
    });
    measure("vector scan (owner, limit 80)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, None, None, 80, &owner)
            .expect("semantic")
    });
    measure("vector scan exact (owner, limit 80)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_exact_scoped(vector, None, None, 80, &owner)
            .expect("semantic")
    });
    // The quantized prefilter must return exactly the full scan's ranking.
    for (_, vector) in &queries {
        for (principal, project, source, limit) in [
            (&owner, None, None, 10),
            (&owner, None, None, 80),
            (&team_a, None, None, 80),
            (&team_a, Some("beta"), None, 160),
            (&team_a, Some("beta"), Some("mail"), 80),
        ] {
            assert_eq!(
                store
                    .semantic_ids_scoped(vector, project, source, limit, principal)
                    .expect("prefiltered"),
                store
                    .semantic_ids_exact_scoped(vector, project, source, limit, principal)
                    .expect("exact"),
                "prefiltered vector scan differs from the exact scan"
            );
        }
    }
    measure("vector scan (team-a, limit 80)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, None, None, 80, &team_a)
            .expect("semantic")
    });
    measure("vector scan (team-a, project+source)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, Some("beta"), Some("mail"), 80, &team_a)
            .expect("semantic")
    });
    measure(
        "vector scan exact (team-a, project+source)",
        32,
        |iteration| {
            let (_, vector) = &queries[iteration % queries.len()];
            store
                .semantic_ids_exact_scoped(vector, Some("beta"), Some("mail"), 80, &team_a)
                .expect("semantic")
        },
    );
    measure("vector scan (team-a, project filter)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, Some("beta"), None, 80, &team_a)
            .expect("semantic")
    });
    measure(
        "vector scan exact (team-a, project filter)",
        32,
        |iteration| {
            let (_, vector) = &queries[iteration % queries.len()];
            store
                .semantic_ids_exact_scoped(vector, Some("beta"), None, 80, &team_a)
                .expect("semantic")
        },
    );
    // The opt-in in-memory vector cache: load cost, resident memory, the
    // same scans, and the exact ranking.
    let resident_before = resident_kib();
    store
        .configure_vector_cache(true, Duration::from_secs(600))
        .expect("enable vector cache");
    let started = Instant::now();
    store
        .semantic_ids_scoped(&queries[0].1, None, None, 80, &owner)
        .expect("semantic");
    println!(
        "BENCH {:<40} total {:>9.1} ms   (cache {:.1} MB; process RSS {} -> {} MB)",
        "vector cache load (first search)",
        millis(started.elapsed()),
        store.vector_cache_resident_bytes() as f64 / 1e6,
        resident_before.map_or(-1, |kib| (kib / 1024) as i64),
        resident_kib().map_or(-1, |kib| (kib / 1024) as i64),
    );
    measure("vector scan cached (owner, limit 80)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, None, None, 80, &owner)
            .expect("semantic")
    });
    measure("vector scan cached (team-a, limit 80)", 32, |iteration| {
        let (_, vector) = &queries[iteration % queries.len()];
        store
            .semantic_ids_scoped(vector, None, None, 80, &team_a)
            .expect("semantic")
    });
    measure(
        "vector scan cached (team-a, project+source)",
        32,
        |iteration| {
            let (_, vector) = &queries[iteration % queries.len()];
            store
                .semantic_ids_scoped(vector, Some("beta"), Some("mail"), 80, &team_a)
                .expect("semantic")
        },
    );
    measure(
        "vector scan cached (team-a, project filter)",
        32,
        |iteration| {
            let (_, vector) = &queries[iteration % queries.len()];
            store
                .semantic_ids_scoped(vector, Some("beta"), None, 80, &team_a)
                .expect("semantic")
        },
    );
    measure(
        "hybrid search cached (owner, unfiltered)",
        32,
        |iteration| {
            let (query, vector) = &queries[iteration % queries.len()];
            retrieval::search(&store, query, vector, None, None, 10).expect("search")
        },
    );
    for (_, vector) in &queries {
        for (principal, project, source, limit) in [
            (&owner, None, None, 10),
            (&owner, None, None, 80),
            (&team_a, None, None, 80),
            (&team_a, Some("beta"), None, 160),
            (&team_a, Some("beta"), Some("mail"), 80),
        ] {
            assert_eq!(
                store
                    .semantic_ids_scoped(vector, project, source, limit, principal)
                    .expect("cached"),
                store
                    .semantic_ids_exact_scoped(vector, project, source, limit, principal)
                    .expect("exact"),
                "cached vector scan differs from the exact scan"
            );
        }
    }
    store
        .configure_vector_cache(false, Duration::from_secs(600))
        .expect("disable vector cache");
    measure("lexical (team-a, limit 80)", 32, |iteration| {
        let (query, _) = &queries[iteration % queries.len()];
        store
            .lexical_ids_scoped(query, None, None, 80, &team_a)
            .expect("lexical")
    });
    measure("lexical (team-a, project filter)", 32, |iteration| {
        let (query, _) = &queries[iteration % queries.len()];
        store
            .lexical_ids_scoped(query, Some("gamma"), None, 80, &team_a)
            .expect("lexical")
    });
    let candidate_ids = store
        .semantic_ids_scoped(&queries[0].1, None, None, 160, &owner)
        .expect("ids")
        .into_iter()
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    measure("chunks_by_ids (160 ids)", 32, |_| {
        store
            .chunks_by_ids_scoped(&candidate_ids, &team_a)
            .expect("chunks")
    });
    measure("neighboring_content (10 ids)", 32, |_| {
        store
            .neighboring_content_scoped(&candidate_ids[..10], 1, 16 * 1024, &team_a)
            .expect("neighbors")
    });

    let document_ids = store
        .list_documents_scoped(None, None, None, None, 50, &owner)
        .expect("page")
        .documents
        .into_iter()
        .map(|document| document.id)
        .collect::<Vec<_>>();
    measure("list documents (team-a, page 50)", 32, |_| {
        store
            .list_documents_scoped(Some("alpha"), None, None, None, 50, &team_a)
            .expect("list")
    });
    measure("document detail (team-a)", 64, |iteration| {
        store
            .document_scoped(
                &document_ids[iteration % document_ids.len()],
                &team_a,
                64 * 1024,
            )
            .expect("detail")
    });
    measure("graph links (50 docs)", 32, |_| {
        store
            .graph_document_links_scoped(&document_ids, &team_a, 200)
            .expect("links")
    });
    measure("graph metadata (50 docs)", 32, |_| {
        store
            .graph_document_metadata_scoped(&document_ids, &team_a)
            .expect("metadata")
    });
    measure("code symbol search", 16, |iteration| {
        store
            .search_code_symbols(
                &format!("handler_{}_3", iteration * 7 % code_documents),
                None,
                None,
                &CodeSymbolFilters::default(),
                &team_a,
                10,
            )
            .expect("symbols")
    });
    let symbol = store
        .search_code_symbols(
            "handler_5_3",
            None,
            None,
            &CodeSymbolFilters::default(),
            &owner,
            1,
        )
        .expect("symbol")
        .into_iter()
        .next()
        .expect("symbol hit")
        .symbol
        .id;
    measure("code relations (callers)", 16, |_| {
        store
            .code_relations(&symbol, None, &team_a, RelationQuery::Callers, 1, None, 20)
            .expect("relations")
    });
    measure("memory recall (team-a)", 64, |iteration| {
        let (query, _) = &queries[iteration % queries.len()];
        store
            .recall_memories(query, None, None, 10, &team_a)
            .expect("recall")
    });
    // A term in every memory's title: every memory matches.
    measure("memory recall (team-a, every memory)", 32, |_| {
        store
            .recall_memories("memory", None, None, 10, &team_a)
            .expect("recall")
    });
    // A write between calls invalidates the cached statistics; it is made
    // before each timed call so only the recomputation is measured.
    let mut tick = 0_usize;
    measure_after(
        "stats (owner, invalidated)",
        16,
        || {
            tick += 1;
            store
                .meta_set("bench.tick", &tick.to_string())
                .expect("tick");
        },
        || store.stats().expect("stats"),
    );
    measure_after(
        "stats (team-a, invalidated)",
        16,
        || {
            tick += 1;
            store
                .meta_set("bench.tick", &tick.to_string())
                .expect("tick");
        },
        || store.stats_scoped(&team_a, &HashSet::new()).expect("stats"),
    );
    measure("memory stats (team-a)", 32, |_| {
        store.memory_stats_scoped(&team_a).expect("memory stats")
    });

    let fingerprint = "bench-fingerprint";
    store.ensure_fingerprint(fingerprint).expect("fingerprint");
    for index in 0..20_000 {
        store
            .cache_embedding(fingerprint, &format!("cached {index}"), &[0.5; 8])
            .expect("cache");
    }
    measure("embedding cache: 256 lookups (hits)", 16, |iteration| {
        (0..256)
            .filter_map(|index| {
                store
                    .cached_embedding_with_dimension(
                        fingerprint,
                        &format!("cached {}", (iteration * 256 + index) % 20_000),
                        Some(8),
                    )
                    .expect("lookup")
            })
            .count()
    });
    measure("embedding cache: store batch of 64", 16, |iteration| {
        let texts = (0..64)
            .map(|index| format!("batch {iteration} {index}"))
            .collect::<Vec<_>>();
        let vector = [0.25_f32; 8];
        let batch = texts
            .iter()
            .map(|text| (text.as_str(), &vector[..]))
            .collect::<Vec<_>>();
        store
            .cache_embeddings_if_available_with_dimension(fingerprint, &batch, Some(8))
            .expect("store batch")
    });
    measure("prune embedding cache (no-op, 20k rows)", 16, |_| {
        store.prune_embedding_cache(50_000).expect("prune")
    });
    let started = Instant::now();
    let removed = store.prune_embedding_cache(10_000).expect("prune");
    println!(
        "BENCH {:<40} total {:>9.3} ms   (removed {removed})",
        "prune embedding cache (20k -> 10k)",
        millis(started.elapsed())
    );

    // Reconcile one source of one project, dropping a tenth of its documents.
    let seen = (0..documents)
        .filter(|index| {
            PROJECTS[index % PROJECTS.len()] == "beta"
                && SOURCES[(index / PROJECTS.len()) % SOURCES.len()] == "notes"
                && !(index / PROJECTS.len()).is_multiple_of(10)
        })
        .map(|index| format!("doc-{index}"))
        .collect::<Vec<_>>();
    let started = Instant::now();
    let deleted = store.reconcile("notes", "beta", &seen).expect("reconcile");
    println!(
        "BENCH {:<40} total {:>9.3} ms   (deleted {deleted}, seen {})",
        "reconcile",
        millis(started.elapsed()),
        seen.len()
    );
    measure("reconcile (no-op)", 8, |_| {
        store.reconcile("notes", "beta", &seen).expect("reconcile")
    });
    // Re-upserting an unchanged document is the common sync case.
    measure("upsert unchanged document", 64, |iteration| {
        let (document, chunks) = &replay[iteration % replay.len()];
        assert!(!store.needs_update(document).expect("needs update"));
        store.upsert(document, chunks).expect("upsert")
    });
    // A tenant data plane checks its document and storage quotas inside
    // every document write.
    store
        .meta_set("tenant.max_documents", "1000000000")
        .expect("document quota");
    store
        .meta_set("tenant.storage_quota_bytes", "1000000000000")
        .expect("storage quota");
    // Documents are built untimed; only their writes are measured.
    let mut fresh = (documents..)
        .map(|index| prose_document(index, &mut rng))
        .take(64)
        .collect::<Vec<_>>()
        .into_iter();
    measure("upsert new document (tenant quotas)", 64, |_| {
        let (document, chunks) = fresh.next().expect("prepared document");
        store.upsert(&document, &chunks).expect("upsert")
    });
}

/// Exercise the structured write and refresh paths used by CLI ingestion.
/// Run each size in a separate process so Linux VmHWM covers just one corpus.
#[test]
#[ignore = "benchmark; run explicitly in release mode"]
fn structured_document_benchmark() {
    use cortana_retrieval::chunking::chunk_document;

    let documents = std::env::var("CORTANA_BENCH_DOCS").map_or(1000, |value| {
        value.parse::<usize>().expect("document count")
    });
    assert!(documents > 0);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("structured.sqlite3")).expect("store");
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let write = |document: &Document, rng: &mut Rng| {
        assert!(store.needs_structured_update(document).expect("stale"));
        let chunks = chunk_document(document)
            .into_iter()
            .map(|spec| (spec, embedding(rng)))
            .collect::<Vec<_>>();
        assert!(store.upsert_structured(document, &chunks).expect("write"));
    };
    let mut replay = Vec::new();
    let started = Instant::now();
    for index in 0..documents {
        let (document, _) = prose_document(index, &mut rng);
        write(&document, &mut rng);
        if index < 64 {
            replay.push(document);
        }
    }
    println!(
        "BENCH {documents} structured docs {:.1} docs/s",
        documents as f64 / started.elapsed().as_secs_f64()
    );
    measure("unchanged sync", 256, |i| {
        let document = &replay[i % replay.len()];
        assert!(!store.needs_structured_update(document).expect("current"));
        store.refresh_timestamp(document).expect("refresh");
    });
    measure("changed sync", 64, |i| {
        let index = i % replay.len();
        replay[index].content.push_str(" revised");
        write(&replay[index], &mut rng);
    });
    let queries = (0..32)
        .map(|_| (prose(&mut rng, 3), embedding(&mut rng)))
        .collect::<Vec<_>>();
    measure("structured hybrid", 32, |i| {
        let (query, vector) = &queries[i];
        retrieval::search(&store, query, vector, None, None, 10).expect("search")
    });
    let owner = vec!["*".to_string()];
    let newest = store
        .list_documents_scoped(None, None, None, None, 1, &owner)
        .expect("page")
        .documents
        .remove(0);
    measure("repeat detail with neighbors", 256, |_| {
        store
            .document_scoped(&newest.id, &owner, 64 * 1024)
            .expect("detail")
            .expect("visible")
    });
    let mut document = replay.remove(0);
    document.project = "detail-bench".into();
    write(&document, &mut rng);
    let id = store
        .list_documents_scoped(Some("detail-bench"), None, None, None, 1, &owner)
        .expect("detail page")
        .documents
        .remove(0)
        .id;
    let body = document.content.clone();
    for copies in [1, 32, 128] {
        if copies > 1 {
            document.content = body.repeat(copies);
            write(&document, &mut rng);
        }
        let read = || {
            store
                .document_scoped(&id, &owner, 64 * 1024)
                .expect("detail")
                .expect("visible")
        };
        let count = read().summary.chunk_count;
        measure(&format!("repeat detail ({count} chunks)"), 256, |_| read());
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(peak) = status.lines().find(|line| line.starts_with("VmHWM:"))
    {
        println!("BENCH {peak}");
    }
}
