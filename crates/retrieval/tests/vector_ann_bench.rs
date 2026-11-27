//! Approximate vector index benchmark: recall and latency at 100k chunks.
//!
//! Ignored by default. Run with:
//! `cargo test --release -p cortana-retrieval --test vector_ann_bench -- --ignored --nocapture`
//! `CORTANA_ANN_BENCH_CHUNKS` sets the corpus size (default 100000 chunks of
//! 384 dimensions, four per document, clustered around 512 topics).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use cortana_retrieval::model::Document;
use cortana_retrieval::store::Store;

const DIMENSION: usize = 384;
const CHUNKS_PER_DOCUMENT: usize = 4;
const TOPICS: usize = 512;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f32 {
        (self.next() % 20_001) as f32 / 10_000.0 - 1.0
    }
}

fn near(rng: &mut Rng, centre: &[f32]) -> Vec<f32> {
    centre
        .iter()
        .map(|value| value + 0.7 * rng.unit())
        .collect()
}

fn p95(samples: &mut [Duration]) -> f64 {
    samples.sort();
    samples[(samples.len() * 95).div_ceil(100) - 1].as_secs_f64() * 1000.0
}

#[test]
#[ignore = "benchmark; run explicitly in release mode"]
fn approximate_index_recall_and_latency_at_100k_chunks() {
    let chunks = std::env::var("CORTANA_ANN_BENCH_CHUNKS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100_000);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("ann.sqlite3")).expect("open store");
    let mut rng = Rng(0x2545_f491_4f6c_dd1d);
    let centres = (0..TOPICS)
        .map(|_| (0..DIMENSION).map(|_| rng.unit()).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let started = Instant::now();
    for index in 0..chunks / CHUNKS_PER_DOCUMENT {
        let document = Document {
            source: "notes".into(),
            source_id: format!("doc-{index}"),
            title: format!("document {index}"),
            content: format!("document {index}"),
            uri: None,
            updated_at: Utc.timestamp_opt(1_700_000_000, 0).single().expect("time"),
            project: ["alpha", "beta"][index % 2].into(),
            acl: match index % 3 {
                0 => Vec::new(),
                1 => vec!["team-a".into()],
                _ => vec!["team-b".into()],
            },
            metadata: serde_json::json!({}),
        };
        let vectors = (0..CHUNKS_PER_DOCUMENT)
            .map(|ordinal| {
                let centre = &centres[(rng.next() % TOPICS as u64) as usize];
                (format!("chunk {index} {ordinal}"), near(&mut rng, centre))
            })
            .collect::<Vec<_>>();
        store.upsert(&document, &vectors).expect("upsert");
    }
    println!(
        "BENCH {:<40} total {:>9.1} ms   ({chunks} chunks)",
        "ingest",
        started.elapsed().as_secs_f64() * 1000.0
    );
    let queries = (0..200)
        .map(|_| {
            let centre = &centres[(rng.next() % TOPICS as u64) as usize];
            near(&mut rng, centre)
        })
        .collect::<Vec<_>>();
    let owner = vec!["*".to_string()];
    let team_a = vec!["team-a".to_string()];
    store
        .configure_vector_cache(true, Duration::from_secs(600))
        .expect("enable cache");

    let mut timings = Vec::new();
    for (label, ann) in [("cached brute force", false), ("cached approximate", true)] {
        store.configure_vector_ann_synchronous(if ann { 50_000 } else { 0 });
        let started = Instant::now();
        store
            .semantic_ids_scoped(&queries[0], None, None, 10, &owner)
            .expect("load");
        println!(
            "BENCH {:<40} total {:>9.1} ms",
            format!("{label} load"),
            started.elapsed().as_secs_f64() * 1000.0
        );
        for (principal_label, principal) in [("owner", &owner), ("team-a", &team_a)] {
            let mut samples = Vec::new();
            for query in &queries {
                let started = Instant::now();
                std::hint::black_box(
                    store
                        .semantic_ids_scoped(query, None, None, 10, principal)
                        .expect("search"),
                );
                samples.push(started.elapsed());
            }
            let p95 = p95(&mut samples);
            println!(
                "BENCH {:<40} p95 {p95:>9.3} ms   (n={})",
                format!("{label} ({principal_label}, limit 10)"),
                queries.len()
            );
            timings.push((ann, principal_label, p95));
        }
    }

    // Recall@10 of the approximate ranking against the exact scan.
    let mut found = 0_usize;
    let mut wanted = 0_usize;
    for query in queries.iter().take(100) {
        for principal in [&owner, &team_a] {
            let exact = store
                .semantic_ids_exact_scoped(query, None, None, 10, principal)
                .expect("exact");
            let approximate = store
                .semantic_ids_scoped(query, None, None, 10, principal)
                .expect("approximate")
                .into_iter()
                .map(|(id, _)| id)
                .collect::<HashSet<_>>();
            wanted += exact.len();
            found += exact
                .iter()
                .filter(|(id, _)| approximate.contains(id))
                .count();
        }
    }
    let recall = found as f64 / wanted as f64;
    println!("BENCH {:<40} {recall:.4}", "approximate recall@10");
    assert!(recall >= 0.99, "recall@10 {recall:.4} is below 0.99");
    for (ann, principal, p95) in timings {
        if ann {
            assert!(p95 < 50.0, "approximate p95 {p95:.1} ms for {principal}");
        }
    }
}
