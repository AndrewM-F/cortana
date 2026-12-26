use chrono::{Duration, Utc};
use rusqlite::functions::FunctionFlags;
use tempfile::tempdir;

use super::*;

static PREEMBEDDED_REFRESH_BUSY_CONNECTIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn mark_first_preembedded_refresh_busy(_: i32) -> bool {
    PREEMBEDDED_REFRESH_BUSY_CONNECTIONS.fetch_or(0b01, std::sync::atomic::Ordering::SeqCst);
    true
}

fn mark_second_preembedded_refresh_busy(_: i32) -> bool {
    PREEMBEDDED_REFRESH_BUSY_CONNECTIONS.fetch_or(0b10, std::sync::atomic::Ordering::SeqCst);
    true
}

fn document(source_id: &str, content: &str) -> Document {
    Document {
        source: "test".into(),
        source_id: source_id.into(),
        title: source_id.into(),
        content: content.into(),
        uri: None,
        updated_at: Utc::now(),
        project: "demo".into(),
        acl: Vec::new(),
        metadata: serde_json::json!({}),
    }
}

#[test]
fn sensitive_path_cleanup_removes_old_records_only_in_exact_source_scope() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("cortana.sqlite3")).expect("store");
    let embedding = vec![0.25_f32, -0.5];
    let mut sensitive_paths = [
        document(".ssh/config.md", "synthetic old credential fixture"),
        document(".env.local", "synthetic old credential fixture"),
    ];
    for entry in &mut sensitive_paths {
        entry.source = "work-code".into();
        entry.project = "work".into();
        store
            .upsert(
                entry,
                &[("synthetic old credential fixture".into(), embedding.clone())],
            )
            .expect("seed previously indexed secret path");
    }
    let mut code_path = document(
        "repo-123:.aws/config.ts",
        "synthetic old credential fixture",
    );
    code_path.source = "work-code".into();
    code_path.project = "work".into();
    code_path.metadata = serde_json::json!({"code": {"repository_id": "repo-123"}});
    store
        .upsert(
            &code_path,
            &[("synthetic old credential fixture".into(), embedding.clone())],
        )
        .expect("seed code path under a credential directory");
    let mut safe = document("notes.md", "ordinary safe fixture");
    safe.source = "work-code".into();
    safe.project = "work".into();
    store
        .upsert(
            &safe,
            &[("ordinary safe fixture".into(), embedding.clone())],
        )
        .expect("seed safe source document");
    let mut other_scope = document(".ssh/keep.md", "other scope fixture");
    other_scope.source = "other-source".into();
    other_scope.project = "other".into();
    store
        .upsert(&other_scope, &[("other scope fixture".into(), embedding)])
        .expect("seed matching path in a different scope");

    let removed = store
        .delete_sensitive_source_documents("work-code", "work")
        .expect("delete stale sensitive paths");

    assert_eq!(removed, 3);
    assert_eq!(
        store
            .all_chunks(Some("work"), Some("work-code"))
            .expect("remaining work evidence")
            .len(),
        1
    );
    assert_eq!(
        store
            .all_chunks(Some("other"), Some("other-source"))
            .expect("other scope evidence")
            .len(),
        1
    );
}

#[test]
fn sensitive_root_cleanup_uses_stored_provenance_and_keeps_old_safe_evidence() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("cortana.sqlite3")).expect("store");
    let mut from_sensitive_root = document("old-key.md", "synthetic root fixture");
    from_sensitive_root.source = "work-code".into();
    from_sensitive_root.project = "work".into();
    from_sensitive_root.metadata = serde_json::json!({"root": ".ssh"});
    store
        .upsert(
            &from_sensitive_root,
            &[("synthetic root fixture".into(), vec![0.25, -0.5])],
        )
        .expect("seed a record from a previously sensitive root");
    let mut from_safe_root = document("notes.md", "safe prior root fixture");
    from_safe_root.source = "work-code".into();
    from_safe_root.project = "work".into();
    from_safe_root.metadata = serde_json::json!({"root": "project"});
    store
        .upsert(
            &from_safe_root,
            &[("safe prior root fixture".into(), vec![0.25, -0.5])],
        )
        .expect("seed a record from a previously safe root");
    let mut other = document("old-key.md", "other scope fixture");
    other.source = "other-source".into();
    other.project = "work".into();
    store
        .upsert(&other, &[("other scope fixture".into(), vec![0.25, -0.5])])
        .expect("seed another source record");

    let removed = store
        .delete_sensitive_source_documents("work-code", "work")
        .expect("remove records with sensitive stored provenance while current root is safe");

    assert_eq!(removed, 1);
    assert_eq!(
        store
            .all_chunks(Some("work"), Some("work-code"))
            .expect("safe prior source evidence")
            .len(),
        1
    );
    assert_eq!(
        store
            .all_chunks(Some("work"), Some("other-source"))
            .expect("other source evidence")
            .len(),
        1
    );
}

fn create_legacy_restore_fixture(path: &Path, metadata: Option<(&str, &str)>) {
    let connection = Connection::open(path).expect("open legacy fixture");
    connection
        .execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE documents(
                   id TEXT PRIMARY KEY,source TEXT NOT NULL,source_id TEXT NOT NULL,
                   title TEXT NOT NULL,uri TEXT,content_hash TEXT NOT NULL,
                   updated_at TEXT NOT NULL,project TEXT NOT NULL,acl_json TEXT NOT NULL,
                   metadata_json TEXT NOT NULL,UNIQUE(source,source_id));
                 CREATE TABLE chunks(
                   id TEXT PRIMARY KEY,document_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
                   content TEXT NOT NULL,embedding_json TEXT NOT NULL);",
        )
        .expect("create legacy core schema");
    if let Some((key, value)) = metadata {
        connection
            .execute(
                "INSERT INTO meta(key,value) VALUES(?1,?2)",
                params![key, value],
            )
            .expect("insert legacy metadata");
    }
}

fn stats_computations(store: &Store) -> usize {
    store
        .stats_connection
        .lock()
        .expect("stats connection")
        .full_stats_computations
}

fn cached_stats_count(store: &Store) -> usize {
    store
        .stats_connection
        .lock()
        .expect("stats connection")
        .cached_stats
        .len()
}

fn track_sqlite_text_lengths(store: &Store) -> Arc<Mutex<Vec<String>>> {
    let values = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&values);
    for reader in store.readers.hold_all() {
        let observed = Arc::clone(&observed);
        reader
            .create_scalar_function(
                "length",
                1,
                FunctionFlags::SQLITE_DETERMINISTIC,
                move |context| {
                    let value = context.get::<String>(0)?;
                    observed
                        .lock()
                        .expect("length observations")
                        .push(value.clone());
                    let text = value.split('\0').next().unwrap_or_default();
                    Ok(i64::try_from(text.chars().count()).unwrap_or(i64::MAX))
                },
            )
            .expect("instrument SQLite length");
    }
    values
}

#[test]
fn structured_chunks_persist_lineage_and_are_idempotent() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut value = document("structured", "# One\nalpha\n\n# Two\nbeta");
    value.metadata = serde_json::json!({"mime_type": "text/markdown"});
    let specs = crate::chunking::chunk_document(&value);
    let embedded = specs
        .iter()
        .map(|spec| (spec.clone(), vec![1.0_f32, 0.0]))
        .collect::<Vec<_>>();
    assert!(
        store
            .upsert_structured(&value, &embedded)
            .expect("structured insert")
    );
    assert!(!store.needs_structured_update(&value).expect("policy check"));
    let rows = store.all_chunks(None, None).expect("stored chunks");
    assert_eq!(rows.len(), specs.len());
    assert_eq!(rows[0].strategy.as_deref(), Some("markdown_section"));
    assert!(rows[0].parent_key.is_some());
    assert_eq!(rows[1].previous_key.as_deref(), Some(specs[0].key.as_str()));
    assert!(
        !store
            .upsert_structured(&value, &embedded)
            .expect("idempotent insert")
    );
}

#[test]
fn preembedded_refresh_preserves_matching_structured_chunk_identity() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut value = document("structured-import", "# One\nalpha\n\n# Two\nbeta");
    value.metadata = serde_json::json!({"mime_type": "text/markdown"});
    let specs = crate::chunking::chunk_document(&value);
    let original_embedding = vec![1.0_f32, 0.0];
    let structured = specs
        .iter()
        .map(|spec| (spec.clone(), original_embedding.clone()))
        .collect::<Vec<_>>();
    let imported = specs
        .iter()
        .map(|spec| (spec.content.clone(), original_embedding.clone()))
        .collect::<Vec<_>>();
    let document_id = stable_id(&value.source, &value.source_id);
    store
        .ensure_fingerprint("test-model:2")
        .expect("configure embedding generation");
    assert!(
        store
            .upsert_structured(&value, &structured)
            .expect("insert structured")
    );

    let lineage = || {
        let connection = store.connection.lock().expect("store connection");
        let mut statement = connection
            .prepare(
                "SELECT id,ordinal,chunk_key,strategy,parent_key,previous_key,next_key,
                            start_byte,end_byte,policy_version
                     FROM chunks WHERE document_id=?1 ORDER BY ordinal",
            )
            .expect("prepare chunk lineage");
        statement
            .query_map([&document_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                    row.get::<_, Option<i64>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            })
            .expect("query chunk lineage")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect chunk lineage")
    };
    let original_lineage = lineage();
    assert!(original_lineage.iter().any(|row| row.2.is_some()));

    assert!(
        !store
            .upsert_preserving_project_with_fingerprint(&value, &imported, "test-model:2")
            .expect("matching pre-embedded import"),
        "text, order, vector, and model equality must no-op without dropping lineage"
    );
    assert_eq!(lineage(), original_lineage);

    let refreshed = specs
        .iter()
        .map(|spec| (spec.content.clone(), vec![0.0_f32, 1.0]))
        .collect::<Vec<_>>();
    assert!(
        store
            .upsert_preserving_project_with_fingerprint(&value, &refreshed, "test-model:2")
            .expect("vector-only refresh")
    );
    assert_eq!(lineage(), original_lineage);

    let previous_title = value.title.clone();
    value.title = "structured-import revised".into();
    value.metadata["import_revision"] = serde_json::json!(2);
    assert!(
        store
            .upsert_preserving_project_with_fingerprint(&value, &refreshed, "test-model:2")
            .expect("metadata refresh")
    );
    assert_eq!(lineage(), original_lineage);
    let connection = store.connection.lock().expect("store connection");
    let current_fts_title_rows: i64 = connection
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE title=?1",
            [&value.title],
            |row| row.get(0),
        )
        .expect("count updated FTS title");
    let stale_fts_title_rows: i64 = connection
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE title=?1",
            [&previous_title],
            |row| row.get(0),
        )
        .expect("count previous FTS title");
    drop(connection);
    assert_eq!(current_fts_title_rows, specs.len() as i64);
    assert_eq!(stale_fts_title_rows, 0);

    let changed_content = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            (
                if index == 0 {
                    "replacement content".to_string()
                } else {
                    spec.content.clone()
                },
                vec![0.5_f32, 0.5],
            )
        })
        .collect::<Vec<_>>();
    assert!(
        store
            .upsert_preserving_project_with_fingerprint(&value, &changed_content, "test-model:2")
            .expect("content mismatch replacement")
    );
    let replaced_lineage = lineage();
    assert_eq!(replaced_lineage.len(), specs.len());
    assert_eq!(replaced_lineage[0].0, format!("{document_id}:0"));
    assert!(replaced_lineage.iter().all(|row| row.2.is_none()));
}

#[test]
fn project_preserving_upsert_rebuilds_exact_chunks_without_fingerprint() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let value = document("project-preserving-import", "canonical body");
    assert!(
        store
            .upsert_preserving_project(&value, &[("first chunk".into(), vec![1.0, 0.0])])
            .expect("initial import")
    );
    assert!(
        store
            .upsert_preserving_project(
                &value,
                &[
                    ("first chunk".into(), vec![1.0, 0.0]),
                    ("second chunk".into(), vec![0.0, 1.0]),
                ],
            )
            .expect("add missing chunk")
    );
    let chunks = store.all_chunks(None, None).expect("stored chunks");
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].content, "first chunk");
    assert_eq!(chunks[1].content, "second chunk");

    assert!(
        store
            .upsert_preserving_project(
                &value,
                &[
                    ("first chunk".into(), vec![0.5, 0.5]),
                    ("second chunk".into(), vec![0.0, 1.0]),
                ],
            )
            .expect("replace same-count vector")
    );
    let refreshed = store.all_chunks(None, None).expect("refreshed chunks");
    assert_eq!(refreshed.len(), 2);
    assert_eq!(refreshed[0].embedding, vec![0.5, 0.5]);
    assert_eq!(refreshed[1].embedding, vec![0.0, 1.0]);

    let mut other_project = value.clone();
    other_project.project = "other".into();
    let error = store
        .upsert_preserving_project(&other_project, &[("replacement".into(), vec![1.0, 0.0])])
        .expect_err("cross-project overwrite");
    assert!(error.to_string().contains("different project"));
    assert_eq!(
        store
            .all_chunks(None, None)
            .expect("preserved chunks")
            .len(),
        2
    );
}

#[test]
fn concurrent_preembedded_vector_refreshes_remain_serialized() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let value = document("concurrent-preembedded-refresh", "canonical content");
    let texts = [
        "serialized import chunk alpha",
        "serialized import chunk beta",
        "serialized import chunk gamma",
        "serialized import chunk delta",
    ];
    let original = texts
        .iter()
        .map(|text| ((*text).to_string(), vec![1.0_f32, 0.0]))
        .collect::<Vec<_>>();
    let first_refresh = texts
        .iter()
        .map(|text| ((*text).to_string(), vec![0.0_f32, 1.0]))
        .collect::<Vec<_>>();
    let second_refresh = texts
        .iter()
        .map(|text| ((*text).to_string(), vec![-1.0_f32, 0.0]))
        .collect::<Vec<_>>();
    let seed = Store::open(&path).expect("open seed store");
    seed.ensure_fingerprint("test-model:2")
        .expect("configure fingerprint");
    assert!(
        seed.upsert_preserving_project_with_fingerprint(&value, &original, "test-model:2")
            .expect("insert initial chunks")
    );
    let original_revision = seed.corpus_revision().expect("initial revision");
    drop(seed);

    let first_store = Store::open(&path).expect("open first writer");
    first_store
        .connection
        .lock()
        .expect("first writer connection")
        .busy_handler(Some(mark_first_preembedded_refresh_busy))
        .expect("install first writer busy handler");
    let second_store = Store::open(&path).expect("open second writer");
    second_store
        .connection
        .lock()
        .expect("second writer connection")
        .busy_handler(Some(mark_second_preembedded_refresh_busy))
        .expect("install second writer busy handler");

    PREEMBEDDED_REFRESH_BUSY_CONNECTIONS.store(0, std::sync::atomic::Ordering::SeqCst);
    let blocker = Connection::open(&path).expect("open transaction blocker");
    blocker
        .execute_batch("BEGIN IMMEDIATE")
        .expect("hold writer lock while both imports start");

    let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
    let first_sender = ready_sender.clone();
    let first_document = value.clone();
    let first = std::thread::spawn(move || {
        first_sender.send(()).expect("signal first writer start");
        first_store.upsert_preserving_project_with_fingerprint(
            &first_document,
            &first_refresh,
            "test-model:2",
        )
    });
    let second = std::thread::spawn(move || {
        ready_sender.send(()).expect("signal second writer start");
        second_store.upsert_preserving_project_with_fingerprint(
            &value,
            &second_refresh,
            "test-model:2",
        )
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut started_writers = 0;
    while started_writers < 2 {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match ready_receiver.recv_timeout(remaining) {
            Ok(()) => started_writers += 1,
            Err(_) => break,
        }
    }
    let both_started = started_writers == 2;
    while both_started
        && PREEMBEDDED_REFRESH_BUSY_CONNECTIONS.load(std::sync::atomic::Ordering::SeqCst) != 0b11
        && std::time::Instant::now() < deadline
    {
        std::thread::yield_now();
    }
    let both_blocked =
        PREEMBEDDED_REFRESH_BUSY_CONNECTIONS.load(std::sync::atomic::Ordering::SeqCst) == 0b11;
    let release_result = blocker.execute_batch("COMMIT");
    drop(blocker);

    // Release the blocker before joining, and join both workers before any gate assertion.
    // Thus a failed contention gate cannot leave detached writers behind.
    let first_result = first.join();
    let second_result = second.join();
    assert!(
        release_result.is_ok(),
        "release writer lock: {release_result:?}"
    );
    assert!(
        both_started && both_blocked,
        "both connections must contend for the writer lock within two seconds"
    );
    assert!(
        first_result
            .expect("join first writer")
            .expect("first refresh")
    );
    assert!(
        second_result
            .expect("join second writer")
            .expect("second refresh")
    );

    let verified = Store::open(&path).expect("open verified store");
    let chunks = verified.all_chunks(None, None).expect("final chunks");
    assert_eq!(chunks.len(), texts.len());
    let final_embedding = &chunks[0].embedding;
    assert!(final_embedding == &[0.0, 1.0] || final_embedding == &[-1.0, 0.0]);
    assert!(
        chunks
            .iter()
            .all(|chunk| &chunk.embedding == final_embedding),
        "all rows must come from one serialized refresh"
    );
    let connection = verified.connection.lock().expect("verified connection");
    let fts_rows: i64 = connection
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE content MATCH 'serialized'",
            [],
            |row| row.get(0),
        )
        .expect("count final FTS rows");
    let cache_entries: i64 = connection
        .query_row(
            "SELECT count(*) FROM embedding_cache WHERE fingerprint='test-model:2'",
            [],
            |row| row.get(0),
        )
        .expect("count fingerprint cache entries");
    let cached_embeddings = texts
        .iter()
        .map(|text| {
            connection.query_row(
                "SELECT embedding_blob FROM embedding_cache
                     WHERE fingerprint='test-model:2' AND content_hash=?1",
                [hex_digest(text.as_bytes())],
                |row| row.get::<_, Vec<u8>>(0),
            )
        })
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read every final cached embedding");
    drop(connection);
    assert_eq!(fts_rows, texts.len() as i64);
    assert_eq!(cache_entries, texts.len() as i64);
    for cached_embedding in cached_embeddings {
        assert_eq!(
            decode_embedding(&cached_embedding).expect("decode cached embedding"),
            *final_embedding
        );
    }
    assert_eq!(
        verified.corpus_revision().expect("final revision"),
        original_revision + 2
    );
}

#[test]
fn code_symbol_projection_is_revision_aware_ambiguous_and_acl_scoped() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut work = document("repo:src/work.rs", "pub fn shared_symbol() {}");
    work.source = "code".into();
    work.acl = vec!["work".into()];
    work.metadata =
        serde_json::json!({"code": {"repository_id": "repo", "revision": "aaa:main:committed"}});
    let mut private = document("repo:src/private.rs", "pub fn shared_symbol() {}");
    private.source = "code".into();
    private.acl = vec!["personal".into()];
    private.metadata = serde_json::json!({"code": {"repository_id": "repo-private", "revision": "aaa:main:committed"}});
    store
        .upsert(&work, &[(work.content.clone(), vec![1.0])])
        .expect("work index");
    store
        .upsert(&private, &[(private.content.clone(), vec![1.0])])
        .expect("private index");

    let work_results = store
        .search_code_symbols(
            "shared_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters::default(),
            &["work".into()],
            10,
        )
        .expect("work lookup");
    assert_eq!(work_results.len(), 1);
    assert!(
        !work_results[0].ambiguous,
        "hidden definitions cannot create ambiguity"
    );
    let old_id = work_results[0].symbol.id.clone();

    work.metadata["code"]["revision"] = serde_json::json!("bbb:feature:dirty");
    store
        .upsert(&work, &[(work.content.clone(), vec![1.0])])
        .expect("revision update");
    let updated = store
        .search_code_symbols(
            "shared_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters::default(),
            &["work".into()],
            10,
        )
        .expect("updated lookup");
    assert_ne!(old_id, updated[0].symbol.id);
    assert_eq!(
        updated[0].symbol.revision.as_deref(),
        Some("bbb:feature:dirty")
    );

    let owner = store
        .search_code_symbols(
            "shared_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters::default(),
            &["*".into()],
            10,
        )
        .expect("owner lookup");
    assert_eq!(owner.len(), 2);
    assert!(owner.iter().all(|result| result.ambiguous));

    let filtered = store
        .search_code_symbols(
            "shared_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters {
                repository_id: Some("repo-private".into()),
                revision: Some("aaa:main:committed".into()),
                language: Some(crate::code_intelligence::Language::Rust),
                file: Some("repo:src/private.rs".into()),
                qualified_name: Some("shared_symbol".into()),
            },
            &["*".into()],
            10,
        )
        .expect("disambiguated lookup");
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        filtered[0].symbol.repository_id.as_deref(),
        Some("repo-private")
    );

    private.metadata["code"]["branch"] = serde_json::json!("feature/a");
    private.metadata["code"]["default_branch"] = serde_json::json!("main");
    store
        .upsert(&private, &[(private.content.clone(), vec![1.0])])
        .expect("feature index");
    let projection = |store: &Store| {
        store
            .search_code_symbols(
                "shared_symbol",
                Some("demo"),
                Some("code"),
                &CodeSymbolFilters::default(),
                &["*".into()],
                10,
            )
            .expect("branch lookup")
    };
    assert_eq!(
        projection(&store.for_code_branch(None))[0].symbol.id,
        updated[0].symbol.id
    );
    assert!(!projection(&store.for_code_branch(None))[0].ambiguous);
    assert_eq!(
        projection(&store.for_code_branch(Some("feature/a"))).len(),
        1
    );
    assert!(projection(&store.for_code_branch(Some("feature"))).is_empty());

    let old_source_id = work.source_id.clone();
    work.source_id = "repo:src/renamed.rs".into();
    store
        .upsert(&work, &[(work.content.clone(), vec![1.0])])
        .expect("renamed document");
    assert_eq!(
        store
            .reconcile(
                "code",
                "demo",
                &[work.source_id.clone(), private.source_id.clone()],
            )
            .expect("rename reconciliation"),
        1
    );
    let deleted = store
        .search_code_symbols(
            "shared_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters {
                file: Some(old_source_id),
                ..CodeSymbolFilters::default()
            },
            &["*".into()],
            10,
        )
        .expect("deleted projection lookup");
    assert!(deleted.is_empty());
}

#[test]
fn document_hash_matches_the_stored_json_contract() {
    let mut item = document("hash", "é\n🙂\0\\\"");
    for metadata in [
        serde_json::Value::Null,
        serde_json::json!({"entities": ["a", "b"], "weight": 0.5, "observed_at": "keep"}),
        serde_json::json!({"code": "unstructured"}),
        serde_json::json!({"code": {"revision": "v1", "observed_at": null, "path": "src"}}),
        serde_json::json!({"code": {"observed_at": "omit", "nested": {"observed_at": "keep"}}}),
    ] {
        item.metadata = metadata.clone();
        let mut canonical = metadata.clone();
        if let Some(code) = canonical.get_mut("code").and_then(Value::as_object_mut) {
            code.remove("observed_at");
        }
        for uri in [None, Some("https://example.invalid/é".into())] {
            item.uri = uri;
            item.acl = vec!["team-b".into(), "team-a".into()];
            // Reproduce the representation used by existing databases.
            let stored = serde_json::json!({
                "title": item.title,
                "content": item.content,
                "uri": item.uri,
                "project": item.project,
                "acl": item.acl,
                "metadata": canonical,
            });
            assert_eq!(
                document_hash(&item).expect("hash"),
                hex_digest(&serde_json::to_vec(&stored).expect("stored representation"))
            );
            assert_eq!(item.metadata, metadata);
        }
    }
}

#[test]
fn code_observation_time_does_not_reindex_unchanged_searchable_payload() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut code = document("repo:src/lib.rs", "pub fn stable_symbol() {}");
    code.source = "code".into();
    code.metadata = serde_json::json!({"code": {
        "repository_id": "repo",
        "revision": "aaa:main:committed",
        "observed_at": "2026-01-01T00:00:00Z"
    }});
    assert!(
        store
            .upsert(&code, &[(code.content.clone(), vec![1.0])])
            .expect("initial index")
    );
    code.metadata["code"]["observed_at"] = serde_json::json!("2026-01-02T00:00:00Z");
    assert!(
        !store
            .upsert(&code, &[(code.content.clone(), vec![2.0])])
            .expect("unchanged index")
    );
}

#[test]
fn corrupt_code_index_rows_are_skipped_and_rebuilt() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let code_document = |path: &str, content: &str| {
        let mut document = document(path, content);
        document.source = "code".into();
        document.acl = vec!["work".into()];
        document.metadata = serde_json::json!({
            "code": {"repository_id": "repo", "revision": "aaa:main:committed"}
        });
        document
    };
    let first = code_document("repo:src/first.rs", "pub fn first_symbol() {}");
    let second = code_document("repo:src/second.rs", "pub fn second_symbol() {}");
    for document in [&first, &second] {
        store
            .upsert(document, &[(document.content.clone(), vec![1.0])])
            .expect("index code");
    }
    let find = |query: &str| {
        store
            .search_code_symbols(
                query,
                None,
                None,
                &CodeSymbolFilters::default(),
                &["work".into()],
                10,
            )
            .expect("symbol search must not fail on one damaged row")
            .len()
    };
    let second_id = find_symbol_id(&store, "second_symbol");
    let relations = |store: &Store| {
        store
            .code_relations(
                &second_id,
                None,
                &["work".into()],
                RelationQuery::Neighborhood,
                1,
                None,
                10,
            )
            .expect("relation query must not fail on one damaged row")
    };

    // A damaged projection is skipped, and the document reads as stale.
    store
        .writer()
        .execute(
            "UPDATE code_indexes SET output_json='{\"symbols\":[' WHERE document_id=?1",
            [stable_id(&first.source, &first.source_id)],
        )
        .expect("corrupt projection");
    assert_eq!(find("first_symbol"), 0);
    assert_eq!(find("second_symbol"), 1);
    relations(&store);
    assert!(store.needs_update(&first).expect("first needs update"));
    assert!(!store.needs_update(&second).expect("second is current"));
    assert!(
        store
            .upsert(&first, &[(first.content.clone(), vec![1.0])])
            .expect("rebuild first")
    );
    assert_eq!(find("first_symbol"), 1);
    assert!(!store.needs_update(&first).expect("first rebuilt"));

    // A damaged document ACL hides that document's symbols instead of
    // failing the query, and the next upsert rewrites the row.
    store
        .writer()
        .execute(
            "UPDATE documents SET acl_json='[\"work\"' WHERE id=?1",
            [stable_id(&second.source, &second.source_id)],
        )
        .expect("corrupt acl");
    assert_eq!(find("second_symbol"), 0);
    assert_eq!(find("first_symbol"), 1);
    relations(&store);
    assert!(store.needs_update(&second).expect("second needs update"));
    assert!(
        store
            .upsert(&second, &[(second.content.clone(), vec![1.0])])
            .expect("rebuild second")
    );
    assert_eq!(find("second_symbol"), 1);
}

fn find_symbol_id(store: &Store, query: &str) -> String {
    store
        .search_code_symbols(
            query,
            None,
            None,
            &CodeSymbolFilters::default(),
            &["*".into()],
            1,
        )
        .expect("symbol search")
        .into_iter()
        .next()
        .expect("symbol hit")
        .symbol
        .id
}

#[test]
fn stale_parser_projection_forces_derived_rebuild_without_content_change() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut code = document("repo:src/lib.rs", "pub fn stable_symbol() {}");
    code.source = "code".into();
    code.metadata = serde_json::json!({"code": {
        "repository_id": "repo",
        "revision": "aaa:main:committed"
    }});
    assert!(
        store
            .upsert(&code, &[(code.content.clone(), vec![1.0])])
            .expect("initial index")
    );
    {
        let connection = store.connection.lock().expect("store lock");
        let output_json: String = connection
            .query_row("SELECT output_json FROM code_indexes", [], |row| row.get(0))
            .expect("projection");
        let mut output: ParseOutput = serde_json::from_str(&output_json).expect("parse output");
        output.parser_version = "stale-parser".into();
        connection
            .execute(
                "UPDATE code_indexes SET parser_version='stale-parser',output_json=?1",
                [serde_json::to_string(&output).expect("output JSON")],
            )
            .expect("stale projection");
    }
    assert!(store.needs_update(&code).expect("stale check"));
    assert!(
        store
            .upsert(&code, &[(code.content.clone(), vec![1.0])])
            .expect("rebuild")
    );
}

#[test]
fn code_graph_resolves_cross_file_calls_and_bounds_impact_cycles() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut target = document(
        "repo:src/target.rs",
        "pub fn target_symbol() { caller_symbol(); }",
    );
    let mut caller = document(
        "repo:src/caller.rs",
        "pub fn caller_symbol() { target_symbol(); }",
    );
    for value in [&mut target, &mut caller] {
        value.source = "code".into();
        value.acl = vec!["work".into()];
        value.metadata = serde_json::json!({"code": {
            "repository_id": "repo",
            "revision": "abc:main:committed"
        }});
        store
            .upsert(value, &[(value.content.clone(), vec![1.0])])
            .expect("code index");
    }
    let mut foreign = document("other:src/target.rs", "pub fn target_symbol() {}");
    foreign.source = "code".into();
    foreign.acl = vec!["work".into()];
    foreign.metadata = serde_json::json!({"code": {
        "repository_id": "other",
        "revision": "abc:main:committed"
    }});
    store
        .upsert(&foreign, &[(foreign.content.clone(), vec![1.0])])
        .expect("duplicate-repository index");
    let target_id = store
        .search_code_symbols(
            "target_symbol",
            Some("demo"),
            Some("code"),
            &CodeSymbolFilters::default(),
            &["work".into()],
            10,
        )
        .expect("target lookup")
        .into_iter()
        .find(|hit| hit.symbol.repository_id.as_deref() == Some("repo"))
        .expect("repository target")
        .symbol
        .id
        .clone();
    let callers = store
        .code_relations(
            &target_id,
            Some("demo"),
            &["work".into()],
            RelationQuery::Callers,
            1,
            None,
            10,
        )
        .expect("callers");
    assert_eq!(callers.relations.len(), 1);
    assert!(callers.relations[0].resolved);
    assert_eq!(callers.relations[0].origin, RelationOrigin::Resolved);
    let impact = store
        .code_relations(
            &target_id,
            Some("demo"),
            &["work".into()],
            RelationQuery::Impact,
            99,
            None,
            50,
        )
        .expect("impact graph");
    assert_eq!(
        impact.relations.len(),
        2,
        "cycle must not expand repeatedly"
    );
}

#[test]
fn document_browser_is_acl_scoped_paginated_and_bounded() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut personal = document("personal", "personal exact content");
    personal.acl = vec!["personal".into()];
    personal.updated_at = "2026-01-03T00:00:00Z".parse().expect("timestamp");
    let mut work = document("work", "work exact content");
    work.acl = vec!["work".into()];
    work.updated_at = "2026-01-02T00:00:00Z".parse().expect("timestamp");
    let mut public = document("public", "public exact content");
    public.updated_at = "2026-01-01T00:00:00Z".parse().expect("timestamp");
    public.metadata = serde_json::json!({
        "references": ["work"],
        "access_token": "do-not-index-as-a-link"
    });
    for item in [&personal, &work, &public] {
        store
            .upsert(item, &[(item.content.clone(), vec![1.0])])
            .expect("insert document");
    }
    let secret_link_count: i64 = store
        .connection
        .lock()
        .expect("store lock")
        .query_row(
            "SELECT COUNT(*) FROM document_links WHERE target='do-not-index-as-a-link'",
            [],
            |row| row.get(0),
        )
        .expect("secret link count");
    assert_eq!(secret_link_count, 0);

    let first = store
        .list_documents_scoped(None, None, None, None, 1, &["work".into()])
        .expect("first page");
    assert_eq!(first.documents[0].title, "work");
    assert!(first.has_more);
    let cursor = DocumentCursor {
        updated_at: first.documents[0].updated_at.clone(),
        id: first.documents[0].id.clone(),
    };
    let second = store
        .list_documents_scoped(None, None, None, Some(&cursor), 1, &["work".into()])
        .expect("second page");
    assert_eq!(second.documents[0].title, "public");
    assert!(!second.has_more);

    assert!(
        store
            .document_scoped(&stable_id("test", "personal"), &["work".into()], 1024)
            .expect("denied detail")
            .is_none()
    );
    let detail = store
        .document_scoped(&stable_id("test", "work"), &["work".into()], 8)
        .expect("detail")
        .expect("visible detail");
    assert_eq!(detail.content, "work exa");
    assert!(detail.truncated);
    assert_eq!(detail.summary.source_id, "work");
    assert_eq!(detail.acl, ["work"]);
    assert_eq!(detail.backlinks[0].source_id, "public");
    assert_eq!(detail.surrounding[0].source_id, "public");
    assert_eq!(detail.summary.content_chars, work.content.chars().count());

    let filtered = store
        .list_documents_scoped(None, None, Some("WORK"), None, 10, &["work".into()])
        .expect("filtered page");
    assert_eq!(filtered.documents.len(), 1);
    assert_eq!(filtered.documents[0].source_id, "work");
}

#[test]
fn repeated_document_reads_rebind_identity_limit_and_visibility() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut private = document("private", "private body");
    private.acl = vec!["team".into()];
    store.upsert(&private, &[]).expect("private document");
    store
        .upsert(&document("public", "public body"), &[])
        .expect("public document");

    // Exercise every pooled connection with each set of bindings.
    for (key, principal, limit, expected) in [
        ("private", "team", 7, Some("private")),
        ("public", "guest", 32, Some("public body")),
        ("private", "guest", 32, None),
        ("missing", "team", 32, None),
        ("private", "team", 2, Some("pr")),
    ] {
        for _ in 0..store.readers.len() {
            let detail = store
                .document_scoped(&stable_id("test", key), &[principal.into()], limit)
                .expect("read");
            assert_eq!(detail.as_ref().map(|row| row.content.as_str()), expected);
        }
    }
}

#[test]
fn document_browser_continues_past_hidden_candidate_pages() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..70 {
        let mut item = document(&format!("hidden-{index}"), "private content");
        item.acl = vec!["personal".into()];
        item.updated_at = "2026-01-02T00:00:00Z".parse().expect("timestamp");
        store
            .upsert(&item, &[(item.content.clone(), vec![1.0])])
            .expect("insert hidden");
    }
    let mut visible = document("visible-after-hidden", "public content");
    visible.updated_at = "2026-01-01T00:00:00Z".parse().expect("timestamp");
    store
        .upsert(&visible, &[(visible.content.clone(), vec![1.0])])
        .expect("insert visible");
    let page = store
        .list_documents_scoped(None, None, None, None, 1, &["work".into()])
        .expect("page");
    assert_eq!(page.documents.len(), 1);
    assert_eq!(page.documents[0].source_id, "visible-after-hidden");
    assert!(!page.has_more);
}

#[test]
fn document_browser_summarizes_only_visible_page_rows() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..130 {
        let mut item = document(
            &format!("hidden-{index:03}"),
            &format!("hidden-body-{index:03}-{}", "x".repeat(128)),
        );
        item.acl = vec!["personal".into()];
        item.updated_at = "2026-01-04T00:00:00Z".parse().expect("timestamp");
        store
            .upsert(&item, &[(item.content.clone(), vec![1.0])])
            .expect("insert hidden document");
    }

    let mut direct = document("visible-direct", "Å🙂\0after");
    direct.updated_at = "2026-01-03T00:00:00Z".parse().expect("timestamp");
    store
        .upsert(&direct, &[(direct.content.clone(), vec![1.0])])
        .expect("insert direct document");

    let mut fallback = document("visible-chunks", "");
    fallback.updated_at = "2026-01-02T00:00:00Z".parse().expect("timestamp");
    store
        .upsert(
            &fallback,
            &[("naïve\0tail".into(), vec![1.0]), ("🌟β".into(), vec![1.0])],
        )
        .expect("insert chunk-fallback document");

    let mut lookahead = document("visible-lookahead", "lookahead-body");
    lookahead.updated_at = "2026-01-01T00:00:00Z".parse().expect("timestamp");
    store
        .upsert(&lookahead, &[(lookahead.content.clone(), vec![1.0])])
        .expect("insert lookahead document");

    let observed = track_sqlite_text_lengths(&store);
    let first = store
        .list_documents_scoped(None, None, None, None, 2, &["work".into()])
        .expect("first page");
    assert_eq!(
        first
            .documents
            .iter()
            .map(|summary| summary.source_id.as_str())
            .collect::<Vec<_>>(),
        ["visible-direct", "visible-chunks"]
    );
    assert!(first.has_more);
    assert_eq!(first.documents[0].chunk_count, 1);
    assert_eq!(first.documents[0].content_chars, 2);
    assert_eq!(first.documents[1].chunk_count, 2);
    assert_eq!(first.documents[1].content_chars, 7);
    {
        let values = observed.lock().expect("length observations");
        assert!(
            values
                .iter()
                .all(|value| !value.starts_with("hidden-body-"))
        );
        assert!(!values.iter().any(|value| value == "lookahead-body"));
        assert_eq!(
            values
                .iter()
                .filter(|value| *value == &direct.content)
                .count(),
            1
        );
        assert!(values.iter().any(|value| value == "naïve\0tail"));
        assert!(values.iter().any(|value| value == "🌟β"));
    }

    for expected in &first.documents {
        observed.lock().expect("length observations").clear();
        let summary = store
            .document_summary_scoped(&expected.id, &["work".into()])
            .expect("read indexed summary")
            .expect("visible summary");
        assert_eq!(summary.content_chars, expected.content_chars);
        assert_eq!(summary.chunk_count, expected.chunk_count);
        let values = observed.lock().expect("length observations");
        if expected.source_id == direct.source_id {
            assert_eq!(values.as_slice(), std::slice::from_ref(&direct.content));
        } else {
            assert_eq!(values.len(), 3);
        }
    }

    observed.lock().expect("length observations").clear();
    let cursor = DocumentCursor {
        updated_at: first.documents[1].updated_at.clone(),
        id: first.documents[1].id.clone(),
    };
    let second = store
        .list_documents_scoped(None, None, None, Some(&cursor), 2, &["work".into()])
        .expect("second page");
    assert_eq!(second.documents.len(), 1);
    assert_eq!(second.documents[0].source_id, "visible-lookahead");
    assert_eq!(
        second.documents[0].content_chars,
        lookahead.content.chars().count()
    );
    assert!(!second.has_more);
    let second_observations = observed.lock().expect("length observations");
    assert!(!second_observations.is_empty());
    assert!(
        second_observations
            .iter()
            .all(|value| value == &lookahead.content)
    );
}

#[test]
fn document_browser_rejects_malformed_acl_in_candidate_batch() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut visible = document("visible-before-malformed", "visible content");
    visible.updated_at = "2026-01-02T00:00:00Z".parse().expect("timestamp");
    store
        .upsert(&visible, &[(visible.content.clone(), vec![1.0])])
        .expect("insert visible document");
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "INSERT INTO documents(
                   id,source,source_id,title,uri,content_hash,updated_at,project,
                   acl_json,metadata_json,content
                 ) VALUES(?1,'test','malformed-acl','malformed-acl',NULL,'hash',
                          '2026-01-01T00:00:00Z','demo','not-json','{}','hidden')",
            [stable_id("test", "malformed-acl")],
        )
        .expect("insert malformed ACL fixture");

    assert!(
        store
            .list_documents_scoped(None, None, None, None, 1, &["work".into()])
            .is_err(),
        "candidate ACLs are validated for the entire bounded scan before summaries"
    );
}

#[test]
fn document_browser_reads_while_writer_connection_is_busy() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let item = document("browse-during-write", "visible content");
    store
        .upsert(&item, &[(item.content.clone(), vec![1.0])])
        .expect("insert");
    let writer = store.connection.lock().expect("writer connection");
    let reader = store.clone();
    let (send, receive) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        send.send(reader.list_documents_scoped(None, None, None, None, 1, &[]))
            .expect("send page");
    });
    let result = receive.recv_timeout(std::time::Duration::from_secs(2));
    drop(writer);
    task.join().expect("reader thread");
    let page = result
        .expect("browsing must not wait for the writer connection")
        .expect("page");
    assert_eq!(page.documents[0].source_id, "browse-during-write");
    assert_eq!(page.documents[0].chunk_count, 1);
    assert_eq!(
        page.documents[0].content_chars,
        item.content.chars().count()
    );
}

#[test]
fn document_detail_counts_the_full_body_across_chunk_replacements() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut item = document("multibyte", "é🙂日");
    let id = stable_id(&item.source, &item.source_id);
    let read = || {
        store
            .document_scoped(&id, &["*".into()], 4)
            .expect("detail")
            .expect("document")
    };
    store
        .upsert(
            &item,
            &[("é🙂".into(), vec![1.0]), ("🙂日".into(), vec![1.0])],
        )
        .expect("overlapping chunks");
    let detail = read();
    assert_eq!(detail.summary.chunk_count, 2);
    assert_eq!(detail.summary.content_chars, 3);
    assert_eq!(detail.content, "é");
    assert!(detail.truncated);

    item.content = "🙂".into();
    store.upsert(&item, &[]).expect("replace without chunks");
    let detail = read();
    assert_eq!(detail.summary.chunk_count, 0);
    assert_eq!(detail.summary.content_chars, 1);
    assert_eq!(detail.content, "🙂");
    assert!(!detail.truncated);
}

#[test]
fn legacy_document_browser_reconstructs_overlapping_chunks() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let item = document("legacy-browser", "alpha beta gamma");
    store
        .upsert(
            &item,
            &[
                ("alpha beta".into(), vec![1.0]),
                ("beta gamma".into(), vec![1.0]),
            ],
        )
        .expect("insert document");
    let connection = Connection::open(&path).expect("raw connection");
    connection
        .execute(
            "UPDATE documents SET content='' WHERE id=?1",
            [stable_id("test", "legacy-browser")],
        )
        .expect("simulate legacy row");
    drop(connection);
    assert!(
        store
            .needs_update(&item)
            .expect("legacy row requires content backfill")
    );

    let detail = store
        .document_scoped(&stable_id("test", "legacy-browser"), &["*".into()], 1024)
        .expect("detail")
        .expect("document");
    assert_eq!(detail.content, "alpha beta gamma");
    assert_eq!(detail.summary.chunk_count, 2);
    assert_eq!(
        detail.summary.content_chars,
        "alpha beta".len() + "beta gamma".len()
    );
    assert!(!detail.truncated);
}

#[test]
fn reconstruction_keeps_the_longest_overlap_and_exact_truncation_flag() {
    let mut content = String::from("before 界a界");
    let maximum = content.len() + "é".len();
    assert!(!append_reconstructed_chunk(&mut content, "界a界é", maximum));
    assert_eq!(content, "before 界a界é");
    assert!(!append_reconstructed_chunk(&mut content, "界é", maximum));
    assert!(append_reconstructed_chunk(&mut content, "界é!", maximum));
    assert_eq!(content, "before 界a界é");

    let mut repeated = "a".repeat(513);
    assert!(!append_reconstructed_chunk(
        &mut repeated,
        &"a".repeat(513),
        514
    ));
    assert_eq!(repeated.len(), 514);
}

#[test]
fn reconstruction_limits_the_separator_and_does_not_retain_an_oversized_tail() {
    let mut content = String::from("start");
    assert!(append_reconstructed_chunk(&mut content, "next", 6));
    assert_eq!(content, "start\n");

    let mut preview = String::new();
    let passage = format!("café🧠{}", "text ".repeat(1_000));
    assert!(append_reconstructed_chunk(&mut preview, &passage, 8));
    assert_eq!(preview, "café");
    assert!(preview.capacity() < passage.len());
}

#[test]
fn neighboring_content_is_acl_scoped_overlap_aware_and_bounded() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut item = document("neighbor-context", "alpha beta gamma delta");
    item.acl = vec!["work".into()];
    store
        .upsert(
            &item,
            &[
                ("alpha beta".into(), vec![1.0]),
                ("beta gamma".into(), vec![1.0]),
                ("gamma delta".into(), vec![1.0]),
            ],
        )
        .expect("insert document");
    let seed = format!("{}:1", stable_id("test", "neighbor-context"));

    let denied = store
        .neighboring_content_scoped(std::slice::from_ref(&seed), 1, 1024, &["personal".into()])
        .expect("denied context");
    assert!(denied.is_empty());

    let expanded = store
        .neighboring_content_scoped(std::slice::from_ref(&seed), 1, 1024, &["work".into()])
        .expect("expanded context");
    assert_eq!(expanded[&seed], "alpha beta gamma delta");

    let bounded = store
        .neighboring_content_scoped(std::slice::from_ref(&seed), 1, 12, &["work".into()])
        .expect("bounded context");
    assert_eq!(bounded[&seed], "alpha beta g");
}

#[test]
fn document_display_bound_preserves_unicode_boundaries() {
    assert_eq!(bounded_utf8_bytes("🧠memory".as_bytes().to_vec(), 5), "🧠m");
}

#[test]
fn snapshot_verification_accepts_earliest_core_schema_and_restores_it() {
    let directory = tempdir().expect("temporary directory");
    let legacy = directory.path().join("legacy.sqlite3");
    let restored = directory.path().join("restored.sqlite3");
    let connection = Connection::open(&legacy).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE documents(
               id TEXT PRIMARY KEY,source TEXT NOT NULL,source_id TEXT NOT NULL,
               title TEXT NOT NULL,uri TEXT,content_hash TEXT NOT NULL,
               updated_at TEXT NOT NULL,project TEXT NOT NULL,acl_json TEXT NOT NULL,
               metadata_json TEXT NOT NULL,UNIQUE(source,source_id));
             CREATE TABLE chunks(
               id TEXT PRIMARY KEY,document_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
               content TEXT NOT NULL,embedding_json TEXT NOT NULL);
             INSERT INTO documents VALUES('legacy-id','legacy','one','Legacy',NULL,'hash',
               '2026-01-01T00:00:00Z','demo','[]','{}');
             INSERT INTO chunks VALUES('legacy-id:0','legacy-id',0,'original chunk','[]');",
        )
        .unwrap();
    drop(connection);
    Store::verify(&legacy).expect("legacy snapshot structure");
    Store::restore(&restored, &legacy, None).expect("restore legacy snapshot");
    drop(Store::open(&restored).expect("migrate restored snapshot"));
    let connection = Connection::open(restored).unwrap();
    let chunk: String = connection
        .query_row(
            "SELECT content FROM chunks WHERE id='legacy-id:0'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(chunk, "original chunk");
}

#[test]
fn restore_refuses_partial_sync_identity_in_legacy_snapshots_before_writing() {
    let directory = tempdir().expect("temporary directory");
    for key in [DEVICE_IDENTITY_META_KEY, SYNC_SELF_DEVICE_META_KEY] {
        let source = directory.path().join(format!("{key}.sqlite3"));
        let target = directory.path().join(format!("target-{key}.sqlite3"));
        let recovery = directory.path().join(format!("recovery-{key}.sqlite3"));
        create_legacy_restore_fixture(&source, Some((key, "present")));
        Store::verify(&source).expect("legacy snapshot without sync tables verifies");
        let source_before = std::fs::read(&source).expect("source bytes");

        let error = Store::restore(&target, &source, Some(&recovery))
            .expect_err("identity-bearing restore must stop before replacement");

        assert!(
            error.to_string().contains("partial device identity"),
            "{error:#}"
        );
        assert!(!target.exists(), "refused restore must not create a target");
        assert!(
            !recovery.exists(),
            "refused restore must not create a recovery copy"
        );
        assert_eq!(
            std::fs::read(&source).expect("source remains readable"),
            source_before,
            "the verified source snapshot must remain unchanged"
        );
    }
    assert!(
        std::fs::read_dir(directory.path())
            .expect("inspect restore staging")
            .all(|entry| !entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".cortana-restore-")),
        "preflight refusal must not create a staging directory"
    );
}

#[test]
fn restore_refuses_sync_history_without_identity_metadata() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("history.sqlite3");
    let target = directory.path().join("restored.sqlite3");
    let store = Store::open(&source).expect("open local store");
    drop(store);
    let connection = Connection::open(&source).expect("open sync tables");
    connection
        .execute(
            "INSERT INTO sync_watermarks(peer_device,imported_watermark,
                   legacy_imported_watermark,acked_watermark,updated_at)
                 VALUES('old-peer',1,0,1,'2026-11-05T00:00:00Z')",
            [],
        )
        .expect("write sync history without identity metadata");
    let has_identity: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key IN (?1,?2))",
            params![DEVICE_IDENTITY_META_KEY, SYNC_SELF_DEVICE_META_KEY],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!has_identity, "fixture has history only");
    drop(connection);
    let source_before = std::fs::read(&source).expect("source bytes");

    let error = Store::restore(&target, &source, None)
        .expect_err("peer history must stop restore without identity metadata");

    assert!(
        error.to_string().contains("partial device identity"),
        "{error:#}"
    );
    assert!(!target.exists());
    assert_eq!(std::fs::read(&source).unwrap(), source_before);
}

#[test]
fn restore_refuses_local_snapshot_over_sync_enabled_destination() {
    let directory = tempdir().expect("temporary directory");
    let source_path = directory.path().join("local-only.sqlite3");
    let destination_path = directory.path().join("active.sqlite3");
    let recovery_path = directory.path().join("recovery.sqlite3");
    let source = Store::open(&source_path).expect("open local-only source");
    source
        .upsert(&document("restore-source", "local source"), &[])
        .expect("insert source document");
    drop(source);

    let destination = Store::open(&destination_path).expect("open sync destination");
    destination
        .upsert(&document("active-data", "keep current data"), &[])
        .expect("insert destination document");
    destination
        .meta_set(SYNC_SELF_DEVICE_META_KEY, "active-device")
        .expect("mark destination enrolled");
    destination
        .meta_set(DEVICE_IDENTITY_META_KEY, "{}")
        .expect("store destination identity");
    drop(destination);

    let error = Store::restore(&destination_path, &source_path, Some(&recovery_path))
        .expect_err("restore must not erase destination identity or history");

    assert!(
        error.to_string().contains("not this device's own"),
        "{error:#}"
    );
    assert!(
        !recovery_path.exists(),
        "preflight runs before recovery backup"
    );
    let destination = Store::open(&destination_path).expect("reopen preserved destination");
    let content: String = destination
        .connection
        .lock()
        .unwrap()
        .query_row(
            "SELECT content FROM documents WHERE source_id='active-data'",
            [],
            |row| row.get(0),
        )
        .expect("destination document remains");
    assert_eq!(content, "keep current data");
    assert_eq!(
        destination
            .meta_get(SYNC_SELF_DEVICE_META_KEY)
            .unwrap()
            .as_deref(),
        Some("active-device")
    );
}

fn enroll_fixture(store: &Store, device: &str) {
    store
        .meta_set(SYNC_SELF_DEVICE_META_KEY, device)
        .expect("device id");
    store
        .meta_set(DEVICE_IDENTITY_META_KEY, "{}")
        .expect("identity blob");
}

#[test]
fn restore_starts_a_new_journal_incarnation_and_drops_acknowledgements() {
    let directory = tempdir().expect("temporary directory");
    let source_path = directory.path().join("backup.sqlite3");
    let target_path = directory.path().join("restored.sqlite3");
    let store = Store::open(&source_path).expect("open");
    enroll_fixture(&store, "device-a");
    store
        .meta_set("sync.incarnation", "old-incarnation")
        .unwrap();
    store.meta_set("sync.generation", "2").unwrap();
    store
        .sync_write_connection()
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO sync_watermarks(peer_device,imported_watermark,acked_watermark,
                   peer_incarnation,updated_at)
                 VALUES('peer-b',3,5,'peer-incarnation','2026-11-06T00:00:00Z')",
            [],
        )
        .unwrap();
    drop(store);

    Store::restore(&target_path, &source_path, None).expect("restore this device's snapshot");

    let restored = Store::open(&target_path).expect("open restored");
    let incarnation = restored.meta_get("sync.incarnation").unwrap().unwrap();
    assert_ne!(
        incarnation, "old-incarnation",
        "a restore forks the journal"
    );
    assert_eq!(
        restored.meta_get("sync.generation").unwrap().as_deref(),
        Some("3")
    );
    let (imported, acked, peer_incarnation): (i64, i64, String) = restored
        .sync_write_connection()
        .lock()
        .unwrap()
        .query_row(
            "SELECT imported_watermark,acked_watermark,peer_incarnation
                 FROM sync_watermarks WHERE peer_device='peer-b'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(imported, 3, "what the backup holds stays imported");
    assert_eq!(acked, 0, "no peer has acknowledged the new incarnation");
    assert_eq!(peer_incarnation, "peer-incarnation");
    // The backup itself is untouched.
    let original = Store::open(&source_path).unwrap();
    assert_eq!(
        original.meta_get("sync.incarnation").unwrap().as_deref(),
        Some("old-incarnation")
    );
}

#[test]
fn restore_refuses_another_devices_snapshot_over_this_identity() {
    let directory = tempdir().expect("temporary directory");
    let source_path = directory.path().join("other.sqlite3");
    let destination_path = directory.path().join("active.sqlite3");
    let source = Store::open(&source_path).unwrap();
    enroll_fixture(&source, "device-b");
    drop(source);
    let destination = Store::open(&destination_path).unwrap();
    enroll_fixture(&destination, "device-a");
    drop(destination);

    let error = Store::restore(&destination_path, &source_path, None)
        .expect_err("another device's snapshot must not replace this identity");

    assert!(
        error.to_string().contains("not this device's own"),
        "{error:#}"
    );
    let destination = Store::open(&destination_path).unwrap();
    assert_eq!(
        destination
            .meta_get(SYNC_SELF_DEVICE_META_KEY)
            .unwrap()
            .as_deref(),
        Some("device-a")
    );
}

#[test]
fn restore_refuses_uninspectable_destination_without_creating_recovery_copy() {
    let directory = tempdir().expect("temporary directory");
    let source_path = directory.path().join("local-only.sqlite3");
    let destination_path = directory.path().join("unreadable.sqlite3");
    let recovery_path = directory.path().join("recovery.sqlite3");
    let source = Store::open(&source_path).expect("open local-only source");
    source
        .upsert(&document("restore-source", "local source"), &[])
        .expect("insert source document");
    drop(source);
    std::fs::write(&destination_path, b"not a SQLite database").unwrap();
    let destination_before = std::fs::read(&destination_path).unwrap();

    let error = Store::restore(&destination_path, &source_path, Some(&recovery_path))
        .expect_err("unknown destination state must fail closed");

    assert!(
        error
            .to_string()
            .contains("cannot safely inspect existing database"),
        "{error:#}"
    );
    assert_eq!(
        std::fs::read(&destination_path).unwrap(),
        destination_before,
        "uninspectable destination remains untouched"
    );
    assert!(!recovery_path.exists());
}

#[cfg(unix)]
#[test]
fn verified_snapshot_connection_does_not_follow_a_replaced_source_path() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("snapshot.sqlite3");
    let moved = directory.path().join("original.sqlite3");
    let replacement = directory.path().join("replacement.sqlite3");
    let output = directory.path().join("copied.sqlite3");
    let original = Store::open(&source).unwrap();
    original.upsert(&document("one", "original"), &[]).unwrap();
    drop(original);
    let other = Store::open(&replacement).unwrap();
    other
        .upsert(&document("other", "replacement"), &[])
        .unwrap();
    drop(other);
    let verified = open_verified_database(&source).unwrap();
    std::fs::rename(&source, &moved).unwrap();
    std::fs::rename(&replacement, &source).unwrap();
    let mut destination = Connection::open(&output).unwrap();
    let backup = rusqlite::backup::Backup::new(&verified, &mut destination).unwrap();
    backup
        .run_to_completion(128, std::time::Duration::from_millis(10), None)
        .unwrap();
    drop(backup);
    let content: String = destination
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "original");
}

#[test]
fn verified_snapshot_connection_pins_contents_against_in_place_change() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("snapshot.sqlite3");
    let output = directory.path().join("copied.sqlite3");
    let original = Store::open(&source).unwrap();
    original
        .upsert(&document("one", "verified original"), &[])
        .unwrap();
    drop(original);
    let verified = open_verified_database(&source).unwrap();
    let writer = Connection::open(&source).unwrap();
    writer
        .execute(
            "UPDATE documents SET content='changed after verification' WHERE source_id='one'",
            [],
        )
        .unwrap();
    drop(writer);
    let mut destination = Connection::open(&output).unwrap();
    let backup = rusqlite::backup::Backup::new(&verified, &mut destination).unwrap();
    backup
        .run_to_completion(128, std::time::Duration::from_millis(10), None)
        .unwrap();
    drop(backup);
    let content: String = destination
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "verified original");
}

#[test]
fn rollback_journal_snapshot_blocks_writer_until_verification_releases() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("snapshot.sqlite3");
    let original = Store::open(&source).unwrap();
    original
        .upsert(&document("one", "verified original"), &[])
        .unwrap();
    drop(original);
    let writer = Connection::open(&source).unwrap();
    writer.execute_batch("PRAGMA journal_mode=DELETE").unwrap();
    writer
        .busy_timeout(std::time::Duration::from_millis(50))
        .unwrap();
    let verified = open_verified_database(&source).unwrap();
    let error = writer
        .execute(
            "UPDATE documents SET content='later' WHERE source_id='one'",
            [],
        )
        .expect_err("pinned reader must block rollback-journal writer");
    assert!(matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    ));
    drop(verified);
    assert_eq!(
        writer
            .execute(
                "UPDATE documents SET content='later' WHERE source_id='one'",
                []
            )
            .unwrap(),
        1
    );
}

#[test]
fn restore_copies_verified_snapshot_when_source_changes_in_place() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("snapshot.sqlite3");
    let destination = directory.path().join("active.sqlite3");
    let recovery = directory.path().join("recovery.sqlite3");
    let source_store = Store::open(&source).unwrap();
    source_store
        .upsert(&document("one", "verified original"), &[])
        .unwrap();
    drop(source_store);
    let active = Store::open(&destination).unwrap();
    active
        .upsert(&document("active", "keep recovery"), &[])
        .unwrap();
    drop(active);
    Store::restore_after_verification(&destination, &source, Some(&recovery), || {
        let writer = Connection::open(&source)?;
        writer.execute(
            "UPDATE documents SET content='changed after verification' WHERE source_id='one'",
            [],
        )?;
        Ok(())
    })
    .expect("restore verified version");
    let restored = Connection::open(&destination).unwrap();
    let content: String = restored
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "verified original");
    let backup = Connection::open(&recovery).unwrap();
    let prior: String = backup
        .query_row(
            "SELECT content FROM documents WHERE source_id='active'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(prior, "keep recovery");
    let changed = Connection::open(&source).unwrap();
    let live: String = changed
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(live, "changed after verification");
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".cortana-restore-"))
        .collect();
    assert!(leftovers.is_empty(), "staging leftovers: {leftovers:?}");
}

#[test]
fn snapshot_verification_rejects_incompatible_core_table() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("wrong.sqlite3");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch("CREATE TABLE meta(key TEXT,value TEXT); CREATE TABLE documents(id TEXT); CREATE TABLE chunks(id TEXT);").unwrap();
    drop(connection);
    let error = Store::verify(&path).expect_err("incompatible schema is not a snapshot");
    assert!(
        error
            .to_string()
            .contains("not a Cortana snapshot: incompatible documents schema")
    );
}

#[test]
fn restore_cleans_staging_if_recovery_backup_fails() {
    let directory = tempdir().expect("temporary directory");
    let source = directory.path().join("source.sqlite3");
    let destination = directory.path().join("active.sqlite3");
    let recovery = directory.path().join("existing.sqlite3");
    let source_store = Store::open(&source).unwrap();
    source_store
        .upsert(&document("source", "source content"), &[])
        .unwrap();
    drop(source_store);
    let active = Store::open(&destination).unwrap();
    active
        .upsert(&document("active", "keep active"), &[])
        .unwrap();
    drop(active);
    std::fs::write(&recovery, b"existing recovery").unwrap();
    assert!(Store::restore(&destination, &source, Some(&recovery)).is_err());
    assert_eq!(std::fs::read(&recovery).unwrap(), b"existing recovery");
    let connection = Connection::open(&destination).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE source_id='active'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "keep active");
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().starts_with(".cortana-restore-"))
        .collect();
    assert!(leftovers.is_empty(), "staging leftovers: {leftovers:?}");
}

#[cfg(unix)]
#[test]
fn restore_from_hard_link_alias_in_rollback_mode_preserves_documents() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let alias = directory.path().join("alias.sqlite3");
    let recovery = directory.path().join("recovery.sqlite3");
    let store = Store::open(&path).unwrap();
    store
        .upsert(&document("one", "keep this document"), &[])
        .unwrap();
    drop(store);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=DELETE")
        .unwrap();
    drop(connection);
    std::fs::hard_link(&path, &alias).unwrap();
    Store::restore(&path, &alias, Some(&recovery)).expect("restore through hard link");
    Store::verify(&recovery).expect("recovery backup");
    let connection = Connection::open(path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "keep this document");
}

#[test]
fn restore_from_same_rollback_mode_database_preserves_documents() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let recovery = directory.path().join("recovery.sqlite3");
    let store = Store::open(&path).unwrap();
    store
        .upsert(&document("one", "keep this document"), &[])
        .unwrap();
    drop(store);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=DELETE")
        .unwrap();
    drop(connection);
    Store::restore(&path, &path, Some(&recovery)).expect("self restore in rollback mode");
    Store::verify(&recovery).expect("recovery backup");
    let connection = Connection::open(path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "keep this document");
}

#[test]
fn restore_from_same_database_preserves_documents() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    store
        .upsert(&document("one", "keep this document"), &[])
        .unwrap();
    drop(store);
    let recovery = directory.path().join("recovery.sqlite3");
    Store::restore(&path, &path, Some(&recovery)).expect("self restore");
    Store::verify(&recovery).expect("recovery backup");
    let connection = Connection::open(path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM documents WHERE source_id='one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "keep this document");
}

#[test]
fn legacy_store_adds_canonical_content_column() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("legacy.sqlite3");
    let connection = Connection::open(&path).expect("legacy database");
    connection
        .execute_batch(
            "CREATE TABLE documents(
                   id TEXT PRIMARY KEY,source TEXT NOT NULL,source_id TEXT NOT NULL,
                   title TEXT NOT NULL,uri TEXT,content_hash TEXT NOT NULL,
                   updated_at TEXT NOT NULL,project TEXT NOT NULL,acl_json TEXT NOT NULL,
                   metadata_json TEXT NOT NULL,UNIQUE(source,source_id));",
        )
        .expect("legacy schema");
    connection
        .execute(
            "INSERT INTO documents(
                   id,source,source_id,title,uri,content_hash,updated_at,project,acl_json,metadata_json
                 ) VALUES('legacy-id','notes','legacy-source','Legacy',NULL,'hash',
                          '2026-01-01T00:00:00Z','demo','[]','{\"ref\":\"legacy-target\"}')",
            [],
        )
        .expect("legacy document");
    drop(connection);

    drop(Store::open(&path).expect("migrate store"));
    let connection = Connection::open(&path).expect("inspect store");
    let columns = connection
        .prepare("PRAGMA table_info(documents)")
        .expect("table info")
        .query_map([], |row| row.get::<_, String>(1))
        .expect("columns")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("column names");
    assert!(columns.iter().any(|column| column == "content"));
    let link_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM document_links
                 WHERE document_id='legacy-id' AND target='legacy-target'",
            [],
            |row| row.get(0),
        )
        .expect("backfilled link");
    assert_eq!(link_count, 1);
}

#[test]
fn migrates_legacy_memory_kind_into_independent_axes_without_revision_bump() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("legacy-memory.sqlite3");
    let connection = Connection::open(&path).expect("legacy database");
    connection
        .execute_batch(
            "CREATE TABLE memories(
                   id TEXT PRIMARY KEY,kind TEXT NOT NULL,project TEXT NOT NULL,
                   title TEXT NOT NULL,content TEXT NOT NULL,source TEXT NOT NULL,
                   source_id TEXT NOT NULL,dedupe_key TEXT,confidence REAL NOT NULL,
                   importance REAL NOT NULL,status TEXT NOT NULL,acl_json TEXT NOT NULL,
                   provenance_json TEXT NOT NULL,observed_at TEXT NOT NULL,
                   valid_from TEXT NOT NULL,valid_until TEXT,supersedes_id TEXT,
                   created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                 INSERT INTO memories(
                   id,kind,project,title,content,source,source_id,dedupe_key,
                   confidence,importance,status,acl_json,provenance_json,
                   observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at)
                 VALUES
                   ('working-id','working','work','Working','temporary context','agent','working-id',NULL,
                    0.7,0.5,'active','[\"work\"]','{}','2026-01-01T00:00:00Z',
                    '2026-01-01T00:00:00Z',NULL,NULL,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
                   ('preference-id','preference','work','Preference','durable preference','agent','preference-id',NULL,
                    0.8,0.6,'retracted','[\"work\"]','{}','2026-01-01T00:00:00Z',
                    '2026-01-01T00:00:00Z',NULL,NULL,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .expect("legacy schema");
    drop(connection);

    let migrated = Store::open(&path).expect("migrate store");
    assert_eq!(migrated.memory_revision().expect("revision"), 0);
    let connection = Connection::open(&path).expect("inspect migration metadata");
    assert_eq!(
        connection
            .query_row(
                "SELECT value FROM meta WHERE key='memory_axes_schema'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("axes schema marker"),
        "1"
    );
    drop(connection);
    let working = migrated
        .memory("working-id")
        .expect("working memory")
        .expect("working record");
    assert_eq!(working.kind, "working");
    assert_eq!(working.content_type, "semantic");
    assert_eq!(working.retention_tier, "working");
    assert_eq!(working.scope, "workspace");
    let preference = migrated
        .memory("preference-id")
        .expect("preference memory")
        .expect("preference record");
    assert_eq!(preference.content_type, "preference");
    assert_eq!(preference.retention_tier, "durable");
    assert_eq!(preference.status, "retracted");
    drop(migrated);

    let reopened = Store::open(&path).expect("idempotent reopen");
    assert_eq!(reopened.memory_revision().expect("revision"), 0);
    assert_eq!(
        reopened
            .memory("working-id")
            .expect("working memory")
            .expect("working record")
            .retention_tier,
        "working"
    );
    let indexes = Connection::open(&path)
        .expect("inspect indexes")
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='memories'")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("memory indexes");
    assert!(indexes.iter().any(|name| name == "idx_memories_axes"));
}

#[test]
fn resumes_partially_applied_memory_axes_migration_without_losing_legacy_meaning() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("partial-memory-axes.sqlite3");
    let connection = Connection::open(&path).expect("partial database");
    connection
        .execute_batch(
            "CREATE TABLE memories(
                   id TEXT PRIMARY KEY,kind TEXT NOT NULL,
                   content_type TEXT NOT NULL DEFAULT 'semantic',
                   retention_tier TEXT NOT NULL DEFAULT 'durable',
                   scope TEXT NOT NULL DEFAULT 'workspace',project TEXT NOT NULL,
                   title TEXT NOT NULL,content TEXT NOT NULL,source TEXT NOT NULL,
                   source_id TEXT NOT NULL,dedupe_key TEXT,confidence REAL NOT NULL,
                   importance REAL NOT NULL,status TEXT NOT NULL,acl_json TEXT NOT NULL,
                   provenance_json TEXT NOT NULL,observed_at TEXT NOT NULL,
                   valid_from TEXT NOT NULL,valid_until TEXT,supersedes_id TEXT,
                   created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                 INSERT INTO memories(
                   id,kind,project,title,content,source,source_id,dedupe_key,
                   confidence,importance,status,acl_json,provenance_json,
                   observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at)
                 VALUES(
                   'preference-id','preference','work','Preference','durable preference',
                   'agent','preference-id',NULL,0.8,0.6,'active','[\"work\"]','{}',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',NULL,NULL,
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .expect("partial schema");
    drop(connection);

    let migrated = Store::open(&path).expect("resume migration");
    let preference = migrated
        .memory("preference-id")
        .expect("preference memory")
        .expect("preference record");
    assert_eq!(preference.content_type, "preference");
    assert_eq!(preference.retention_tier, "durable");
    assert_eq!(preference.scope, "workspace");
    assert_eq!(migrated.memory_revision().expect("revision"), 0);
}

#[test]
fn lexical_scope_filter_applies_before_the_candidate_limit() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    // Thirty better-ranked matches in another project come first in FTS
    // rank order, well past the candidate limit of a one-result query.
    for index in 0..30 {
        let mut other = document(&format!("other-{index}"), "alpha alpha alpha");
        other.project = "other".into();
        store
            .upsert(&other, &[(other.content.clone(), vec![1.0])])
            .expect("other project");
    }
    let wanted = document("wanted", "alpha beta gamma delta epsilon zeta");
    store
        .upsert(&wanted, &[(wanted.content.clone(), vec![1.0])])
        .expect("wanted project");
    let ids = store
        .lexical_ids_scoped("alpha", Some("demo"), None, 1, &["*".into()])
        .expect("scoped lexical");
    assert_eq!(ids, vec![format!("{}:0", stable_id("test", "wanted"))]);
    let unscoped = store
        .lexical_ids_scoped("alpha", None, None, 5, &["*".into()])
        .expect("unscoped lexical");
    assert_eq!(unscoped.len(), 5);
    assert!(!unscoped.contains(&ids[0]), "weaker match ranks last");
}

/// The lexical search as it ran before scoped rankings were bounded: rank
/// every match, resolve each through its chunk id, keep the first
/// `8 * limit` in scope per search and the visible ones among them.
fn reference_lexical_ids(
    connection: &Connection,
    query: &str,
    project: Option<&str>,
    source: Option<&str>,
    limit: usize,
    principal_acl: &[String],
) -> Vec<String> {
    let terms = lexical_query_terms(query);
    if terms.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut searches = Vec::new();
    if terms.len() > 1 {
        if terms.len() > 2 {
            searches.push(terms.join(" AND "));
        }
        for right in 1..terms.len().min(12) {
            searches.push(format!("{} AND {}", terms[0], terms[right]));
        }
    }
    searches.push(terms.join(" OR "));
    let candidate_limit = limit * 8;
    let mut allowed = Vec::new();
    let mut seen = HashSet::new();
    for search in searches {
        let rows = connection
            .prepare(
                "SELECT c.id,d.acl_json FROM chunks_fts f
                 JOIN chunks c ON c.id=f.chunk_id
                 JOIN documents d ON d.id=c.document_id
                 WHERE chunks_fts MATCH ?1
                   AND (?2 IS NULL OR d.project=?2)
                   AND (?3 IS NULL OR d.source=?3)
                 ORDER BY bm25(chunks_fts),f.rowid",
            )
            .expect("reference ranking")
            .query_map(params![search, project, source], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("reference rows")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("reference rows");
        for (id, acl_json) in rows.into_iter().take(candidate_limit) {
            let acl = serde_json::from_str::<Vec<String>>(&acl_json).expect("acl");
            if acl_allows(&acl, principal_acl) && seen.insert(id.clone()) {
                allowed.push(id);
                if allowed.len() == limit {
                    return allowed;
                }
            }
        }
    }
    allowed
}

#[test]
fn bounded_lexical_rankings_match_the_unbounded_reference() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    const WORDS: [&str; 6] = ["alpha", "beta", "gamma", "delta", "omega", "sigma"];
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    };
    for index in 0..240 {
        let mut value = document(&format!("doc-{index}"), "");
        value.project = ["demo", "other", "third"][index % 3].into();
        value.source = ["test", "mail"][(index / 3) % 2].into();
        value.acl = match index % 4 {
            0 => Vec::new(),
            1 => vec!["team-a".into()],
            2 => vec!["team-b".into()],
            _ => vec!["team-a".into(), "team-b".into()],
        };
        let chunks = (0..3)
            .map(|_| {
                let words = 2 + next(12);
                let text = (0..words)
                    .map(|_| WORDS[next(WORDS.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                (text, vec![1.0_f32, 0.0])
            })
            .collect::<Vec<_>>();
        value.content = chunks
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        store.upsert(&value, &chunks).expect("upsert");
    }
    let compare = |store: &Store| {
        let writer = store.writer();
        for query in [
            "alpha",
            "alpha beta",
            "gamma delta omega",
            "sigma beta alpha delta",
        ] {
            for (project, source) in [
                (None, None),
                (Some("demo"), None),
                (None, Some("mail")),
                (Some("other"), Some("test")),
                (Some("missing"), None),
            ] {
                for principal in [vec!["*".to_string()], vec!["team-a".to_string()]] {
                    for limit in [1, 3, 10, 40] {
                        let expected = reference_lexical_ids(
                            &writer, query, project, source, limit, &principal,
                        );
                        let actual = store
                            .lexical_ids_scoped(query, project, source, limit, &principal)
                            .expect("lexical");
                        assert_eq!(
                            actual, expected,
                            "{query:?} {project:?} {source:?} {principal:?} {limit}"
                        );
                    }
                }
            }
        }
    };
    compare(&store);
    // An FTS row under a chunk's rowid but naming another chunk is in the
    // scope set and fails to resolve: the bounded rankings read past it.
    store
        .writer()
        .execute_batch(
            "UPDATE chunks_fts SET chunk_id='gone:'||rowid WHERE rowid%7=0 AND rowid<600;",
        )
        .expect("mis-keyed FTS rows");
    compare(&store);
    // FTS rows whose chunks are gone, above every chunk rowid, rank first
    // and never resolve.
    store
        .writer()
        .execute_batch(
            "WITH RECURSIVE n(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM n WHERE value<40)
             INSERT INTO chunks_fts(rowid,chunk_id,title,content)
             SELECT 100000+value,'orphan:'||value,'alpha','alpha alpha alpha beta gamma' FROM n;",
        )
        .expect("orphan FTS rows");
    let best: i64 = store
        .writer()
        .query_row(
            "SELECT rowid FROM chunks_fts WHERE chunks_fts MATCH 'alpha'
             ORDER BY bm25(chunks_fts),rowid LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("best match");
    assert!(best > 100_000, "the orphaned rows rank first");
    compare(&store);
    // An older binary keys new FTS rows by its own counter: scoped searches
    // fall back to filtering the full ranking.
    store
        .writer()
        .execute_batch(
            "INSERT INTO chunks_fts(chunk_id,title,content)
             SELECT id,'moved','alpha omega' FROM chunks WHERE rowid<=12;",
        )
        .expect("misaligned FTS rows");
    compare(&store);
}

#[test]
fn memory_recall_breaks_bm25_ties_by_importance_past_the_candidate_limit() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    // Identical text scores identically in FTS; the most important memory is
    // written last, so it is the last of the tie in FTS order and falls
    // beyond the candidate limit (4 for one result) unless ties are ranked
    // by the secondary keys.
    for index in 0..8 {
        store
            .remember(&crate::memory::MemoryInput {
                kind: "semantic".into(),
                project: "work".into(),
                title: "shared note".into(),
                content: "deployment window is friday".into(),
                source: "agent".into(),
                source_id: format!("note-{index}"),
                dedupe_key: Some(format!("note-{index}")),
                confidence: 0.8,
                importance: if index == 7 { 0.9 } else { 0.1 },
                acl: Vec::new(),
                provenance: serde_json::json!({}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("remember");
    }
    let results = store
        .recall_memories("deployment friday", Some("work"), None, 1, &["*".into()])
        .expect("recall");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].memory.source_id, "note-7");
}

#[test]
fn recall_filters_memory_axes_independently_and_keeps_idempotent_revision() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let base = |title: &str, content: &str| crate::memory::MemoryInput {
        kind: "semantic".into(),
        project: "work".into(),
        title: title.into(),
        content: content.into(),
        source: "agent".into(),
        source_id: title.into(),
        dedupe_key: Some(title.into()),
        confidence: 0.8,
        importance: 0.6,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"test":true}),
        supersedes_id: None,
        valid_until: None,
    };
    let working_axes = crate::memory::MemoryAxes::with_overrides(
        "semantic",
        Some("semantic"),
        Some("working"),
        Some("workspace"),
    )
    .expect("working axes");
    store
        .remember_scoped_with_axes(
            &base("working-note", "release checklist working note"),
            &["work".into()],
            false,
            working_axes,
        )
        .expect("working memory");
    store
        .remember(&base("durable-note", "release checklist durable note"))
        .expect("durable memory");
    let revision = store.memory_revision().expect("revision");
    store
        .remember_scoped_with_axes(
            &base("working-note", "release checklist working note"),
            &["work".into()],
            false,
            working_axes,
        )
        .expect("idempotent working memory");
    assert_eq!(store.memory_revision().expect("stable revision"), revision);

    let working = store
        .recall_memories_with_axes(
            "release checklist",
            Some("work"),
            None,
            None,
            Some("working"),
            Some("workspace"),
            10,
            &["work".into()],
        )
        .expect("working recall");
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].memory.source_id, "working-note");
    let durable = store
        .recall_memories_with_axes(
            "release checklist",
            Some("work"),
            None,
            Some("semantic"),
            Some("durable"),
            Some("workspace"),
            10,
            &["work".into()],
        )
        .expect("durable recall");
    assert_eq!(durable.len(), 1);
    assert_eq!(durable[0].memory.source_id, "durable-note");
}

#[test]
fn unbound_session_and_principal_memory_scopes_fail_closed() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let input = crate::memory::MemoryInput {
        kind: "semantic".into(),
        project: "work".into(),
        title: "Scoped note".into(),
        content: "Scoped content".into(),
        source: "agent".into(),
        source_id: "scoped-note".into(),
        dedupe_key: None,
        confidence: 0.8,
        importance: 0.6,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"test":true}),
        supersedes_id: None,
        valid_until: None,
    };
    for scope in ["session", "principal"] {
        let axes = crate::memory::MemoryAxes::with_overrides(
            "semantic",
            None,
            Some("working"),
            Some(scope),
        )
        .expect("axes");
        let error = store
            .remember_scoped_with_axes(&input, &["work".into()], false, axes)
            .expect_err("unbound narrow scope must fail closed");
        assert!(error.to_string().contains("identity binding"));
    }
}

#[test]
fn owner_global_memory_is_hidden_from_acl_matching_non_owners() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let input = crate::memory::MemoryInput {
        kind: "preference".into(),
        project: "work".into(),
        title: "Owner preference".into(),
        content: "Prefer private owner policy".into(),
        source: "owner".into(),
        source_id: "owner-preference".into(),
        dedupe_key: Some("owner-preference".into()),
        confidence: 0.9,
        importance: 0.8,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"test":true}),
        supersedes_id: None,
        valid_until: None,
    };
    let axes =
        crate::memory::MemoryAxes::with_overrides("preference", None, None, Some("owner-global"))
            .expect("owner axes");
    let owner_memory = store
        .remember_scoped_with_axes(&input, &["*".into()], true, axes)
        .expect("owner memory");

    assert!(
        store
            .recall_memories(
                "private owner policy",
                Some("work"),
                None,
                10,
                &["work".into()]
            )
            .expect("scoped recall")
            .is_empty()
    );
    assert!(
        store
            .export_memories(None, None, 100, &["work".into()])
            .expect("scoped export")
            .is_empty()
    );
    assert_eq!(
        store
            .memory_stats_scoped(&["work".into()])
            .expect("scoped stats")
            .total,
        0
    );
    assert!(
        store
            .forget_memory_scoped(&owner_memory.id, &["work".into()], false)
            .is_err()
    );

    let overwrite_error = store
        .remember_scoped_with_axes(
            &crate::memory::MemoryInput {
                content: "Overwrite owner policy".into(),
                ..input.clone()
            },
            &["work".into()],
            false,
            crate::memory::MemoryAxes::from_legacy_kind("preference").expect("workspace axes"),
        )
        .expect_err("non-owner dedupe must not reach owner-global memory");
    assert!(overwrite_error.to_string().contains("owner authorization"));

    let supersede_error = store
        .remember_scoped(
            &crate::memory::MemoryInput {
                title: "Replacement".into(),
                source_id: "replacement".into(),
                dedupe_key: Some("replacement".into()),
                supersedes_id: Some(owner_memory.id),
                ..input
            },
            &["work".into()],
            false,
        )
        .expect_err("non-owner must not supersede owner-global memory");
    assert!(supersede_error.to_string().contains("owner authorization"));
}

#[test]
fn unchanged_documents_skip_work_and_reconciliation_deletes_stale_rows() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut first = document("one", "first");
    first.metadata = serde_json::json!({
        "root": "résumé\\draft\n\"",
        "extraction": {"sections": [{"number": 1, "no_text": false}, null]},
        "code": {"observed_at": "2026-01-02T00:00:00Z"},
    });
    let second = document("two", "second");
    assert_eq!(store.corpus_revision().expect("initial revision"), 0);
    assert!(store.needs_update(&first).expect("check first"));
    store
        .upsert(&first, &[("first".into(), vec![1.0])])
        .expect("insert first");
    let stored: String = store
        .writer()
        .query_row("SELECT metadata_json FROM documents", [], |row| row.get(0))
        .expect("stored metadata");
    assert_eq!(stored, first.metadata.to_string());
    assert_eq!(store.corpus_revision().expect("first revision"), 1);
    store
        .upsert(&second, &[("second".into(), vec![1.0])])
        .expect("insert second");
    assert_eq!(store.corpus_revision().expect("second revision"), 2);
    assert!(
        !store
            .upsert(&first, &[("first".into(), vec![1.0])])
            .expect("skip unchanged")
    );
    assert_eq!(store.corpus_revision().expect("unchanged revision"), 2);
    assert!(!store.needs_update(&first).expect("check unchanged"));
    let mut refreshed = first.clone();
    refreshed.updated_at += chrono::Duration::days(1);
    store
        .refresh_timestamp(&refreshed)
        .expect("refresh timestamp");
    assert_eq!(store.corpus_revision().expect("timestamp revision"), 3);
    assert_eq!(
        store.all_chunks(None, None).expect("chunks")[0].updated_at,
        refreshed.updated_at
    );

    let deleted = store
        .reconcile("test", "demo", &["one".into()])
        .expect("reconcile");
    assert_eq!(deleted, 1);
    assert_eq!(store.corpus_revision().expect("reconcile revision"), 4);
    assert_eq!(
        store
            .all_chunks(Some("demo"), Some("test"))
            .expect("remaining")
            .len(),
        1
    );
    let stats = store.stats().expect("stats");
    assert_eq!(stats.documents, 1);
    assert_eq!(stats.chunks, 1);
    assert_eq!(stats.sources[0].source, "test");
    assert_eq!(stats.embedding_cache_entries, 0);
}

#[test]
fn empty_chunk_upsert_preserves_unchanged_derived_state_and_clears_changed_state() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let original = document("empty-chunks", "canonical content");
    store
        .upsert(&original, &[("indexed chunk".into(), vec![1.0])])
        .expect("insert document with chunk");
    let revision = store.corpus_revision().expect("initial revision");

    assert!(
        !store
            .upsert(&original, &[])
            .expect("unchanged empty upsert"),
        "empty input for an unchanged document must retain its local derived chunks"
    );
    assert_eq!(store.stats().expect("stats").chunks, 1);
    assert_eq!(store.corpus_revision().expect("stable revision"), revision);
    assert_eq!(
        store
            .lexical_ids("indexed", Some("demo"), Some("test"), 10)
            .expect("existing FTS entry")
            .len(),
        1
    );

    let mut changed = original;
    changed.content = "updated canonical content".into();
    assert!(
        store.upsert(&changed, &[]).expect("changed empty upsert"),
        "changed canonical content without chunks must still invalidate old derived state"
    );
    assert_eq!(store.stats().expect("updated stats").chunks, 0);
    assert_eq!(
        store
            .lexical_ids("indexed", Some("demo"), Some("test"), 10)
            .expect("old FTS entry removed")
            .len(),
        0
    );
    assert_eq!(
        store.corpus_revision().expect("changed revision"),
        revision + 1
    );
}

#[test]
fn stats_do_not_wait_for_shared_document_read_connection() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let read_connection = store.readers.hold_all();
    let worker_store = store.clone();
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (result_sender, result_receiver) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        started_sender.send(()).expect("signal worker start");
        result_sender
            .send(worker_store.stats())
            .expect("send stats result");
    });

    started_receiver
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("stats worker starts");
    let result_before_unlock = result_receiver.recv_timeout(std::time::Duration::from_secs(2));
    drop(read_connection);
    worker.join().expect("stats worker joins");

    assert!(
        matches!(result_before_unlock, Ok(Ok(_))),
        "status stats should finish while document reads are queued: {result_before_unlock:?}"
    );
}

#[test]
fn memory_stats_do_not_wait_for_shared_document_read_connection() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let read_connection = store.readers.hold_all();
    let worker_store = store.clone();
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (result_sender, result_receiver) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        started_sender.send(()).expect("signal worker start");
        result_sender
            .send((
                worker_store.memory_stats(),
                worker_store.memory_stats_scoped(&["work".into()]),
            ))
            .expect("send memory stats result");
    });

    started_receiver
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("memory stats worker starts");
    let result_before_unlock = result_receiver.recv_timeout(std::time::Duration::from_secs(2));
    drop(read_connection);
    worker.join().expect("memory stats worker joins");

    let (owner_stats, scoped_stats) =
        result_before_unlock.expect("memory stats must not wait for shared document reads");
    assert_eq!(owner_stats.expect("owner memory stats").total, 0);
    assert_eq!(scoped_stats.expect("scoped memory stats").total, 0);
}

#[test]
fn document_browser_does_not_wait_for_memory_stats_connection() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let item = document("browse-during-memory-stats", "visible content");
    store
        .upsert(&item, &[(item.content.clone(), vec![1.0])])
        .expect("insert document");
    let memory_stats_connection = store
        .memory_stats_connection
        .lock()
        .expect("memory stats connection");
    let worker_store = store.clone();
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (result_sender, result_receiver) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        started_sender.send(()).expect("signal worker start");
        result_sender
            .send(worker_store.list_documents_scoped(None, None, None, None, 1, &[]))
            .expect("send document page");
    });

    started_receiver
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("document worker starts");
    let result_before_unlock = result_receiver.recv_timeout(std::time::Duration::from_secs(2));
    drop(memory_stats_connection);
    worker.join().expect("document worker joins");

    let page = result_before_unlock
        .expect("document browser must not wait on memory statistics")
        .expect("document page");
    assert_eq!(page.documents[0].source_id, "browse-during-memory-stats");
}

#[test]
fn status_source_stats_use_covering_indexes() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let connection = store.reader();

    for (name, query, index) in [
        (
            "document ACLs",
            DOCUMENT_ACLS_QUERY,
            "USING COVERING INDEX idx_documents_scope_acl",
        ),
        (
            "documents",
            DOCUMENT_STATS_QUERY,
            "USING COVERING INDEX idx_documents_scope_acl",
        ),
        (
            "chunks",
            vector_index::CHUNK_COUNTS_QUERY,
            "USING COVERING INDEX idx_chunk_vectors_document",
        ),
    ] {
        let plan = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .expect("explain source stats query")
            .query_map([], |row| row.get::<_, String>(3))
            .expect("query plan")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("plan details");
        assert!(
            plan.iter().any(|detail| detail.contains(index)),
            "{name} pass should read only a covering index; plan: {plan:?}"
        );
        assert!(
            plan.iter().all(|detail| !detail.contains("TEMP B-TREE")),
            "{name} pass should not sort; plan: {plan:?}"
        );
    }
}

#[test]
fn status_stats_reuse_unchanged_snapshots_and_canonicalize_scopes() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let mut work = document("work", "work content");
    work.project = "work".into();
    work.acl = vec!["work".into()];
    let mut personal = document("personal", "personal content");
    personal.project = "personal".into();
    personal.acl = vec!["personal".into()];
    let mut public = document("public", "public content");
    public.project = "public".into();
    for item in [&work, &personal, &public] {
        store
            .upsert(item, &[(item.content.clone(), vec![1.0])])
            .expect("insert document");
    }

    let allowed = HashSet::new();
    let combined_acl = vec!["work".into(), "personal".into()];
    let first = store
        .stats_scoped(&combined_acl, &allowed)
        .expect("initial scoped stats");
    assert_eq!(first.documents, 3);
    assert_eq!(stats_computations(&store), 1);

    let reordered_acl = vec!["personal".into(), "work".into()];
    let same_scope = store
        .stats_scoped(&reordered_acl, &allowed)
        .expect("cached scoped stats");
    assert_eq!(same_scope.documents, first.documents);
    assert_eq!(stats_computations(&store), 1);

    let empty_acl = store
        .stats_scoped(&[], &allowed)
        .expect("empty scoped stats");
    assert_eq!(empty_acl.documents, 1);
    assert_eq!(stats_computations(&store), 2);

    let owner = store.stats().expect("owner stats");
    assert_eq!(owner.documents, 3);
    assert_eq!(store.stats().expect("cached owner stats").documents, 3);
    assert_eq!(stats_computations(&store), 3);
}

#[test]
fn status_stats_cache_invalidates_after_external_sqlite_commit() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("store");
    assert_eq!(store.stats().expect("initial stats").documents, 0);
    assert_eq!(stats_computations(&store), 1);

    let mut external = Connection::open(&path).expect("external sqlite connection");
    let transaction = external.transaction().expect("external write transaction");
    transaction
        .execute(
            "INSERT INTO documents(
                   id,source,source_id,title,uri,content_hash,updated_at,project,
                   acl_json,metadata_json,content
                 ) VALUES('external-doc','external','external-id','title',NULL,'hash',
                          '2026-10-03T00:00:00Z','external-project','[]','{}','fixture')",
            [],
        )
        .expect("external document insert");
    transaction
        .execute(
            "INSERT INTO chunks(
                   id,document_id,ordinal,content,embedding_blob
                 ) VALUES('external-chunk','external-doc',0,'fixture',?1)",
            [encode_embedding(&[1.0])],
        )
        .expect("external chunk insert");
    transaction
        .execute(
            "INSERT INTO embedding_cache(
                   fingerprint,content_hash,embedding_json,embedding_blob,hits,
                   created_at,last_used_at
                 ) VALUES('fixture','hash','[1.0]',NULL,7,
                          '2026-10-03T00:00:00Z','2026-10-03T00:00:00Z')",
            [],
        )
        .expect("external cache insert");
    transaction.commit().expect("external commit");

    let refreshed = store.stats().expect("stats after external commit");
    assert_eq!(refreshed.documents, 1);
    assert_eq!(refreshed.chunks, 1);
    assert_eq!(refreshed.embedding_cache_entries, 1);
    assert_eq!(refreshed.embedding_cache_hits, 7);
    assert_eq!(refreshed.sources[0].documents, 1);
    assert_eq!(refreshed.sources[0].chunks, 1);
    assert_eq!(stats_computations(&store), 2);
}

#[test]
fn status_stats_cache_keys_isolate_acl_and_allowed_sync_sources() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let mut work = document("work", "work content");
    work.project = "work".into();
    work.acl = vec!["work".into()];
    let mut personal = document("personal", "personal content");
    personal.project = "personal".into();
    personal.acl = vec!["personal".into()];
    for item in [&work, &personal] {
        store
            .upsert(item, &[(item.content.clone(), vec![1.0])])
            .expect("insert document");
    }
    for (source, project) in [
        ("work-drive", "work"),
        ("work-chat", "work"),
        ("personal-notes", "personal"),
    ] {
        let run = store
            .begin_sync(source, project, 10, 1_024, 30)
            .expect("begin sync");
        store
            .finish_sync(&run, SyncRunStatus::Failed, None, None, None)
            .expect("finish sync");
    }

    let allowed_work = HashSet::from([
        ("work-drive".to_string(), "work".to_string()),
        ("work-chat".to_string(), "work".to_string()),
    ]);
    let reordered_allowed_work = HashSet::from([
        ("work-chat".to_string(), "work".to_string()),
        ("work-drive".to_string(), "work".to_string()),
    ]);
    let work_stats = store
        .stats_scoped(&["work".into()], &allowed_work)
        .expect("work stats");
    assert_eq!(work_stats.documents, 1);
    assert_eq!(work_stats.sync_runs.len(), 2);
    assert_eq!(stats_computations(&store), 1);

    let canonical_work_stats = store
        .stats_scoped(&["work".into(), "work".into()], &reordered_allowed_work)
        .expect("canonical work stats");
    assert_eq!(canonical_work_stats.documents, 1);
    assert_eq!(canonical_work_stats.sync_runs.len(), 2);
    assert_eq!(stats_computations(&store), 1);

    let allowed_drive = HashSet::from([("work-drive".to_string(), "work".to_string())]);
    let drive_stats = store
        .stats_scoped(&["work".into()], &allowed_drive)
        .expect("work drive stats");
    assert_eq!(drive_stats.sync_runs.len(), 1);
    assert_eq!(drive_stats.sync_runs[0].source, "work-drive");
    assert_eq!(stats_computations(&store), 2);

    let allowed_chat = HashSet::from([("work-chat".to_string(), "work".to_string())]);
    let chat_stats = store
        .stats_scoped(&["work".into()], &allowed_chat)
        .expect("work chat stats");
    assert_eq!(chat_stats.sync_runs.len(), 1);
    assert_eq!(chat_stats.sync_runs[0].source, "work-chat");
    assert_eq!(stats_computations(&store), 3);

    let allowed_personal = HashSet::from([("personal-notes".to_string(), "personal".to_string())]);
    let personal_stats = store
        .stats_scoped(&["personal".into()], &allowed_personal)
        .expect("personal stats");
    assert_eq!(personal_stats.documents, 1);
    assert_eq!(personal_stats.sources[0].project, "personal");
    assert_eq!(personal_stats.sync_runs[0].source, "personal-notes");
    assert_eq!(stats_computations(&store), 4);
}

#[test]
fn status_stats_snapshot_stays_consistent_when_database_revision_moves() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("store");
    let mut stats_connection = store.stats_connection.lock().expect("stats connection");

    let result = cached_stats_snapshot(&mut stats_connection, StatsCacheKey::Owner, |connection| {
        let snapshot = Store::read_stats_from_connection(connection)?;
        let external = Connection::open(&path)?;
        external.execute(
            "INSERT INTO documents(
                       id,source,source_id,title,uri,content_hash,updated_at,project,
                       acl_json,metadata_json,content
                     ) VALUES('moving-doc','external','moving-id','title',NULL,'hash',
                              '2026-10-03T00:00:00Z','external-project','[]','{}','fixture')",
            [],
        )?;
        Ok(snapshot)
    });
    // The read transaction is a snapshot taken before the external commit,
    // so the result is consistent and is cached under that snapshot's version.
    let snapshot = result.expect("a commit during collection does not fail the read");
    assert_eq!(snapshot.documents, 0);
    assert_eq!(stats_connection.cached_stats.len(), 1);
    drop(stats_connection);

    let refreshed = store.stats().expect("stats after moving revision");
    assert_eq!(refreshed.documents, 1);
    assert_eq!(stats_computations(&store), 2);
}

#[test]
fn concurrent_cold_status_stats_calls_share_one_snapshot() {
    const CALLERS: usize = 12;
    let directory = tempdir().expect("temporary directory");
    let store =
        std::sync::Arc::new(Store::open(&directory.path().join("store.sqlite3")).expect("store"));
    let held_stats_connection = store.stats_connection.lock().expect("stats connection");
    let start = std::sync::Arc::new(std::sync::Barrier::new(CALLERS));
    let (ready_sender, ready_receiver) = std::sync::mpsc::channel();
    let callers = (0..CALLERS)
        .map(|_| {
            let store = store.clone();
            let start = start.clone();
            let ready_sender = ready_sender.clone();
            std::thread::spawn(move || {
                start.wait();
                ready_sender.send(()).expect("report stats attempt");
                store.stats().expect("concurrent stats")
            })
        })
        .collect::<Vec<_>>();
    drop(ready_sender);
    for _ in 0..CALLERS {
        ready_receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("all callers reached the cold stats request");
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    drop(held_stats_connection);

    for caller in callers {
        assert_eq!(caller.join().expect("stats caller joined").documents, 0);
    }
    assert_eq!(stats_computations(&store), 1);
    assert_eq!(cached_stats_count(&store), 1);
}

#[test]
fn status_stats_cache_has_a_fixed_capacity() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let allowed = HashSet::new();

    for index in 0..(MAX_STATUS_STATS_CACHE_ENTRIES + 8) {
        store
            .stats_scoped(&[format!("scope-{index}")], &allowed)
            .expect("scoped stats");
    }

    assert_eq!(cached_stats_count(&store), MAX_STATUS_STATS_CACHE_ENTRIES);
    assert_eq!(
        stats_computations(&store),
        MAX_STATUS_STATS_CACHE_ENTRIES + 8
    );
}

#[test]
fn scoped_stats_count_only_acl_visible_documents() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let mut work = document("work", "work content");
    work.acl = vec!["work".into()];
    let mut personal = document("personal", "personal content");
    personal.acl = vec!["personal".into()];
    let public = document("public", "public content");
    for item in [&work, &personal, &public] {
        store
            .upsert(item, &[(item.content.clone(), vec![1.0])])
            .expect("insert document");
    }
    let mut chunked = document("chunked", "chunked content");
    chunked.acl = vec!["work".into()];
    store
        .upsert(
            &chunked,
            &[
                ("first chunk".into(), vec![1.0]),
                ("second chunk".into(), vec![1.0]),
            ],
        )
        .expect("insert multi-chunk document");
    {
        let connection = store.connection.lock().expect("store lock");
        for (source_id, acl_json) in [
            ("malformed", "not-json"),
            ("mixed", "[\"work\",1]"),
            ("object", "{\"label\":\"work\"}"),
        ] {
            connection
                .execute(
                    "INSERT INTO documents(
                           id,source,source_id,title,uri,content_hash,updated_at,project,
                           acl_json,metadata_json,content
                         ) VALUES(?1,'test',?2,?2,NULL,'hash','2026-01-04T00:00:00Z',
                                  'demo',?3,'{}','')",
                    rusqlite::params![stable_id("test", source_id), source_id, acl_json],
                )
                .expect("insert malformed ACL fixture");
        }
    }

    let stats = store
        .stats_scoped(&["work".into()], &HashSet::new())
        .expect("scoped stats");
    assert_eq!(stats.documents, 3);
    assert_eq!(stats.chunks, 4);
    assert_eq!(stats.sources.len(), 1);
    assert_eq!(stats.sources[0].documents, 3);
    assert_eq!(stats.sources[0].chunks, 4);
    assert_eq!(stats.sources[0].project, "demo");
}

#[test]
fn scoped_stats_surface_runs_for_allowed_configured_sources_without_documents() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let failed = store
        .begin_sync("work-drive", "work", 100, 2_048, 30)
        .expect("begin failed sync");
    store
        .finish_sync(&failed, SyncRunStatus::Failed, None, None, None)
        .expect("finish failed sync");
    let running = store
        .begin_sync("personal-notes", "personal", 50, 1_024, 60)
        .expect("begin running sync");

    let allowed = HashSet::from([("work-drive".to_string(), "work".to_string())]);
    let stats = store
        .stats_scoped(&["work".into()], &allowed)
        .expect("scoped stats");
    assert_eq!(stats.documents, 0, "evidence counts stay document-derived");
    assert!(stats.sources.is_empty());
    assert_eq!(stats.sync_runs.len(), 1);
    let run = &stats.sync_runs[0];
    assert_eq!(run.source, "work-drive");
    assert_eq!(run.project, "work");
    assert_eq!(run.status, "failed");
    assert!(run.completed_at.is_some());
    assert_eq!(run.budget_documents, 100);

    store
        .finish_sync(&running, SyncRunStatus::Cancelled, None, None, None)
        .expect("finish running sync");
}

#[test]
fn query_cache_tracks_hits_ttl_bounds_and_opt_out() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.cache_query("one", "first", 1).expect("cache first");
    assert_eq!(
        store.cached_query("one", 60).expect("read first"),
        Some("first".into())
    );
    store.cache_query("two", "second", 1).expect("cache second");
    assert_eq!(store.cached_query("one", 60).expect("pruned first"), None);
    assert_eq!(
        store.cached_query("two", 60).expect("read second"),
        Some("second".into())
    );
    assert_eq!(store.cached_query("two", 0).expect("zero ttl"), None);
    store
        .cache_query("disabled", "ignored", 0)
        .expect("disabled cache");
    assert_eq!(
        store
            .cached_query("disabled", 60)
            .expect("disabled cache read"),
        None
    );
    let stats = store.stats().expect("cache stats");
    assert_eq!(stats.query_cache_entries, 1);
    assert_eq!(stats.query_cache_hits, 1);
}

#[test]
fn malformed_query_cache_timestamps_are_evicted_as_misses() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let connection = store.connection.lock().expect("store lock");
    connection
        .execute(
            "INSERT INTO query_cache(cache_key,response_json,created_at,last_used_at,hits)
                 VALUES(?1,?2,?3,?3,0)",
            params!["malformed-time", "{}", "not-a-timestamp"],
        )
        .expect("malformed cache row");
    drop(connection);

    assert_eq!(
        store
            .cached_query("malformed-time", 3600)
            .expect("cache miss"),
        None
    );
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM query_cache WHERE cache_key=?1",
            ["malformed-time"],
            |row| row.get(0),
        )
        .expect("cache count");
    assert_eq!(count, 0);
}

#[test]
fn lexical_search_prioritizes_meaningful_multi_term_matches_over_stopwords() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(
            &document(
                "relevant",
                "Cortana ingestion uses bounded validation before a sync is enabled.",
            ),
            &[(
                "Cortana ingestion uses bounded validation before a sync is enabled.".into(),
                vec![1.0],
            )],
        )
        .expect("relevant document");
    store
        .upsert(
            &document(
                "distractor",
                "The analysis should be thoughtful and run only safe probes.",
            ),
            &[(
                "The analysis should be thoughtful and run only safe probes.".into(),
                vec![1.0],
            )],
        )
        .expect("distractor document");

    let ids = store
        .lexical_ids(
            "How should Cortana ingestion be run safely?",
            Some("demo"),
            None,
            10,
        )
        .expect("lexical search");
    assert_eq!(ids[0], format!("{}:0", stable_id("test", "relevant")));
}

#[test]
fn tenant_quotas_bound_new_documents_and_bytes_in_data_planes() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .meta_set("tenant.max_documents", "2")
        .expect("document quota");
    store
        .meta_set("tenant.storage_quota_bytes", "40")
        .expect("storage quota");

    assert!(store.upsert(&document("q1", "aaaa"), &[]).expect("first"));
    assert!(store.upsert(&document("q2", "bbbb"), &[]).expect("second"));
    // Document quota blocks the third new document.
    assert!(
        store.upsert(&document("q3", "cccc"), &[]).is_err(),
        "document quota must refuse a third new document"
    );
    // Updates of existing documents stay allowed.
    assert!(
        store
            .upsert(&document("q1", "updated"), &[])
            .expect("update")
    );

    // Storage quota accounts bytes incrementally; a document too large is
    // refused outright.
    assert!(store.upsert(&document("q3", "cccc"), &[]).is_err());
    let oversized = document("q3", &"x".repeat(64));
    assert!(
        store.upsert(&oversized, &[]).is_err(),
        "storage quota must refuse growth beyond the bound"
    );
}

#[test]
fn local_stores_without_tenant_markers_have_no_quotas() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..5 {
        assert!(
            store
                .upsert(&document(&format!("doc-{index}"), &"x".repeat(1000)), &[])
                .expect("upsert")
        );
    }
}

#[test]
fn reconcile_releases_tenant_byte_accounting() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.meta_set("tenant.max_documents", "10").expect("quota");
    store
        .meta_set("tenant.storage_quota_bytes", "10000")
        .expect("quota");
    assert!(
        store
            .upsert(&document("gone", &"x".repeat(500)), &[])
            .expect("upsert")
    );
    let used_before: u64 = store
        .meta_get("tenant.bytes_used")
        .expect("bytes meta")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    assert_eq!(used_before, 500);
    store.reconcile("test", "demo", &[]).expect("reconcile");
    let used_after: u64 = store
        .meta_get("tenant.bytes_used")
        .expect("bytes meta")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    assert_eq!(used_after, 0, "deletion must release accounted bytes");
}

#[test]
fn migration_ledger_is_idempotent_and_enforces_the_maintenance_gate() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");

    assert!(!store.migration_applied("001-ids").expect("check"));
    assert!(
        store
            .record_migration("001-ids", false, true)
            .expect("record")
    );
    assert!(
        !store
            .record_migration("001-ids", false, true)
            .expect("re-record"),
        "recording is idempotent per id"
    );

    // A maintenance-gated migration is refused until the gate is held.
    assert!(store.record_migration("002-big", true, false).is_err());
    store
        .acquire_maintenance_gate("index rebuild")
        .expect("acquire");
    assert!(
        store.acquire_maintenance_gate("again").is_err(),
        "gate is exclusive"
    );
    assert!(
        store
            .record_migration("002-big", true, false)
            .expect("record")
    );
    store.release_maintenance_gate().expect("release");
    assert!(
        store.release_maintenance_gate().is_err(),
        "release is one-shot"
    );

    let ledger = store.list_migrations().expect("list");
    assert_eq!(ledger.len(), 2);
    assert_eq!(ledger[0]["id"], serde_json::json!("002-big"));
    assert_eq!(ledger[1]["reversible"], serde_json::json!(true));
}

#[test]
fn audit_is_bounded_and_records_metadata_only() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..3 {
        assert!(
            store
                .record_audit(
                    "agent",
                    "search",
                    Some("demo"),
                    Some("notes"),
                    "ok",
                    Some(index),
                    index as u64,
                    2,
                )
                .expect("record audit")
        );
    }

    let events = store.audit_events(500).expect("audit events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].result_count, Some(2));
    assert_eq!(events[1].result_count, Some(1));
    assert_eq!(events[0].principal, "agent");
    assert_eq!(events[0].project.as_deref(), Some("demo"));

    // Interactive API reads are newest-first and capped at 500, while an
    // operator export preserves the retained window in chronological order.
    let export = store
        .audit_events_for_export(2)
        .expect("audit export events");
    assert_eq!(export.len(), 2);
    assert_eq!(export[0].result_count, Some(1));
    assert_eq!(export[1].result_count, Some(2));

    assert!(
        !store
            .record_audit("agent", "answer", None, None, "ok", None, 0, 0)
            .expect("disabled audit")
    );
    assert_eq!(store.audit_events(500).expect("unchanged audit").len(), 2);
}

#[test]
fn acl_backfill_is_explicit_bounded_and_invalidates_query_revision_once() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let work = document("work", "work document");
    let mut personal = document("personal", "personal document");
    personal.project = "personal".into();
    store
        .upsert(&work, &[("work document".into(), vec![1.0])])
        .expect("work document");
    store
        .upsert(&personal, &[("personal document".into(), vec![1.0])])
        .expect("personal document");
    let revision = store.corpus_revision().expect("revision");
    assert_eq!(store.public_acl_summary().expect("summary").len(), 2);

    assert_eq!(
        store
            .backfill_project_acls(&[("demo".into(), vec!["work".into()])])
            .expect("backfill"),
        1
    );
    assert_eq!(
        store.corpus_revision().expect("backfill revision"),
        revision + 1
    );
    let scoped = store
        .lexical_ids_scoped(
            "work document",
            Some("demo"),
            None,
            10,
            &["personal".into()],
        )
        .expect("scoped chunks");
    assert!(scoped.is_empty());
    assert_eq!(
        store
            .backfill_project_acls(&[("demo".into(), vec!["work".into()])])
            .expect("idempotent backfill"),
        0
    );
    assert_eq!(
        store.corpus_revision().expect("stable revision"),
        revision + 1
    );
}

#[test]
fn sync_runs_persist_latest_source_outcome_and_budgets() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let interrupted = store
        .begin_sync("work-code", "work", 100, 2_048, 30)
        .expect("begin interrupted sync");
    let running = store.stats().expect("running stats");
    assert_eq!(running.sync_runs.len(), 1);
    assert_eq!(running.sync_runs[0].status, "running");
    assert!(running.sync_runs[0].completed_at.is_none());

    store
        .finish_sync(
            &interrupted,
            SyncRunStatus::BudgetExceeded,
            None,
            None,
            None,
        )
        .expect("finish interrupted sync");
    let completed = store
        .begin_sync("work-code", "work", 200, 4_096, 60)
        .expect("begin completed sync");
    store
        .finish_sync(
            &completed,
            SyncRunStatus::Succeeded,
            Some(12),
            Some(1_024),
            Some(2),
        )
        .expect("finish completed sync");

    let latest = store.stats().expect("latest stats");
    assert_eq!(latest.sync_runs.len(), 1);
    let run = &latest.sync_runs[0];
    assert_eq!(run.status, "succeeded");
    assert_eq!(run.documents, Some(12));
    assert_eq!(run.bytes, Some(1_024));
    assert_eq!(run.deleted, Some(2));
    assert_eq!(run.budget_documents, 200);
    assert_eq!(run.budget_bytes, 4_096);
    assert_eq!(run.budget_seconds, 60);
    assert!(run.completed_at.is_some());
}

#[test]
fn sync_runs_and_audit_events_store_secret_scan_counts_only() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    store.configure_audit_limit(10);
    let run = store
        .begin_sync("work-code", "work", 100, 10_000, 60)
        .expect("begin sync");

    store
        .record_sync_secret_scan(&run, 2, 1)
        .expect("record scan counts");
    store
        .record_secret_scan_audit(2, 1)
        .expect("record count-only audit events");

    let stats = store.stats().expect("sync stats");
    assert_eq!(stats.sync_runs[0].secret_documents_redacted, 2);
    assert_eq!(stats.sync_runs[0].secret_documents_skipped, 1);
    let events = store.audit_events(10).expect("scan audit events");
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| {
        event.action == "ingestion.secret_scan" && event.project.is_none() && event.source.is_none()
    }));
    assert!(
        events
            .iter()
            .any(|event| { event.outcome == "redacted" && event.result_count == Some(2) })
    );
    assert!(
        events
            .iter()
            .any(|event| { event.outcome == "skipped" && event.result_count == Some(1) })
    );
}

#[test]
fn sync_run_progress_is_visible_while_running_and_finishes_with_totals() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let run = store
        .begin_sync("work-drive", "work", 100, 10_000, 60)
        .expect("begin sync");

    store
        .update_sync_progress(&run, 7, 1_024)
        .expect("record progress");
    let running = store.stats().expect("running stats");
    let running_run = &running.sync_runs[0];
    assert_eq!(running_run.status, "running");
    assert_eq!(running_run.progress_documents, 7);
    assert_eq!(running_run.progress_bytes, 1_024);
    assert!(running_run.progress_updated_at.is_some());

    store
        .finish_sync(
            &run,
            SyncRunStatus::Succeeded,
            Some(9),
            Some(2_048),
            Some(0),
        )
        .expect("finish sync");
    let finished = store.stats().expect("finished stats");
    let finished_run = &finished.sync_runs[0];
    assert_eq!(finished_run.status, "succeeded");
    assert_eq!(finished_run.documents, Some(9));
    assert_eq!(finished_run.bytes, Some(2_048));
    assert_eq!(finished_run.progress_documents, 9);
    assert_eq!(finished_run.progress_bytes, 2_048);
    assert!(finished_run.completed_at.is_some());
}

#[test]
fn old_sync_run_schema_is_upgraded_with_progress_columns() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let connection = Connection::open(&path).expect("legacy database");
    connection
        .execute_batch(
            "CREATE TABLE sync_runs(
                   id TEXT PRIMARY KEY, source TEXT NOT NULL, project TEXT NOT NULL,
                   status TEXT NOT NULL, started_at TEXT NOT NULL, completed_at TEXT,
                   documents INTEGER, bytes INTEGER, deleted INTEGER,
                   budget_documents INTEGER NOT NULL, budget_bytes INTEGER NOT NULL,
                   budget_seconds INTEGER NOT NULL
                 );",
        )
        .expect("legacy sync_runs schema");
    drop(connection);

    let store = Store::open(&path).expect("upgrade legacy database");
    let run = store
        .begin_sync("work-notes", "work", 10, 1_024, 60)
        .expect("begin upgraded sync");
    store
        .update_sync_progress(&run, 2, 128)
        .expect("record upgraded progress");
    let stats = store.stats().expect("upgraded stats");
    assert_eq!(stats.sync_runs[0].progress_documents, 2);
    assert_eq!(stats.sync_runs[0].progress_bytes, 128);
}

#[test]
fn old_sync_conflict_schema_is_upgraded_with_remote_tombstone_flag() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let connection = Connection::open(&path).expect("legacy database");
    connection
        .execute_batch(
            "CREATE TABLE sync_conflicts(
                   conflict_id INTEGER PRIMARY KEY AUTOINCREMENT,
                   object_kind TEXT NOT NULL,
                   object_id TEXT NOT NULL,
                   local_revision INTEGER NOT NULL,
                   remote_revision INTEGER NOT NULL,
                   local_origin TEXT NOT NULL,
                   remote_origin TEXT NOT NULL,
                   resolution TEXT NOT NULL,
                   payload_json TEXT NOT NULL,
                   created_at TEXT NOT NULL,
                   resolved_at TEXT
                 );
                 INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,
                   local_origin,remote_origin,resolution,payload_json,created_at)
                 VALUES('document','legacy',1,2,'local','remote','pending','{}','2026-01-01T00:00:00Z');
                 CREATE TABLE sync_watermarks(
                   peer_device TEXT PRIMARY KEY,
                   imported_watermark INTEGER NOT NULL DEFAULT 0,
                   acked_watermark INTEGER NOT NULL DEFAULT 0,
                   updated_at TEXT NOT NULL
                 );
                 INSERT INTO sync_watermarks(peer_device,imported_watermark,acked_watermark,updated_at)
                 VALUES('legacy-peer',7,3,'2026-01-01T00:00:00Z');",
        )
        .expect("legacy sync_conflicts schema");
    drop(connection);

    let store = Store::open(&path).expect("upgrade legacy database");
    let connection = store.connection.lock().expect("store lock");
    let remote_tombstone: i64 = connection
        .query_row(
            "SELECT remote_tombstone FROM sync_conflicts WHERE object_id='legacy'",
            [],
            |row| row.get(0),
        )
        .expect("migrated tombstone flag");
    assert_eq!(remote_tombstone, 0, "existing payload conflicts stay edits");
    let local_payload: Option<String> = connection
        .query_row(
            "SELECT local_payload_json FROM sync_conflicts WHERE object_id='legacy'",
            [],
            |row| row.get(0),
        )
        .expect("migrated local payload");
    assert!(
        local_payload.is_none(),
        "legacy conflicts have no local snapshot"
    );
    let remote_event: (Option<String>, Option<i64>, Option<String>, Option<String>) = connection
        .query_row(
            "SELECT remote_peer_device, remote_journal_id, remote_fingerprint, remote_changed_at
                     FROM sync_conflicts WHERE object_id='legacy'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("migrated remote event identity");
    assert_eq!(remote_event, (None, None, None, None));
    let legacy_watermark: i64 = connection
        .query_row(
            "SELECT legacy_imported_watermark FROM sync_watermarks WHERE peer_device='legacy-peer'",
            [],
            |row| row.get(0),
        )
        .expect("migrated legacy watermark");
    assert_eq!(
        legacy_watermark, 7,
        "old acknowledgements remain replay fences"
    );
}

#[test]
fn sync_run_history_is_bounded_per_source() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for _ in 0..(SYNC_RUNS_PER_SOURCE + 5) {
        let run = store
            .begin_sync("source", "project", 10, 1_024, 30)
            .expect("begin sync");
        store
            .finish_sync(&run, SyncRunStatus::Succeeded, Some(1), Some(10), Some(0))
            .expect("finish sync");
    }
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sync_runs WHERE source='source' AND project='project'",
            [],
            |row| row.get(0),
        )
        .expect("history count");
    assert_eq!(count, i64::try_from(SYNC_RUNS_PER_SOURCE).unwrap());
}

#[test]
fn sync_run_recovery_cancels_orphaned_running_runs() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .begin_sync("work-code", "work", 100, 2_048, 30)
        .expect("begin first run");
    store
        .begin_sync("personal", "home", 50, 1_024, 60)
        .expect("begin second run");

    assert_eq!(
        store.recover_interrupted_syncs().expect("recover runs"),
        2,
        "every orphaned running run is recovered"
    );
    assert_eq!(
        store.recover_interrupted_syncs().expect("recover again"),
        0,
        "recovery is idempotent"
    );

    let connection = store.connection.lock().expect("store lock");
    let rows = {
        let mut statement = connection
            .prepare(
                "SELECT source,status,completed_at,documents,bytes,deleted,
                            budget_documents,budget_bytes,budget_seconds
                     FROM sync_runs ORDER BY started_at",
            )
            .expect("prepare sync runs");
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })
            .expect("query sync runs")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect sync runs")
    };
    drop(connection);

    let budgets: Vec<(String, (i64, i64, i64))> = vec![
        ("work-code".into(), (100, 2_048, 30)),
        ("personal".into(), (50, 1_024, 60)),
    ];
    assert_eq!(rows.len(), budgets.len());
    for (
        source,
        status,
        completed_at,
        documents,
        bytes,
        deleted,
        budget_documents,
        budget_bytes,
        budget_seconds,
    ) in rows
    {
        assert_eq!(status, "cancelled");
        assert!(
            completed_at.is_some(),
            "recovered run records a completion timestamp"
        );
        assert_eq!(documents, None, "outcome counters stay untouched");
        assert_eq!(bytes, None, "outcome counters stay untouched");
        assert_eq!(deleted, None, "outcome counters stay untouched");
        assert_eq!(
            (budget_documents, budget_bytes, budget_seconds),
            budgets
                .iter()
                .find(|(expected, _)| expected == &source)
                .expect("matching budget")
                .1,
            "configured budgets survive recovery"
        );
    }
}

#[test]
fn sync_run_recovery_preserves_completed_outcomes() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let completed = store
        .begin_sync("work-code", "work", 200, 4_096, 60)
        .expect("begin completed run");
    store
        .finish_sync(
            &completed,
            SyncRunStatus::Succeeded,
            Some(12),
            Some(1_024),
            Some(2),
        )
        .expect("finish completed run");
    let interrupted = store
        .begin_sync("work-code", "work", 100, 2_048, 30)
        .expect("begin interrupted run");

    let completed_at_before: String = {
        let connection = store.connection.lock().expect("store lock");
        connection
            .query_row(
                "SELECT completed_at FROM sync_runs WHERE id=?1",
                [&completed],
                |row| row.get(0),
            )
            .expect("completed run timestamp")
    };

    assert_eq!(store.recover_interrupted_syncs().expect("recover runs"), 1);

    let (status, completed_at, documents, bytes, deleted): (
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = {
        let connection = store.connection.lock().expect("store lock");
        connection
            .query_row(
                "SELECT status,completed_at,documents,bytes,deleted FROM sync_runs WHERE id=?1",
                [&completed],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("completed run row")
    };
    assert_eq!(status, "succeeded");
    assert_eq!(
        completed_at.as_deref(),
        Some(completed_at_before.as_str()),
        "completed runs are not rewritten by recovery"
    );
    assert_eq!(
        (documents, bytes, deleted),
        (Some(12), Some(1_024), Some(2)),
        "completed outcomes survive recovery"
    );

    let (status, completed_at): (String, Option<String>) = {
        let connection = store.connection.lock().expect("store lock");
        connection
            .query_row(
                "SELECT status,completed_at FROM sync_runs WHERE id=?1",
                [&interrupted],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("interrupted run row")
    };
    assert_eq!(status, "cancelled");
    assert!(completed_at.is_some());
    assert!(
        store
            .finish_sync(&interrupted, SyncRunStatus::Succeeded, None, None, None)
            .is_err(),
        "a recovered run cannot be completed again"
    );
}

#[test]
fn sync_run_recovery_is_metadata_only_and_preserves_retention() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(
            &document("kept", "kept"),
            &[("kept".into(), vec![1.0, 0.0])],
        )
        .expect("insert document");
    let documents_before = store.stats().expect("stats before").documents;

    let mut recovered = 0;
    for _ in 0..5 {
        store
            .begin_sync("source", "project", 10, 1_024, 30)
            .expect("begin sync");
        recovered += 1;
    }
    assert_eq!(
        store.recover_interrupted_syncs().expect("recover runs"),
        recovered
    );

    let after_recovery = store.stats().expect("stats after");
    assert_eq!(
        after_recovery.documents, documents_before,
        "recovery never touches document data"
    );
    assert_eq!(after_recovery.sync_runs.len(), 1);
    assert_eq!(after_recovery.sync_runs[0].status, "cancelled");
    assert!(after_recovery.sync_runs[0].completed_at.is_some());

    for _ in 0..(SYNC_RUNS_PER_SOURCE + 5) {
        let run = store
            .begin_sync("source", "project", 10, 1_024, 30)
            .expect("begin sync");
        store
            .finish_sync(&run, SyncRunStatus::Succeeded, Some(1), Some(10), Some(0))
            .expect("finish sync");
    }
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sync_runs WHERE source='source' AND project='project'",
            [],
            |row| row.get(0),
        )
        .expect("history count");
    assert_eq!(
        count,
        i64::try_from(SYNC_RUNS_PER_SOURCE).unwrap(),
        "recovered runs still count toward the per-source retention bound"
    );
}

#[test]
fn semantic_candidates_load_only_requested_chunks() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(
            &document("near", "nearest"),
            &[("nearest".into(), vec![1.0, 0.0])],
        )
        .expect("insert nearest");
    store
        .upsert(
            &document("far", "farthest"),
            &[("farthest".into(), vec![0.0, 1.0])],
        )
        .expect("insert farthest");

    let candidates = store
        .semantic_ids(&[1.0, 0.0], Some("demo"), Some("test"), 1)
        .expect("semantic candidates");
    assert_eq!(candidates.len(), 1);
    assert!((candidates[0].1 - 1.0).abs() < f32::EPSILON);
    let chunks = store
        .chunks_by_ids(&[candidates[0].0.clone()])
        .expect("candidate chunks");
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].source_id, "near");
    assert!(
        store
            .chunks_by_ids(&[])
            .expect("empty candidates")
            .is_empty()
    );
}

#[test]
fn embedding_cache_tracks_reuse_by_fingerprint_and_content() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .cache_embedding("model-a", "same text", &[0.25, 0.75])
        .expect("cache embedding");

    assert_eq!(
        store
            .cached_embedding("model-a", "same text")
            .expect("cache read"),
        Some(vec![0.25, 0.75])
    );
    assert_eq!(
        store
            .cached_embedding("model-b", "same text")
            .expect("other model"),
        None
    );
    let stats = store.stats().expect("stats");
    assert_eq!(stats.embedding_cache_entries, 1);
    assert_eq!(stats.embedding_cache_hits, 1);
}

#[test]
fn stale_corrupt_snapshot_does_not_delete_a_repaired_embedding() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    store.cache_embedding("model", "text", &[1.0]).unwrap();
    let corrupt = vec![1_u8];
    let other = Connection::open(&path).unwrap();
    other
        .execute("UPDATE embedding_cache SET embedding_blob=?1", [&corrupt])
        .unwrap();
    let old_json = "[]";
    other
        .execute(
            "UPDATE embedding_cache SET embedding_blob=?1",
            [encode_embedding(&[2.0])],
        )
        .unwrap();
    let connection = store.connection.lock().unwrap();
    assert_eq!(
        evict_embedding_if_unchanged(
            &connection,
            "model",
            &hex_digest(b"text"),
            Some(&corrupt),
            old_json
        )
        .unwrap(),
        Some(0)
    );
    drop(connection);
    assert_eq!(
        store.cached_embedding("model", "text").unwrap(),
        Some(vec![2.0])
    );
}

#[test]
fn stale_wrong_dimension_snapshot_does_not_delete_a_concurrent_repair() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    store.cache_embedding("model", "text", &[1.0]).unwrap();
    let stale_blob = encode_embedding(&[1.0]);
    let other = Connection::open(&path).unwrap();
    other
        .execute(
            "UPDATE embedding_cache SET embedding_blob=?1",
            [encode_embedding(&[2.0, 3.0])],
        )
        .unwrap();

    let connection = store.connection.lock().unwrap();
    assert_eq!(
        evict_embedding_if_unchanged(
            &connection,
            "model",
            &hex_digest(b"text"),
            Some(&stale_blob),
            "[]"
        )
        .unwrap(),
        Some(0)
    );
    drop(connection);
    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "text", Some(2))
            .unwrap(),
        Some(vec![2.0, 3.0])
    );
}

#[test]
fn dimension_aware_cache_read_evicts_a_finite_wrong_length_vector() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    store.cache_embedding("model", "text", &[1.0]).unwrap();

    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "text", Some(2))
            .unwrap(),
        None
    );
    assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
}

#[test]
fn dimension_aware_batch_cache_write_preserves_a_concurrent_valid_repair() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    store.cache_embedding("model", "text", &[1.0]).unwrap();
    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "text", Some(2))
            .unwrap(),
        None
    );
    store.cache_embedding("model", "text", &[2.0, 3.0]).unwrap();

    let selected = store
        .cache_embeddings_if_available_with_dimension("model", &[("text", &[8.0, 9.0])], Some(2))
        .unwrap()
        .unwrap();
    assert_eq!(selected, vec![vec![2.0, 3.0]]);
    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "text", Some(2))
            .unwrap(),
        Some(vec![2.0, 3.0])
    );
}

#[test]
fn dimension_aware_batch_cache_write_validates_every_vector_before_writing() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();

    let error = store
        .cache_embeddings_if_available_with_dimension(
            "model",
            &[("valid", &[1.0, 2.0]), ("invalid", &[3.0])],
            Some(2),
        )
        .expect_err("one malformed vector must reject the entire batch");
    assert!(error.to_string().contains("dimension contract"));
    assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
}

#[test]
fn zero_dimension_is_rejected_without_reading_or_mutating_cache_rows() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    store.cache_embedding("model", "text", &[1.0, 2.0]).unwrap();

    assert!(
        store
            .cached_embedding_with_dimension("model", "text", Some(0))
            .expect_err("zero dimension must fail before reading")
            .to_string()
            .contains("greater than zero")
    );
    assert!(
        store
            .cache_embeddings_if_available_with_dimension("model", &[], Some(0))
            .expect_err("zero dimension must fail for an empty batch")
            .to_string()
            .contains("greater than zero")
    );
    assert_eq!(
        store.cached_embedding("model", "text").unwrap(),
        Some(vec![1.0, 2.0])
    );
}

#[test]
fn busy_dimension_aware_batch_write_is_atomic_and_can_retry() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    let blocker = Connection::open(&path).unwrap();
    blocker
        .execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")
        .unwrap();

    assert_eq!(
        store
            .cache_embeddings_if_available_with_dimension(
                "model",
                &[("first", &[1.0, 2.0]), ("second", &[3.0, 4.0])],
                Some(2),
            )
            .unwrap(),
        None
    );
    assert_eq!(store.stats().unwrap().embedding_cache_entries, 0);
    blocker.execute_batch("ROLLBACK").unwrap();

    assert_eq!(
        store
            .cache_embeddings_if_available_with_dimension(
                "model",
                &[("first", &[1.0, 2.0]), ("second", &[3.0, 4.0])],
                Some(2),
            )
            .unwrap(),
        Some(vec![vec![1.0, 2.0], vec![3.0, 4.0]])
    );
    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "first", Some(2))
            .unwrap(),
        Some(vec![1.0, 2.0])
    );
    assert_eq!(
        store
            .cached_embedding_with_dimension("model", "second", Some(2))
            .unwrap(),
        Some(vec![3.0, 4.0])
    );
}

#[test]
fn busy_cache_eviction_degrades_to_a_miss() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    store.cache_embedding("model", "text", &[1.0]).unwrap();
    let other = Connection::open(&path).unwrap();
    other
        .execute("UPDATE embedding_cache SET embedding_blob=?1", [vec![1_u8]])
        .unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(store.cached_embedding("model", "text").unwrap(), None);
    other.execute_batch("ROLLBACK").unwrap();
    store.cache_embedding("model", "text", &[2.0]).unwrap();
    assert_eq!(
        store.cached_embedding("model", "text").unwrap(),
        Some(vec![2.0])
    );
}

#[test]
fn fingerprint_mismatch_explains_the_required_generation_change() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("model-a:16")
        .expect("initial fingerprint");

    let error = store
        .ensure_fingerprint("model-b:32")
        .expect_err("mismatched generation must fail closed");
    let message = error.to_string();
    assert!(message.contains("model-a:16"));
    assert!(message.contains("model-b:32"));
    assert!(message.contains("rebuild into a new generation"));
}

#[test]
fn managed_generation_initializes_an_empty_index_and_preserves_a_matching_generation() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).unwrap();
    let preview = probe_database_integrity_with_generation(&path, Some(2), "managed-model:2");
    assert_eq!(
        preview.embedding_generation,
        DoctorGenerationState::Unrecorded
    );
    assert!(preview.unrecorded_generation_is_empty);
    assert_eq!(store.stats().unwrap().embedding_fingerprint, None);
    store.ensure_managed_fingerprint("managed-model:2").unwrap();
    store
        .upsert(
            &document("entry", "synthetic note"),
            &[("synthetic note".into(), vec![0.25, 0.75])],
        )
        .unwrap();
    store.ensure_managed_fingerprint("managed-model:2").unwrap();
    assert!(store.ensure_managed_fingerprint("other-model:2").is_err());
    let stats = store.stats().unwrap();
    assert_eq!(
        stats.embedding_fingerprint.as_deref(),
        Some("managed-model:2")
    );
    assert_eq!(stats.documents, 1);
}

#[test]
fn managed_generation_refuses_unrecorded_legacy_data_without_changing_it() {
    for scenario in ["document", "vectors", "embedding_cache", "query_cache"] {
        let directory = tempdir().unwrap();
        let path = directory.path().join("store.sqlite3");
        let store = Store::open(&path).unwrap();
        match scenario {
            "document" => {
                store
                    .upsert(&document("entry", "synthetic legacy note"), &[])
                    .unwrap();
            }
            "vectors" => {
                store
                    .upsert(
                        &document("entry", "synthetic legacy note"),
                        &[("synthetic legacy note".into(), vec![0.25, 0.75])],
                    )
                    .unwrap();
            }
            "embedding_cache" => {
                store
                    .cache_embedding("legacy", "synthetic note", &[0.25, 0.75])
                    .unwrap();
            }
            "query_cache" => {
                store
                    .cache_query("legacy", "{\"synthetic\":true}", 60)
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let before = store.stats().unwrap();
        let preview = probe_database_integrity_with_generation(&path, Some(2), "managed-model:2");
        assert_eq!(
            preview.embedding_generation,
            DoctorGenerationState::Unrecorded
        );
        assert!(!preview.unrecorded_generation_is_empty, "{scenario}");
        let error = store
            .ensure_managed_fingerprint("managed-model:2")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("managed_embedding_generation_adoption_required"),
            "{scenario}: {error}"
        );
        let after = store.stats().unwrap();
        assert_eq!(after.embedding_fingerprint, None);
        assert_eq!(after.documents, before.documents);
        assert_eq!(after.chunks, before.chunks);
        assert_eq!(
            after.embedding_cache_entries,
            before.embedding_cache_entries
        );
        assert_eq!(after.query_cache_entries, before.query_cache_entries);
    }
}

#[test]
fn embedding_generation_migration_updates_meta_and_invalidates_derived_caches() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("legacy-endpoint:model-a:16")
        .expect("initial fingerprint");
    store
        .cache_embedding("legacy-endpoint:model-a:16", "same text", &[0.25, 0.75])
        .expect("cache embedding");
    store
        .cache_query("cached-query", "{\"ok\":true}", 10)
        .expect("cache query");

    store
        .migrate_embedding_fingerprint(
            "legacy-endpoint:model-a:16",
            "openai:http://127.0.0.1:6999/v1:model-a:16",
        )
        .expect("migrate generation");

    let stats = store.stats().expect("stats");
    assert_eq!(
        stats.embedding_fingerprint.as_deref(),
        Some("openai:http://127.0.0.1:6999/v1:model-a:16")
    );
    assert_eq!(stats.embedding_cache_entries, 0);
    assert_eq!(stats.query_cache_entries, 0);
    store
        .ensure_fingerprint("openai:http://127.0.0.1:6999/v1:model-a:16")
        .expect("new generation matches");
}

#[test]
fn embedding_generation_migration_requires_an_exact_current_generation() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("current:model-a:16")
        .expect("initial fingerprint");

    let error = store
        .migrate_embedding_fingerprint("stale:model-a:16", "new:model-a:16")
        .expect_err("stale source generation must fail closed");
    assert!(error.to_string().contains("expected: stale:model-a:16"));
    assert_eq!(
        store
            .stats()
            .expect("stats")
            .embedding_fingerprint
            .as_deref(),
        Some("current:model-a:16")
    );
}

#[test]
fn embedding_rebuild_stages_vectors_and_commits_atomically() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("old:model:2")
        .expect("initial fingerprint");
    store
        .upsert(
            &document("one", "first chunk"),
            &[("first chunk".into(), vec![1.0, 0.0])],
        )
        .expect("insert first");
    store
        .upsert(
            &document("two", "second chunk"),
            &[("second chunk".into(), vec![0.0, 1.0])],
        )
        .expect("insert second");
    store
        .cache_query("cached", "{\"ok\":true}", 10)
        .expect("cache query");

    assert_eq!(
        store
            .begin_embedding_rebuild("old:model:2", "new:model:2")
            .expect("begin rebuild"),
        2
    );
    let page = store
        .embedding_rebuild_chunks(None, 10)
        .expect("read rebuild page");
    assert_eq!(page.len(), 2);
    store
        .stage_embedding_rebuild(&[(page[0].0.clone(), vec![0.5, 0.5])])
        .expect("stage first");
    let incomplete = store
        .commit_embedding_rebuild("old:model:2", "new:model:2")
        .expect_err("incomplete rebuild must not commit");
    assert!(
        incomplete
            .to_string()
            .contains("1 of 2 chunks are not staged")
    );
    assert_eq!(
        store
            .stats()
            .expect("stats after incomplete rebuild")
            .embedding_fingerprint
            .as_deref(),
        Some("old:model:2")
    );
    assert_eq!(
        store.all_chunks(None, None).expect("live chunks")[0].embedding,
        vec![1.0, 0.0]
    );

    store
        .stage_embedding_rebuild(&[(page[1].0.clone(), vec![0.25, 0.75])])
        .expect("stage second");
    assert_eq!(
        store
            .commit_embedding_rebuild("old:model:2", "new:model:2")
            .expect("commit rebuild"),
        2
    );
    let stats = store.stats().expect("final stats");
    assert_eq!(stats.embedding_fingerprint.as_deref(), Some("new:model:2"));
    assert_eq!(stats.query_cache_entries, 0);
    let vectors = store
        .all_chunks(None, None)
        .expect("rebuilt chunks")
        .into_iter()
        .map(|chunk| chunk.embedding)
        .collect::<Vec<_>>();
    assert!(vectors.contains(&vec![0.5, 0.5]));
    assert!(vectors.contains(&vec![0.25, 0.75]));
}

#[test]
fn optional_cache_writes_do_not_block_readers_during_external_writes() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("store");
    store
        .cache_embedding("model", "cached text", &[0.25, 0.75])
        .expect("seed cache");
    let blocker = Connection::open(&path).expect("blocking connection");
    blocker
        .execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")
        .expect("hold writer lock");

    assert_eq!(
        store
            .cached_embedding("model", "cached text")
            .expect("cache read"),
        Some(vec![0.25, 0.75])
    );
    assert!(
        !store
            .cache_embedding_if_available("model", "new text", &[0.5, 0.5])
            .expect("best-effort cache write")
    );

    blocker.execute_batch("ROLLBACK").expect("release lock");
    assert!(
        store
            .cache_embedding_if_available("model", "new text", &[0.5, 0.5])
            .expect("cache write after lock")
    );
}

#[test]
fn stats_uses_a_read_connection_when_the_primary_connection_is_busy() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let _primary_connection_guard = store.connection.lock().expect("store lock");

    let stats = store
        .stats()
        .expect("stats must not wait on the primary mutex");
    assert_eq!(stats.documents, 0);
    assert_eq!(stats.chunks, 0);
}

#[test]
fn probe_uses_a_dedicated_connection_when_the_shared_read_connection_is_busy() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let _read_connection_guard = store.readers.hold_all();

    store
        .probe()
        .expect("control-plane probe must not wait on shared reads");
}

#[test]
fn migrates_legacy_json_embeddings_to_compact_blobs() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .upsert(
            &document("legacy", "legacy content"),
            &[("legacy content".into(), vec![0.25, 0.75])],
        )
        .expect("insert chunk");
    store
        .cache_embedding("model", "legacy content", &[0.25, 0.75])
        .expect("cache embedding");
    drop(store);
    let connection = Connection::open(&path).expect("open raw database");
    if !column_exists(&connection, "chunks", "embedding_json").unwrap() {
        connection
            .execute(
                "ALTER TABLE chunks ADD COLUMN embedding_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .expect("restore the legacy chunk column in the fixture");
    }
    connection
        .execute(
            "UPDATE chunks SET embedding_json='[0.25,0.75]',embedding_blob=NULL",
            [],
        )
        .expect("legacy chunk");
    connection
        .execute(
            "UPDATE embedding_cache
                 SET embedding_json='[0.25,0.75]',embedding_blob=NULL",
            [],
        )
        .expect("legacy cache");
    connection
        .execute(
            "INSERT INTO embedding_cache(
                   fingerprint,content_hash,embedding_json,embedding_blob,hits,
                   created_at,last_used_at
                 ) VALUES('broken-model','broken-hash','{',NULL,0,
                          '2026-10-03T00:00:00Z','2026-10-03T00:00:00Z')",
            [],
        )
        .expect("malformed legacy cache");
    connection
        .execute("DELETE FROM meta WHERE key='embedding_blobs_schema'", [])
        .expect("legacy embedding schema");
    drop(connection);

    let migrated = Store::open(&path).expect("migrate store");
    assert_eq!(
        migrated.all_chunks(None, None).expect("chunks")[0].embedding,
        vec![0.25, 0.75]
    );
    assert_eq!(
        migrated
            .cached_embedding("model", "legacy content")
            .expect("cache"),
        Some(vec![0.25, 0.75])
    );
    assert_eq!(
        migrated
            .cached_embedding("broken-model", "broken content")
            .expect("malformed cache is a miss"),
        None
    );
    migrated
        .cache_embedding("broken-model", "broken content", &[0.5, 0.5])
        .expect("recompute and cache the missing embedding");
    assert_eq!(
        migrated
            .cached_embedding("broken-model", "broken content")
            .expect("recomputed cache"),
        Some(vec![0.5, 0.5])
    );
    let connection = Connection::open(&path).expect("inspect database");
    assert!(!column_exists(&connection, "chunks", "embedding_json").unwrap());
    let blob_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM embedding_cache
                 WHERE embedding_blob IS NOT NULL AND embedding_json='[]'",
            [],
            |row| row.get(0),
        )
        .expect("blob cache count");
    assert_eq!(blob_rows, 2);
    assert_eq!(
        connection
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_blobs_schema'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("embedding schema marker"),
        "1"
    );
    drop(migrated);
    connection
        .execute_batch(
            "ALTER TABLE chunks ADD COLUMN embedding_json TEXT NOT NULL DEFAULT '[]';
             UPDATE chunks SET embedding_json='[0.75,0.25]',embedding_blob=NULL;",
        )
        .expect("simulate a legacy writer after the original migration marker");
    drop(connection);
    let reopened = Store::open(&path).expect("migrate a late legacy vector");
    assert_eq!(
        reopened.all_chunks(None, None).expect("chunks")[0].embedding,
        vec![0.75, 0.25]
    );
}

#[test]
fn migration_keeps_a_concurrent_repair_of_a_legacy_cache_row() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .cache_embedding("model", "text", &[1.0])
        .expect("cache embedding");
    drop(store);

    let mut migrating = Connection::open(&path).expect("migration connection");
    migrating
        .execute(
            "UPDATE embedding_cache SET embedding_blob=NULL,embedding_json='[1.0]'
                 WHERE fingerprint='model'",
            [],
        )
        .expect("make cache legacy");
    migrating
        .execute("DELETE FROM meta WHERE key='embedding_blobs_schema'", [])
        .expect("mark legacy schema");
    let (rowid, stale_json): (i64, String) = migrating
        .query_row(
            "SELECT rowid,embedding_json FROM embedding_cache
                 WHERE fingerprint='model'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read legacy cache snapshot");
    let repairing = Connection::open(&path).expect("repair connection");
    repairing
        .execute(
            "UPDATE embedding_cache SET embedding_json='[2.0]'
                 WHERE rowid=?1 AND embedding_blob IS NULL",
            [rowid],
        )
        .expect("repair before migration write");

    let transaction = migrating.transaction().expect("migration transaction");
    assert_eq!(
        migrate_legacy_cache_embedding_if_unchanged(&transaction, rowid, &stale_json, &[1.0])
            .expect("guarded migration update"),
        0
    );
    transaction.commit().expect("commit guarded migration");
    drop(repairing);
    drop(migrating);

    let reopened = Store::open(&path).expect("migrate repaired cache");
    assert_eq!(
        reopened.cached_embedding("model", "text").expect("cache"),
        Some(vec![2.0])
    );
}

#[test]
fn migration_does_not_delete_a_concurrently_repaired_malformed_cache_row() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .cache_embedding("model", "text", &[1.0])
        .expect("cache embedding");
    drop(store);

    let mut migrating = Connection::open(&path).expect("migration connection");
    migrating
        .execute(
            "UPDATE embedding_cache SET embedding_blob=NULL,embedding_json='{'
                 WHERE fingerprint='model'",
            [],
        )
        .expect("make legacy cache malformed");
    let (rowid, stale_json): (i64, String) = migrating
        .query_row(
            "SELECT rowid,embedding_json FROM embedding_cache
                 WHERE fingerprint='model'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read malformed cache snapshot");
    let repairing = Connection::open(&path).expect("repair connection");
    repairing
        .execute(
            "UPDATE embedding_cache SET embedding_json='[2.0]'
                 WHERE rowid=?1 AND embedding_blob IS NULL",
            [rowid],
        )
        .expect("repair before migration delete");

    let transaction = migrating.transaction().expect("migration transaction");
    assert_eq!(
        delete_legacy_cache_embedding_if_unchanged(&transaction, rowid, &stale_json)
            .expect("guarded migration delete"),
        0
    );
    transaction.commit().expect("commit guarded deletion");
    repairing
        .execute("DELETE FROM meta WHERE key='embedding_blobs_schema'", [])
        .expect("mark legacy schema");
    drop(repairing);
    drop(migrating);

    let reopened = Store::open(&path).expect("migrate repaired cache");
    assert_eq!(
        reopened.cached_embedding("model", "text").expect("cache"),
        Some(vec![2.0])
    );
}

#[test]
fn malformed_legacy_chunk_embedding_still_fails_migration() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .upsert(
            &document("legacy", "legacy content"),
            &[("legacy content".into(), vec![0.25, 0.75])],
        )
        .expect("insert chunk");
    drop(store);

    let connection = Connection::open(&path).expect("raw connection");
    connection
        .execute(
            "ALTER TABLE chunks ADD COLUMN embedding_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )
        .expect("restore the legacy chunk column in the fixture");
    connection
        .execute(
            "UPDATE chunks SET embedding_json='{',embedding_blob=NULL",
            [],
        )
        .expect("make legacy chunk malformed");
    connection
        .execute("DELETE FROM meta WHERE key='embedding_blobs_schema'", [])
        .expect("mark legacy schema");
    drop(connection);

    let error = Store::open(&path)
        .err()
        .expect("chunk vectors remain authoritative");
    assert!(
        error
            .to_string()
            .contains("invalid legacy embedding in chunks row")
    );
    let connection = Connection::open(&path).expect("inspect failed migration");
    assert!(column_exists(&connection, "chunks", "embedding_json").unwrap());
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM meta WHERE key='embedding_blobs_schema'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .expect("migration marker count"),
        0
    );
}

#[test]
fn malformed_legacy_cache_recovers_when_blob_column_is_missing() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let connection = Connection::open(&path).expect("legacy connection");
    connection
        .execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE embedding_cache(
                   fingerprint TEXT NOT NULL,
                   content_hash TEXT NOT NULL,
                   embedding_json TEXT NOT NULL,
                   hits INTEGER NOT NULL DEFAULT 0,
                   created_at TEXT NOT NULL,
                   last_used_at TEXT NOT NULL,
                   PRIMARY KEY(fingerprint,content_hash)
                 );",
        )
        .expect("create pre-blob schema");
    connection
        .execute(
            "INSERT INTO embedding_cache(
                   fingerprint,content_hash,embedding_json,hits,created_at,last_used_at
                 ) VALUES(?1,?2,'[0.25,0.75]',0,'2026-10-03T00:00:00Z',
                          '2026-10-03T00:00:00Z')",
            params!["valid-model", hex_digest(b"valid content")],
        )
        .expect("insert valid legacy cache");
    connection
        .execute(
            "INSERT INTO embedding_cache(
                   fingerprint,content_hash,embedding_json,hits,created_at,last_used_at
                 ) VALUES(?1,?2,'{',0,'2026-10-03T00:00:00Z','2026-10-03T00:00:00Z')",
            params!["broken-model", hex_digest(b"broken content")],
        )
        .expect("insert malformed legacy cache");
    drop(connection);

    let migrated = Store::open(&path).expect("migrate pre-blob store");
    assert_eq!(
        migrated
            .cached_embedding("valid-model", "valid content")
            .expect("valid cache"),
        Some(vec![0.25, 0.75])
    );
    assert_eq!(
        migrated
            .cached_embedding("broken-model", "broken content")
            .expect("malformed cache is a miss"),
        None
    );
    let connection = Connection::open(&path).expect("inspect migrated database");
    let blob_column_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('embedding_cache') WHERE name='embedding_blob'",
            [],
            |row| row.get(0),
        )
        .expect("blob column count");
    assert_eq!(blob_column_count, 1);
}

#[test]
fn embedding_cache_prunes_to_configured_bound() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .cache_embedding("model", "first", &[1.0])
        .expect("cache first");
    store
        .cache_embedding("model", "second", &[2.0])
        .expect("cache second");

    assert_eq!(store.prune_embedding_cache(1).expect("prune"), 1);
    assert_eq!(store.stats().expect("stats").embedding_cache_entries, 1);
}

#[cfg(unix)]
#[test]
fn opening_a_symlinked_database_is_rejected() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().expect("temporary directory");
    let target = directory.path().join("target.sqlite3");
    Store::open(&target).expect("target database");
    let linked = directory.path().join("linked.sqlite3");
    symlink(&target, &linked).expect("database symlink");

    let error = Store::open(&linked)
        .err()
        .expect("symlinked database must fail");
    assert!(error.to_string().contains("symlinked database path"));
}

#[cfg(unix)]
#[test]
fn opening_a_database_with_a_symlinked_sidecar_is_rejected() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().expect("temporary directory");
    let database = directory.path().join("store.sqlite3");
    Store::open(&database).expect("database");
    let external = directory.path().join("external-wal");
    std::fs::write(&external, b"not a sqlite wal").expect("external sidecar");
    let wal = PathBuf::from(format!("{}-wal", database.display()));
    symlink(&external, &wal).expect("sidecar symlink");

    let error = Store::open(&database)
        .err()
        .expect("symlinked sidecar must fail");
    assert!(error.to_string().contains("symlinked database path"));
}

#[test]
fn backup_cleans_partial_when_destination_appears_during_publication() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    let destination = directory.path().join("backup.sqlite3");
    let result = store.backup_with_publisher(&destination, |temporary, destination| {
        std::fs::write(destination, b"another writer")?;
        publish_verified_backup(temporary, destination)
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"another writer");
    assert!(std::fs::read_dir(directory.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".partial")
    }));
}

#[test]
fn backup_unlink_failure_keeps_verified_destination_and_cleans_partial() {
    let directory = tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    store
        .upsert(
            &document("one", "recoverable"),
            &[("recoverable".into(), vec![1.0])],
        )
        .unwrap();
    let destination = directory.path().join("backup.sqlite3");
    let result = store.backup_with_publisher(&destination, |temporary, destination| {
        publish_verified_backup_with_unlink(temporary, destination, |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected unlink failure",
            ))
        })
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("backup was published but temporary file could not be removed")
    );
    Store::verify(&destination).unwrap();
    let snapshot = Store::open(&destination).unwrap();
    assert_eq!(
        snapshot.all_chunks(None, None).unwrap()[0].content,
        "recoverable"
    );
    assert!(std::fs::read_dir(directory.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".partial")
    }));
}

#[test]
fn backup_publication_does_not_clobber_a_late_destination() {
    let directory = tempdir().unwrap();
    let temporary = directory.path().join("backup.partial");
    let destination = directory.path().join("backup.sqlite3");
    std::fs::write(&temporary, b"verified snapshot").unwrap();
    // Another writer creates the destination after backup's initial check.
    std::fs::write(&destination, b"other writer's data").unwrap();
    assert!(super::publish_verified_backup(&temporary, &destination).is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"other writer's data");
    assert_eq!(std::fs::read(&temporary).unwrap(), b"verified snapshot");
}

#[cfg(unix)]
#[test]
fn backup_publication_does_not_replace_a_late_symlink() {
    use std::os::unix::fs::symlink;
    let directory = tempdir().unwrap();
    let temporary = directory.path().join("backup.partial");
    let destination = directory.path().join("backup.sqlite3");
    let outside = directory.path().join("outside");
    std::fs::write(&temporary, b"verified snapshot").unwrap();
    std::fs::write(&outside, b"other data").unwrap();
    symlink(&outside, &destination).unwrap();
    assert!(super::publish_verified_backup(&temporary, &destination).is_err());
    assert!(
        std::fs::symlink_metadata(destination)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(outside).unwrap(), b"other data");
}

#[test]
fn concurrent_backup_publications_never_replace_the_winner() {
    let directory = tempdir().unwrap();
    let destination = directory.path().join("backup.sqlite3");
    let first = directory.path().join("first.partial");
    let second = directory.path().join("second.partial");
    std::fs::write(&first, b"first snapshot").unwrap();
    std::fs::write(&second, b"second snapshot").unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers = [first.clone(), second.clone()].map(|temporary| {
        let barrier = barrier.clone();
        let destination = destination.clone();
        std::thread::spawn(move || {
            barrier.wait();
            super::publish_verified_backup(&temporary, &destination).is_ok()
        })
    });
    let outcomes = workers.map(|worker| worker.join().unwrap());
    assert_ne!(
        outcomes[0], outcomes[1],
        "exactly one publisher must succeed"
    );
    let expected = if outcomes[0] {
        b"first snapshot".as_slice()
    } else {
        b"second snapshot".as_slice()
    };
    assert_eq!(std::fs::read(&destination).unwrap(), expected);
    let loser = if outcomes[0] { second } else { first };
    assert!(
        loser.exists(),
        "failed publisher retains its own temporary file"
    );
}

#[test]
fn backup_is_consistent_and_refuses_overwrite() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(
            &document("one", "recoverable"),
            &[("recoverable".into(), vec![1.0])],
        )
        .expect("insert");
    let backup = directory.path().join("backups/brain.sqlite3");

    store.backup(&backup).expect("backup");
    Store::verify(&backup).expect("verify");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            std::fs::metadata(&backup)
                .expect("backup metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(directory.path().join("store.sqlite3"))
                .expect("database metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let restored = Store::open(&backup).expect("open backup");
    assert_eq!(restored.stats().expect("stats").documents, 1);
    drop(restored);
    assert!(store.backup(&backup).is_err());

    let target = directory.path().join("target.sqlite3");
    let target_store = Store::open(&target).expect("open target");
    target_store
        .upsert(
            &document("old", "replace me"),
            &[("replace me".into(), vec![2.0])],
        )
        .expect("insert target");
    drop(target_store);
    let recovery = directory.path().join("backups/pre-restore.sqlite3");
    Store::restore(&target, &backup, Some(&recovery)).expect("restore");
    assert_eq!(
        Store::open(&target)
            .expect("restored")
            .stats()
            .expect("stats")
            .documents,
        1
    );
    assert_eq!(
        Store::open(&recovery)
            .expect("recovery")
            .all_chunks(None, None)
            .expect("recovery chunks")[0]
            .content,
        "replace me"
    );
}

#[cfg(unix)]
#[test]
fn backup_and_restore_reject_symlinked_paths() {
    use std::os::unix::fs::symlink;

    let directory = tempdir().expect("temporary directory");
    let database = directory.path().join("store.sqlite3");
    let store = Store::open(&database).expect("open store");

    let backup_target = directory.path().join("outside.sqlite3");
    let backup_link = directory.path().join("backup.sqlite3");
    symlink(&backup_target, &backup_link).expect("backup symlink");
    let backup_error = store
        .backup(&backup_link)
        .expect_err("backup symlink must fail");
    assert!(backup_error.to_string().contains("symlinked database path"));

    let restore_target = directory.path().join("restore.sqlite3");
    let restore_link = directory.path().join("restore-link.sqlite3");
    symlink(&restore_target, &restore_link).expect("restore symlink");
    let restore_error =
        Store::restore(&restore_link, &database, None).expect_err("restore symlink must fail");
    assert!(
        restore_error
            .to_string()
            .contains("symlinked database path")
    );
}

#[test]
fn native_memory_is_idempotent_acl_scoped_and_redactable() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let input = crate::memory::MemoryInput {
        kind: "preference".into(),
        project: "work".into(),
        title: "Review preference".into(),
        content: "Prefer concise release notes with explicit risks.".into(),
        source: "agent".into(),
        source_id: "session-1".into(),
        dedupe_key: Some("work:release-notes".into()),
        confidence: 0.9,
        importance: 0.8,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"session":"session-1","evidence":["doc-1"]}),
        supersedes_id: None,
        valid_until: None,
    };
    let first = store.remember(&input).expect("remember");
    let revision = store.memory_revision().expect("memory revision");
    let second = store.remember(&input).expect("idempotent remember");
    assert_eq!(first.id, second.id);
    assert_eq!(store.memory_revision().expect("stable revision"), revision);
    assert_eq!(store.memory_stats().expect("stats").active, 1);
    assert_eq!(
        store
            .recall_memories(
                "concise release notes",
                Some("work"),
                None,
                10,
                &["work".into()]
            )
            .expect("work recall")
            .len(),
        1
    );
    assert_eq!(
        store
            .recall_memories(
                "what is my preference for concise release notes",
                Some("work"),
                None,
                10,
                &["work".into()]
            )
            .expect("natural-language fallback")
            .len(),
        1
    );
    assert!(
        store
            .recall_memories(
                "concise release notes",
                Some("work"),
                None,
                10,
                &["personal".into()]
            )
            .expect("personal recall")
            .is_empty()
    );
    assert!(store.forget_memory(&first.id).expect("forget"));
    assert!(
        store
            .memory(&first.id)
            .expect("tombstone")
            .expect("memory")
            .content
            .is_empty()
    );
    assert!(
        store
            .recall_memories(
                "concise release notes",
                Some("work"),
                None,
                10,
                &["work".into()]
            )
            .expect("redacted recall")
            .is_empty()
    );
}

#[test]
fn native_memory_recall_matches_safe_prefix_terms_after_stopword_filtering() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let memory = store
        .remember(&crate::memory::MemoryInput {
            kind: "procedural".into(),
            project: "work".into(),
            title: "Deployment checklist".into(),
            content: "Run the release validation before deployment.".into(),
            source: "agent".into(),
            source_id: "release-playbook".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("memory");
    let results = store
        .recall_memories(
            "how do I deploy the release",
            Some("work"),
            None,
            10,
            &["work".into()],
        )
        .expect("recall");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].memory.id, memory.id);
}

#[test]
fn native_memory_recall_ranks_exact_coverage_above_weak_salience_match() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let exact = store
        .remember(&crate::memory::MemoryInput {
            kind: "procedural".into(),
            project: "work".into(),
            title: "Release validation checklist".into(),
            content: "Run the release validation before publishing notes.".into(),
            source: "agent".into(),
            source_id: "exact-release".into(),
            dedupe_key: None,
            confidence: 0.6,
            importance: 0.1,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("exact memory");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "work".into(),
            title: "Release preference".into(),
            content: "Prefer concise notes.".into(),
            source: "agent".into(),
            source_id: "weak-release".into(),
            dedupe_key: None,
            confidence: 1.0,
            importance: 1.0,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("weak memory");

    let results = store
        .recall_memories(
            "release validation notes",
            Some("work"),
            None,
            2,
            &["work".into()],
        )
        .expect("recall");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].memory.id, exact.id);
    assert!(results[0].relevance_score > results[1].relevance_score);
    assert!((0.0..=1.0).contains(&results[0].relevance_score));
    assert!((0.0..=1.0).contains(&results[1].relevance_score));
}

#[test]
fn native_memory_relevance_uses_token_prefixes_not_substrings() {
    assert!(memory_contains_prefix_token("release deployment", "deploy"));
    assert!(!memory_contains_prefix_token("are fine", "re"));
    assert!(!memory_contains_prefix_token("redeploy later", "deploy"));
}

#[test]
fn native_memory_recall_normalizes_case_insensitive_kind_filters() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let memory = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "work".into(),
            title: "Editor preference".into(),
            content: "Use a focused editor.".into(),
            source: "agent".into(),
            source_id: "preference-1".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("memory");
    let results = store
        .recall_memories(
            "focused editor",
            Some("work"),
            Some("Preference"),
            10,
            &["work".into()],
        )
        .expect("case-insensitive kind recall");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].memory.id, memory.id);
}

#[test]
fn migrates_legacy_global_memory_dedupe_to_project_scope() {
    let directory = tempdir().expect("temporary directory");
    let database = directory.path().join("store.sqlite3");
    let connection = Connection::open(&database).expect("open legacy database");
    connection
        .execute_batch(
            "CREATE TABLE memories(
                   id TEXT PRIMARY KEY,
                   kind TEXT NOT NULL,
                   project TEXT NOT NULL,
                   title TEXT NOT NULL,
                   content TEXT NOT NULL,
                   source TEXT NOT NULL,
                   source_id TEXT NOT NULL,
                   dedupe_key TEXT UNIQUE,
                   confidence REAL NOT NULL,
                   importance REAL NOT NULL,
                   status TEXT NOT NULL,
                   acl_json TEXT NOT NULL,
                   provenance_json TEXT NOT NULL,
                   observed_at TEXT NOT NULL,
                   valid_from TEXT NOT NULL,
                   valid_until TEXT,
                   supersedes_id TEXT,
                   created_at TEXT NOT NULL,
                   updated_at TEXT NOT NULL);
                 CREATE INDEX idx_memories_scope
                   ON memories(project,kind,status,updated_at DESC);
                 CREATE INDEX idx_memories_status
                   ON memories(status,updated_at DESC);",
        )
        .expect("create legacy memory schema");
    connection
        .execute(
            "INSERT INTO memories(
                   id,kind,project,title,content,source,source_id,dedupe_key,
                   confidence,importance,status,acl_json,provenance_json,
                   observed_at,valid_from,valid_until,supersedes_id,created_at,updated_at)
                 VALUES(?1,'preference','personal','Legacy preference','Keep private context private.',
                   'agent','legacy-session','shared-key',0.9,0.8,'active','[\"personal\"]','{}',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z',NULL,NULL,
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            ["legacy-memory"],
        )
        .expect("insert legacy memory");
    drop(connection);

    let store = Store::open(&database).expect("migrate store");
    assert_eq!(
        store
            .memory("legacy-memory")
            .expect("read migrated memory")
            .expect("migrated record")
            .project,
        "personal"
    );
    let work = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "work".into(),
            title: "Work preference".into(),
            content: "Use the team editor.".into(),
            source: "agent".into(),
            source_id: "work-session".into(),
            dedupe_key: Some("shared-key".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("same key may be reused in a different project after migration");
    assert_eq!(work.project, "work");
}

#[test]
fn scoped_memory_stats_filter_lifecycle_counts_by_acl() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "work".into(),
            title: "Work memory".into(),
            content: "Work context.".into(),
            source: "agent".into(),
            source_id: "work-memory".into(),
            dedupe_key: None,
            confidence: 0.8,
            importance: 0.7,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("work memory");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "personal".into(),
            title: "Personal memory".into(),
            content: "Personal context.".into(),
            source: "agent".into(),
            source_id: "personal-memory".into(),
            dedupe_key: None,
            confidence: 0.8,
            importance: 0.7,
            acl: vec!["personal".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("personal memory");

    let scoped = store
        .memory_stats_scoped(&["work".into()])
        .expect("scoped stats");
    assert_eq!(scoped.active, 1);
    assert_eq!(scoped.total, 1);
    assert_eq!(store.memory_stats().expect("owner stats").total, 2);
}

#[test]
fn scoped_memory_mutations_cannot_cross_acl_boundaries() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let personal = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "personal".into(),
            title: "Private preference".into(),
            content: "Keep private context private.".into(),
            source: "agent".into(),
            source_id: "private-session".into(),
            dedupe_key: Some("shared-retry-key".into()),
            confidence: 0.9,
            importance: 0.9,
            acl: vec!["personal".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("personal memory");

    let replacement = crate::memory::MemoryInput {
        kind: "preference".into(),
        project: "personal".into(),
        title: "Cross-scope overwrite".into(),
        content: "This must not replace the personal memory.".into(),
        source: "agent".into(),
        source_id: "work-session".into(),
        dedupe_key: Some("shared-retry-key".into()),
        confidence: 0.9,
        importance: 0.9,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"test":true}),
        supersedes_id: None,
        valid_until: None,
    };
    let error = store
        .remember_scoped(&replacement, &["work".into()], false)
        .expect_err("dedupe overwrite must be ACL-scoped");
    assert!(error.to_string().contains("outside principal visibility"));

    let superseding = crate::memory::MemoryInput {
        supersedes_id: Some(personal.id.clone()),
        dedupe_key: Some("work-replacement".into()),
        ..replacement
    };
    let error = store
        .remember_scoped(&superseding, &["work".into()], false)
        .expect_err("supersession must be ACL-scoped");
    assert!(error.to_string().contains("outside principal visibility"));

    let error = store
        .forget_memory_scoped(&personal.id, &["work".into()], false)
        .expect_err("forget must be ACL-scoped");
    assert!(error.to_string().contains("memory ACL denied"));
    assert_eq!(
        store
            .memory(&personal.id)
            .expect("read personal memory")
            .expect("personal memory exists")
            .status,
        "active"
    );
    assert!(
        store
            .export_memories(None, None, 100, &["work".into()])
            .expect("scoped export")
            .is_empty()
    );
    assert_eq!(
        store
            .export_memories(None, None, 100, &["*".into()])
            .expect("owner export")
            .len(),
        1
    );
}

#[test]
fn native_memory_dedupe_is_project_scoped_even_for_owner() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let personal = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "personal".into(),
            title: "Editor preference".into(),
            content: "Use a focused editor.".into(),
            source: "agent".into(),
            source_id: "personal-session".into(),
            dedupe_key: Some("editor-preference".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["personal".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("personal memory");

    let cross_project_dedupe = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "work".into(),
            title: "Work editor preference".into(),
            content: "Use the team editor.".into(),
            source: "agent".into(),
            source_id: "work-session".into(),
            dedupe_key: Some("editor-preference".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("same dedupe key is independent in another project");
    assert_ne!(cross_project_dedupe.id, personal.id);
    assert_eq!(cross_project_dedupe.project, "work");
    assert_eq!(
        store
            .recall_memories(
                "editor preference",
                Some("personal"),
                None,
                10,
                &["personal".into()]
            )
            .expect("personal recall")
            .len(),
        1
    );
    assert_eq!(
        store
            .recall_memories(
                "editor preference",
                Some("work"),
                None,
                10,
                &["work".into()]
            )
            .expect("work recall")
            .len(),
        1
    );

    let cross_project_supersession = store
        .remember(&crate::memory::MemoryInput {
            kind: "preference".into(),
            project: "work".into(),
            title: "Work editor preference".into(),
            content: "Use the team editor.".into(),
            source: "agent".into(),
            source_id: "work-session-2".into(),
            dedupe_key: Some("work-editor-preference".into()),
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: Some(personal.id.clone()),
            valid_until: None,
        })
        .expect_err("owner must not supersede another project's memory");
    assert!(
        cross_project_supersession
            .to_string()
            .contains("supersession target must stay within its project")
    );
    assert_eq!(
        store
            .memory(&personal.id)
            .expect("read personal memory")
            .expect("personal memory")
            .status,
        "active"
    );
}

#[test]
fn native_memory_cannot_supersede_itself() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let current = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Keep the task active.".into(),
            source: "agent".into(),
            source_id: "session-1".into(),
            dedupe_key: Some("current-task".into()),
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("current memory");
    let error = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Keep the task active.".into(),
            source: "agent".into(),
            source_id: "session-2".into(),
            dedupe_key: Some("current-task".into()),
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: Some(current.id),
            valid_until: None,
        })
        .expect_err("memory must not supersede itself");
    assert!(error.to_string().contains("cannot supersede itself"));
}

#[test]
fn native_memory_dedupe_keys_cannot_reactivate_retired_records() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let current = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Keep the task active.".into(),
            source: "agent".into(),
            source_id: "session-1".into(),
            dedupe_key: Some("retired-task".into()),
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("current memory");
    assert!(store.forget_memory(&current.id).expect("forget"));
    let error = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Reusing a retired key must fail.".into(),
            source: "agent".into(),
            source_id: "session-2".into(),
            dedupe_key: Some("retired-task".into()),
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect_err("retired dedupe key must not reactivate a tombstone");
    assert!(
        error
            .to_string()
            .contains("dedupe key belongs to a retired memory")
    );
}

#[test]
fn expired_working_memory_is_not_recalled() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Expired task".into(),
            content: "This task is already complete.".into(),
            source: "agent".into(),
            source_id: String::new(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: Some("2000-01-01T00:00:00Z".into()),
        })
        .expect("expired memory");
    assert!(
        store
            .recall_memories("task complete", Some("work"), None, 10, &["work".into()])
            .expect("recall")
            .is_empty()
    );
    let stats = store.memory_stats().expect("memory stats");
    assert_eq!(stats.active, 0);
    assert_eq!(stats.expired, 1);
    assert_eq!(stats.total, 1);
    store
        .configure_memory_limit(1)
        .expect("configure memory limit");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "This task is still active.".into(),
            source: "agent".into(),
            source_id: String::new(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("expired records do not consume active capacity");
}

#[test]
fn memory_recall_filters_acl_before_bounded_candidate_limit() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..8 {
        store
            .remember(&crate::memory::MemoryInput {
                kind: "working".into(),
                project: "private".into(),
                title: format!("Shared task {index}"),
                content: "shared task context".into(),
                source: "agent".into(),
                source_id: format!("private-{index}"),
                dedupe_key: None,
                confidence: 1.0,
                importance: 1.0,
                acl: vec!["private".into()],
                provenance: serde_json::json!({"test":true}),
                supersedes_id: None,
                valid_until: None,
            })
            .expect("private memory");
    }
    let visible = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Shared task for work".into(),
            content: "shared task context".into(),
            source: "agent".into(),
            source_id: "work-1".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("visible memory");
    let results = store
        .recall_memories("shared task context", None, None, 1, &["work".into()])
        .expect("scoped recall");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].memory.id, visible.id);
    let exported = store
        .export_memories(None, None, 1, &["work".into()])
        .expect("scoped export");
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].id, visible.id);
}

#[test]
fn native_memory_supersession_deactivates_previous_fact_atomically() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let previous = store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "personal".into(),
            title: "Current editor".into(),
            content: "The current editor is Vim.".into(),
            source: "agent".into(),
            source_id: "session-1".into(),
            dedupe_key: Some("personal:editor".into()),
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-1"}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("previous");
    let replacement = store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "personal".into(),
            title: "Current editor".into(),
            content: "The current editor is Helix.".into(),
            source: "agent".into(),
            source_id: "session-2".into(),
            dedupe_key: Some("personal:editor-v2".into()),
            confidence: 0.95,
            importance: 0.8,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-2"}),
            supersedes_id: Some(previous.id.clone()),
            valid_until: None,
        })
        .expect("replacement");
    assert_eq!(store.memory_stats().expect("stats").active, 1);
    assert_eq!(store.memory_stats().expect("stats").superseded, 1);
    let results = store
        .recall_memories(
            "current editor",
            Some("personal"),
            None,
            10,
            &["personal".into()],
        )
        .expect("recall");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].memory.id, replacement.id);
}

#[test]
fn native_memory_enforces_configured_active_limit_without_blocking_replacement() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.configure_memory_limit(1).expect("configure limit");
    let first = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Ship the native memory contract.".into(),
            source: "agent".into(),
            source_id: "session-1".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-1"}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("first memory");
    let error = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Another task".into(),
            content: "This must wait.".into(),
            source: "agent".into(),
            source_id: "session-2".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-2"}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect_err("active limit must reject a second memory");
    assert!(error.to_string().contains("active memory limit reached"));
    let replacement = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "The native memory contract shipped.".into(),
            source: "agent".into(),
            source_id: "session-3".into(),
            dedupe_key: Some("work:current-task".into()),
            confidence: 0.95,
            importance: 0.8,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-3"}),
            supersedes_id: Some(first.id.clone()),
            valid_until: None,
        })
        .expect("replacement stays within limit");
    assert_ne!(replacement.id, first.id);
    assert_eq!(store.memory_stats().expect("stats").active, 1);
}

#[test]
fn expired_supersession_target_cannot_bypass_active_limit() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.configure_memory_limit(1).expect("configure limit");
    let expired = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Expired task".into(),
            content: "This task is already complete.".into(),
            source: "agent".into(),
            source_id: "session-expired".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-expired"}),
            supersedes_id: None,
            valid_until: Some("2000-01-01T00:00:00Z".into()),
        })
        .expect("expired memory");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Current task".into(),
            content: "Keep the active memory cap.".into(),
            source: "agent".into(),
            source_id: "session-current".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-current"}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("current memory");
    let error = store
        .remember(&crate::memory::MemoryInput {
            kind: "working".into(),
            project: "work".into(),
            title: "Overflow task".into(),
            content: "This must wait.".into(),
            source: "agent".into(),
            source_id: "session-overflow".into(),
            dedupe_key: None,
            confidence: 0.7,
            importance: 0.5,
            acl: vec![],
            provenance: serde_json::json!({"session":"session-overflow"}),
            supersedes_id: Some(expired.id),
            valid_until: None,
        })
        .expect_err("expired supersession must not bypass the active limit");
    assert!(error.to_string().contains("active memory limit reached"));
}

fn candidate_input(project: &str, dedupe_key: Option<&str>) -> ObservationCandidateInput {
    ObservationCandidateInput {
        observation_kind: "evidence-backed".into(),
        content_type: "semantic".into(),
        retention_tier: "working".into(),
        scope: "workspace".into(),
        project: project.into(),
        title: "Candidate observation".into(),
        content: "A bounded proposal that needs review".into(),
        source: "test".into(),
        source_id: "evidence-1".into(),
        dedupe_key: dedupe_key.map(str::to_string),
        confidence: 0.8,
        importance: 0.5,
        sensitivity: "normal".into(),
        acl: vec![project.into()],
        provenance: serde_json::json!({"source_id":"evidence-1"}),
        expires_at: (Utc::now() + Duration::hours(1)).to_rfc3339(),
    }
}

#[test]
fn candidates_are_isolated_from_recall_revision_and_idempotent() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let revision = store.memory_revision().expect("memory revision");
    let input = candidate_input("work", Some("retry-1"));
    let first = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let retry = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("idempotent candidate retry");
    assert_eq!(first.id, retry.id);
    assert_eq!(store.memory_revision().expect("stable revision"), revision);
    assert!(
        store
            .recall_memories("bounded proposal", Some("work"), None, 10, &["work".into()])
            .expect("memory recall")
            .is_empty()
    );
    assert_eq!(
        store
            .list_memory_candidates(
                Some("work"),
                None,
                None,
                10,
                "agent-a",
                &["work".into()],
                false
            )
            .expect("candidate list")
            .len(),
        1
    );
}

#[test]
fn candidate_review_surfaces_job_state_and_edits_cancel_stale_work() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let now = memory::now();
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,created_at,updated_at)
                 VALUES('review-job',?1,'policy-1','novel','review','paused',5,1,NULL,NULL,?2,?2)",
            params![candidate.id, now],
        )
        .expect("review job");
    let reviews = store
        .list_memory_candidate_reviews(
            Some("work"),
            None,
            None,
            10,
            "agent-a",
            &["work".into()],
            false,
            None,
            None,
        )
        .expect("reviews");
    assert_eq!(reviews.candidates.len(), 1);
    assert_eq!(
        reviews.candidates[0]
            .consolidation
            .as_ref()
            .expect("job metadata")
            .status,
        "paused"
    );
    let edited = store
        .edit_memory_candidate_scoped(
            &candidate.id,
            "Reviewed title",
            "Reviewed bounded proposal",
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("edit")
        .expect("pending candidate");
    assert_eq!(edited.title, "Reviewed title");
    assert_eq!(
        store
            .connection
            .lock()
            .expect("store lock")
            .query_row(
                "SELECT status FROM memory_consolidation_jobs WHERE id='review-job'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("job status"),
        "cancelled"
    );
    assert!(
        store
            .edit_memory_candidate_scoped(
                &candidate.id,
                "Denied",
                "Denied edit",
                "agent-b",
                &["other".into()],
                false,
            )
            .is_err()
    );
}

#[test]
fn candidate_review_reports_row_limit_truncation() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for index in 0..2 {
        let mut input = candidate_input("work", None);
        input.source_id = format!("bounded-page-{index}");
        store
            .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
            .expect("candidate");
    }
    let page = store
        .list_memory_candidate_reviews(
            Some("work"),
            None,
            None,
            1,
            "agent-a",
            &["work".into()],
            false,
            None,
            None,
        )
        .expect("bounded page");
    assert_eq!(page.candidates.len(), 1);
    assert!(page.truncated);
    let list_error = store
        .list_memory_candidates(
            Some("work"),
            None,
            None,
            1,
            "agent-a",
            &["work".into()],
            false,
        )
        .expect_err("list must not hide truncation");
    assert!(list_error.to_string().contains("was truncated"));
    let export_error = store
        .export_memory_candidates(
            Some("work"),
            None,
            None,
            1,
            "agent-a",
            &["work".into()],
            false,
        )
        .expect_err("export must not hide truncation");
    assert!(export_error.to_string().contains("was truncated"));
}

#[test]
fn candidate_review_search_reaches_beyond_the_legacy_page() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut oldest_input = candidate_input("work", None);
    oldest_input.title = "Needle from oldest page".into();
    oldest_input.source_id = "evidence-oldest".into();
    let oldest = store
        .propose_memory_candidate(&oldest_input, "agent-oldest", &["work".into()], false)
        .expect("oldest candidate");
    assert!(
        store
            .cancel_memory_candidate_scoped(&oldest.id, "agent-oldest", &["work".into()], false,)
            .expect("terminal candidate")
    );
    let now = memory::now();
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,created_at,updated_at)
                 VALUES('cancelled-job',?1,'policy','new','reject','cancelled',5,1,'cancelled',NULL,?2,?2)",
            params![oldest.id, now],
        )
        .expect("cancelled job");

    let mut expired_input = candidate_input("work", None);
    expired_input.title = "Expired needle from oldest page".into();
    expired_input.source_id = "evidence-expired".into();
    let expired = store
        .propose_memory_candidate(&expired_input, "agent-expired", &["work".into()], false)
        .expect("expiring candidate");
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "UPDATE memory_candidates SET expires_at='2000-01-01T00:00:00Z' WHERE id=?1",
            [&expired.id],
        )
        .expect("expire candidate");
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,created_at,updated_at)
                 VALUES('expiring-job',?1,'policy','new','approve','queued',5,1,NULL,NULL,?2,?2)",
            params![expired.id, now],
        )
        .expect("expiring job");
    for index in 0..1_000 {
        let mut input = candidate_input("work", None);
        input.title = format!("Candidate {index}");
        input.source_id = format!("evidence-{index}");
        store
            .propose_memory_candidate(&input, &format!("agent-{index}"), &["work".into()], false)
            .expect("candidate");
    }
    let reviews = store
        .list_memory_candidate_reviews(
            Some("work"),
            None,
            None,
            1000,
            "viewer",
            &["work".into()],
            false,
            Some("oldest page"),
            Some("rejected"),
        )
        .expect("search reviews");
    assert_eq!(reviews.candidates.len(), 1);
    assert!(!reviews.truncated);
    assert_eq!(
        reviews.candidates[0].candidate.title,
        "Needle from oldest page"
    );
    let expired_reviews = store
        .list_memory_candidate_reviews(
            Some("work"),
            None,
            None,
            10,
            "agent-expired",
            &["work".into()],
            false,
            Some("expired needle"),
            Some("expired"),
        )
        .expect("expired search reviews");
    assert_eq!(expired_reviews.candidates.len(), 1);
    assert_eq!(expired_reviews.candidates[0].candidate.id, expired.id);
    assert_eq!(
        expired_reviews.candidates[0]
            .consolidation
            .as_ref()
            .map(|job| job.status.as_str()),
        Some("dead-letter")
    );
}

#[test]
fn working_transition_is_explicit_and_pause_blocks_new_jobs_across_reopen() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let mut input = candidate_input("work", None);
    input.retention_tier = "durable".into();
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let working = store
        .set_memory_candidate_working_scoped(&candidate.id, "agent-a", &["work".into()], false)
        .expect("working transition")
        .expect("pending candidate");
    assert_eq!(working.retention_tier, "working");
    assert_eq!(store.pause_memory_consolidation().expect("pause"), 0);
    assert!(store.memory_consolidation_paused().expect("paused"));
    drop(store);

    let reopened = Store::open(&path).expect("reopen store");
    assert!(
        reopened
            .memory_consolidation_paused()
            .expect("persisted pause")
    );
    let error = reopened
        .consolidate_memory_candidate(
            &candidate.id,
            &crate::consolidation::ConsolidationPolicy::default(),
            "agent-a",
            &["work".into()],
            false,
            true,
        )
        .expect_err("pause blocks a new job");
    assert!(error.to_string().contains("consolidation is paused"));
    reopened.resume_memory_consolidation().expect("resume");
    assert!(!reopened.memory_consolidation_paused().expect("resumed"));
}

#[test]
fn explicit_retry_requeues_pending_dead_letter_and_transient_retry_jobs() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for (index, initial_status) in ["dead-letter", "retry"].into_iter().enumerate() {
        let mut input = candidate_input("work", None);
        input.source_id = format!("retry-evidence-{index}");
        let candidate = store
            .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
            .expect("candidate");
        let job_id = format!("retry-job-{index}");
        store
            .connection
            .lock()
            .expect("store lock")
            .execute(
                "INSERT INTO memory_consolidation_jobs(
                       id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                       last_error,memory_id,created_at,updated_at)
                     VALUES(?1,?2,'policy','new','approve',?3,5,3,'transient',NULL,?4,?4)",
                params![job_id, candidate.id, initial_status, memory::now()],
            )
            .expect("retryable job");
        assert!(
            store
                .retry_memory_candidate_scoped(&candidate.id, "agent-a", &["work".into()], false,)
                .expect("retry")
        );
        let (status, attempts, error): (String, i64, Option<String>) = store
            .connection
            .lock()
            .expect("store lock")
            .query_row(
                "SELECT status,attempts,last_error FROM memory_consolidation_jobs WHERE id=?1",
                [&job_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("retried job");
        assert_eq!(status, "queued");
        assert_eq!(attempts, 0);
        assert!(error.is_none());
    }

    let mut paused_input = candidate_input("work", None);
    paused_input.source_id = "retry-evidence-paused".into();
    let paused_candidate = store
        .propose_memory_candidate(&paused_input, "agent-a", &["work".into()], false)
        .expect("paused candidate");
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "UPDATE memory_candidates SET expires_at='2000-01-01T00:00:00Z' WHERE id=?1",
            [&paused_candidate.id],
        )
        .expect("expire without running maintenance");
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "INSERT INTO memory_consolidation_jobs(
                   id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                   last_error,memory_id,created_at,updated_at)
                 VALUES('paused-retry-job',?1,'policy','new','approve','dead-letter',5,3,'transient',NULL,?2,?2)",
            params![paused_candidate.id, memory::now()],
        )
        .expect("paused retry job");
    store.pause_memory_consolidation().expect("pause");
    let error = store
        .retry_memory_candidate_scoped(&paused_candidate.id, "agent-a", &["work".into()], false)
        .expect_err("paused retry must fail before mutation");
    assert!(error.to_string().contains("consolidation is paused"));
    let status: String = store
        .connection
        .lock()
        .expect("store lock")
        .query_row(
            "SELECT status FROM memory_consolidation_jobs WHERE id='paused-retry-job'",
            [],
            |row| row.get(0),
        )
        .expect("paused job status");
    assert_eq!(status, "dead-letter");
    let candidate_status: String = store
        .connection
        .lock()
        .expect("store lock")
        .query_row(
            "SELECT status FROM memory_candidates WHERE id=?1",
            [&paused_candidate.id],
            |row| row.get(0),
        )
        .expect("candidate status");
    assert_eq!(candidate_status, "pending");
}

#[test]
fn concurrent_pause_and_retry_never_leave_queued_work_while_paused() {
    for iteration in 0..16 {
        let directory = tempdir().expect("temporary directory");
        let path = directory.path().join("store.sqlite3");
        let setup = Store::open(&path).expect("open store");
        let mut input = candidate_input("work", None);
        input.source_id = format!("concurrent-retry-{iteration}");
        let candidate = setup
            .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
            .expect("candidate");
        setup
            .connection
            .lock()
            .expect("store lock")
            .execute(
                "INSERT INTO memory_consolidation_jobs(
                       id,candidate_id,policy_version,classification,decision,status,priority,attempts,
                       last_error,memory_id,created_at,updated_at)
                     VALUES('concurrent-job',?1,'policy','new','approve','dead-letter',5,3,'transient',NULL,?2,?2)",
                params![candidate.id, memory::now()],
            )
            .expect("retryable job");
        let pause_store = Store::open(&path).expect("pause store");
        let retry_store = Store::open(&path).expect("retry store");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let pause_barrier = barrier.clone();
        let pause = std::thread::spawn(move || {
            pause_barrier.wait();
            pause_store.pause_memory_consolidation()
        });
        let retry_barrier = barrier.clone();
        let retry_candidate = candidate.id.clone();
        let retry = std::thread::spawn(move || {
            retry_barrier.wait();
            retry_store.retry_memory_candidate_scoped(
                &retry_candidate,
                "agent-a",
                &["work".into()],
                false,
            )
        });
        barrier.wait();
        pause.join().expect("pause thread").expect("pause");
        let _ = retry.join().expect("retry thread");

        assert!(setup.memory_consolidation_paused().expect("paused"));
        let status: String = setup
            .connection
            .lock()
            .expect("store lock")
            .query_row(
                "SELECT status FROM memory_consolidation_jobs WHERE id='concurrent-job'",
                [],
                |row| row.get(0),
            )
            .expect("job status");
        assert_ne!(status, "queued");
    }
}

#[test]
fn explicit_supersession_replaces_the_classified_canonical_memory() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let previous = store
        .remember_scoped(
            &crate::memory::MemoryInput {
                kind: "preference".into(),
                project: "work".into(),
                title: "Deploy on Friday".into(),
                content: "Deploy on Friday".into(),
                source: "user".into(),
                source_id: "preference-old".into(),
                dedupe_key: None,
                confidence: 0.9,
                importance: 0.8,
                acl: vec!["work".into()],
                provenance: serde_json::json!({"test": true}),
                supersedes_id: None,
                valid_until: None,
            },
            &["work".into()],
            false,
        )
        .expect("previous memory");
    let mut input = candidate_input("work", None);
    input.content_type = "preference".into();
    input.retention_tier = "durable".into();
    input.title = "Changed: deploy on Monday instead".into();
    input.content = "Changed: deploy on Monday instead".into();
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    let outcome = store
        .supersede_memory_candidate(&candidate.id, &policy, "agent-a", &["work".into()], false)
        .expect("supersession");
    assert_eq!(outcome.status, "accepted");
    let replacement = store
        .memory(&outcome.memory_id.expect("replacement id"))
        .expect("replacement lookup")
        .expect("replacement memory");
    assert_eq!(
        replacement.supersedes_id.as_deref(),
        Some(previous.id.as_str())
    );
}

#[test]
fn candidates_fail_closed_for_sensitive_content_and_acl_crossing() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut sensitive = candidate_input("work", None);
    sensitive.sensitivity = "sensitive".into();
    let error = store
        .propose_memory_candidate(&sensitive, "agent-a", &["work".into()], false)
        .expect_err("sensitive candidate must fail closed");
    assert!(error.to_string().contains("sensitive observations"));
    let personal = candidate_input("personal", None);
    let error = store
        .propose_memory_candidate(&personal, "agent-a", &["work".into()], false)
        .expect_err("cross-workspace ACL must fail closed");
    assert!(error.to_string().contains("candidate ACL denied"));
}

#[test]
fn candidate_redaction_retains_tombstone_without_content() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    assert!(
        store
            .redact_memory_candidate_scoped(&candidate.id, "agent-a", &["work".into()], false)
            .expect("redact candidate")
    );
    let redacted = store
        .memory_candidate(&candidate.id)
        .expect("candidate lookup")
        .expect("tombstone");
    assert_eq!(redacted.status, "redacted");
    assert!(redacted.content.is_empty());
    assert!(
        redacted
            .provenance
            .as_object()
            .is_some_and(|value| value.is_empty())
    );
    let exported = store
        .export_memory_candidates(
            Some("work"),
            None,
            None,
            100,
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate export");
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].status, "redacted");
    assert!(
        !serde_json::to_string(&exported)
            .expect("json")
            .contains("created_by")
    );
}

#[test]
fn candidate_retry_compares_salience_and_precedes_capacity_checks() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let input = candidate_input("work", Some("retry-complete"));
    let first = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_candidates SET created_at='2020-01-01T00:00:00Z' WHERE id=?1",
                [&first.id],
            )
            .expect("age candidate");
        for index in 0..observation::MAX_CANDIDATES_PER_PROJECT {
            connection
                .execute(
                    "INSERT INTO memory_candidates(
                           id,observation_kind,content_type,retention_tier,scope,created_by,project,
                           title,content,source,source_id,dedupe_key,confidence,importance,sensitivity,
                           status,acl_json,provenance_json,expires_at,created_at,updated_at)
                         VALUES(?1,'evidence-backed','semantic','working','workspace','seed','work',
                           'seed','seed','test',?1,NULL,0.5,0.5,'normal','pending','[\"work\"]','{}',
                           '2099-01-01T00:00:00Z','2020-01-01T00:00:00Z','2020-01-01T00:00:00Z')",
                    [format!("seed-{index}")],
                )
                .expect("seed capacity");
        }
    }
    let retry = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("retry remains idempotent at capacity");
    assert_eq!(retry.id, first.id);

    let mut changed = input;
    changed.confidence = 0.2;
    let error = store
        .propose_memory_candidate(&changed, "agent-a", &["work".into()], false)
        .expect_err("changed confidence is not an idempotent retry");
    assert!(error.to_string().contains("different proposal"));
}

#[test]
fn candidate_scope_and_rate_limits_are_bound_to_the_principal() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut principal = candidate_input("work", None);
    principal.scope = "principal".into();
    let candidate = store
        .propose_memory_candidate(&principal, "agent-a", &["work".into()], false)
        .expect("principal candidate");
    assert_eq!(candidate.created_by, "agent-a");
    assert!(
        store
            .list_memory_candidates(
                Some("work"),
                None,
                Some("principal"),
                10,
                "agent-b",
                &["work".into()],
                false
            )
            .expect("isolated list")
            .is_empty()
    );
    assert!(
        store
            .cancel_memory_candidate_scoped(&candidate.id, "agent-b", &["work".into()], false)
            .is_err()
    );

    let mut session = candidate_input("work", None);
    session.scope = "session".into();
    assert!(
        store
            .propose_memory_candidate(&session, "agent-a", &["work".into()], false)
            .expect_err("unbound session must fail")
            .to_string()
            .contains("session identity binding")
    );

    for index in 0..observation::MAX_CANDIDATES_PER_PRINCIPAL_PER_HOUR - 1 {
        let mut input = candidate_input("work", None);
        input.source_id = format!("rate-{index}");
        store
            .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
            .expect("within rate");
    }
    let error = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect_err("rate limit");
    assert!(error.to_string().contains("rate limit"));
}

#[test]
fn owner_global_candidates_require_owner_on_every_path() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut input = candidate_input("work", None);
    input.scope = "owner-global".into();
    let candidate = store
        .propose_memory_candidate(&input, "owner", &["*".into()], true)
        .expect("owner candidate");
    assert!(
        store
            .list_memory_candidates(
                Some("work"),
                None,
                None,
                10,
                "wildcard-user",
                &["*".into()],
                false
            )
            .expect("non-owner list")
            .is_empty()
    );
    assert!(
        store
            .cancel_memory_candidate_scoped(&candidate.id, "wildcard-user", &["*".into()], false)
            .is_err()
    );
    assert_eq!(
        store
            .connection
            .lock()
            .expect("store lock")
            .query_row(
                "SELECT value FROM meta WHERE key='memory_candidates_schema'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("candidate schema marker"),
        "1"
    );
}

#[test]
fn migrates_legacy_candidate_queue_with_creator_binding_and_marker() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let connection = Connection::open(&path).expect("legacy database");
    connection
        .execute_batch(
            "CREATE TABLE memory_candidates(
                   id TEXT PRIMARY KEY,observation_kind TEXT NOT NULL,content_type TEXT NOT NULL,
                   retention_tier TEXT NOT NULL,scope TEXT NOT NULL,project TEXT NOT NULL,
                   title TEXT NOT NULL,content TEXT NOT NULL,source TEXT NOT NULL,source_id TEXT NOT NULL,
                   dedupe_key TEXT,confidence REAL NOT NULL,importance REAL NOT NULL,sensitivity TEXT NOT NULL,
                   status TEXT NOT NULL,acl_json TEXT NOT NULL,provenance_json TEXT NOT NULL,
                   expires_at TEXT NOT NULL,rejection_reason TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                 CREATE UNIQUE INDEX idx_memory_candidates_project_dedupe
                   ON memory_candidates(project,dedupe_key) WHERE dedupe_key IS NOT NULL;",
        )
        .expect("legacy candidate schema");
    drop(connection);

    let store = Store::open(&path).expect("migrated store");
    let connection = store.connection.lock().expect("store lock");
    let has_creator = connection
        .prepare("PRAGMA table_info(memory_candidates)")
        .expect("candidate columns")
        .query_map([], |row| row.get::<_, String>(1))
        .expect("candidate column rows")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("candidate column names")
        .into_iter()
        .any(|column| column == "created_by");
    assert!(has_creator);
    assert_eq!(
        connection
            .query_row(
                "SELECT value FROM meta WHERE key='memory_candidates_schema'",
                [],
                |row| row.get::<_, String>(0),
            )
            .expect("schema marker"),
        "1"
    );
}
#[test]
fn candidate_classification_is_scoped_review_only_and_does_not_change_revision() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let mut canonical = crate::memory::MemoryInput {
        kind: "working".into(),
        project: "work".into(),
        title: candidate.title.clone(),
        content: candidate.content.clone(),
        source: "memory".into(),
        source_id: "canonical-1".into(),
        dedupe_key: None,
        confidence: 0.8,
        importance: 0.5,
        acl: vec!["work".into()],
        provenance: serde_json::json!({"source":"test"}),
        supersedes_id: None,
        valid_until: None,
    };
    let canonical_record = store.remember(&canonical).expect("canonical memory");
    let revision = store.memory_revision().expect("revision");
    let result = store
        .classify_memory_candidate(&candidate.id, "agent-a", &["work".into()], false)
        .expect("classification");
    assert_eq!(result.classification, "exact-duplicate");
    let canonical_id = canonical_record.id.clone();
    assert_eq!(result.supporting_memory_ids, vec![canonical_id.clone()]);
    assert_eq!(store.memory_revision().expect("stable revision"), revision);

    // A different project and an ACL-invisible record are never compared.
    canonical.project = "personal".into();
    canonical.acl = vec!["personal".into()];
    canonical.source_id = "personal-canonical".into();
    store.remember(&canonical).expect("out-of-scope memory");
    let result = store
        .classify_memory_candidate(&candidate.id, "agent-a", &["work".into()], false)
        .expect("scoped classification");
    assert_eq!(result.classification, "exact-duplicate");
    assert_eq!(result.supporting_memory_ids, vec![canonical_id]);
}

#[test]
fn consolidation_atomically_accepts_candidate_and_is_idempotent() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut input = candidate_input("work", Some("consolidate-1"));
    input.retention_tier = "durable".into();
    input.confidence = 0.95;
    input.importance = 0.9;
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        automatic_retention_release_authorized: true,
        ..Default::default()
    };
    let first = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("consolidation");
    assert_eq!(first.status, "accepted");
    let memory_id = first.memory_id.clone().expect("canonical memory");
    assert_eq!(
        store.memory(&memory_id).expect("memory").unwrap().source,
        "test"
    );
    assert_eq!(
        store
            .memory_candidate(&candidate.id)
            .expect("candidate")
            .unwrap()
            .status,
        "accepted"
    );
    let revision = store.memory_revision().expect("revision");
    let retry = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("idempotent retry");
    assert_eq!(retry.memory_id, Some(memory_id));
    assert_eq!(store.memory_revision().expect("stable revision"), revision);
}

#[test]
fn disabled_consolidation_keeps_candidate_pending_and_memory_unchanged() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let result = store
        .consolidate_memory_candidate(
            &candidate.id,
            &crate::consolidation::ConsolidationPolicy::default(),
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("disabled policy");
    assert_eq!(result.status, "review");
    assert!(result.memory_id.is_none());
    assert_eq!(store.memory_stats().expect("stats").total, 0);
    assert_eq!(
        store
            .memory_candidate(&candidate.id)
            .expect("candidate")
            .unwrap()
            .status,
        "pending"
    );
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    let approved = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            true,
        )
        .expect("explicit approval");
    assert_eq!(approved.status, "accepted");
    assert!(approved.memory_id.is_some());
}

#[test]
fn explicit_approval_cannot_promote_a_conflict_or_strand_a_running_job() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "work".into(),
            title: "Deployment".into(),
            content: "Deploy on Friday".into(),
            source: "test".into(),
            source_id: "canonical-deployment".into(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: vec!["work".into()],
            provenance: serde_json::json!({"test":true}),
            supersedes_id: None,
            valid_until: None,
        })
        .expect("canonical memory");
    let mut input = candidate_input("work", Some("deployment-conflict"));
    input.retention_tier = "durable".into();
    input.title = "Deployment".into();
    input.content = "Do not deploy on Friday".into();
    input.confidence = 0.95;
    input.importance = 0.9;
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    let first = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("review");
    assert_eq!(first.decision.decision, ConsolidationDecision::Review);
    let approved = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            true,
        )
        .expect("approval remains review-only");
    assert_eq!(approved.status, "paused");
    assert!(approved.memory_id.is_none());
    assert_eq!(
        store
            .memory_candidate(&candidate.id)
            .expect("candidate")
            .unwrap()
            .status,
        "pending"
    );
}

#[test]
fn candidate_terminal_state_closes_jobs_and_legacy_policy_keys_migrate() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("schedule review");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_consolidation_jobs SET policy_version=?2 WHERE candidate_id=?1",
                params![candidate.id, policy.version],
            )
            .expect("legacy key");
    }
    let migrated = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("migrated retry");
    assert_eq!(migrated.status, "review");
    assert!(
        store
            .cancel_memory_candidate_scoped(&candidate.id, "agent-a", &["work".into()], false,)
            .expect("cancel candidate")
    );
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| row.get(0),
        )
        .expect("job count");
    let current_status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs
                 WHERE candidate_id=?1 AND policy_version=?2",
            params![candidate.id, policy.identity().unwrap()],
            |row| row.get(0),
        )
        .expect("current job");
    let legacy_status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs
                 WHERE candidate_id=?1 AND policy_version=?2",
            params![candidate.id, policy.version],
            |row| row.get(0),
        )
        .expect("legacy job");
    assert_eq!(count, 2);
    assert_eq!(current_status, "cancelled");
    assert_eq!(legacy_status, "cancelled");
}

#[test]
fn legacy_terminal_job_remains_idempotent_without_policy_relabeling() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("review job");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_consolidation_jobs
                     SET policy_version=?2,status='complete',attempts=1
                     WHERE candidate_id=?1",
                params![candidate.id, policy.version],
            )
            .expect("legacy terminal job");
        connection
            .execute(
                "UPDATE memory_candidates SET status='accepted' WHERE id=?1",
                [&candidate.id],
            )
            .expect("accepted candidate");
    }
    let result = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("legacy idempotent return");
    assert_eq!(result.status, "complete");
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| row.get(0),
        )
        .expect("job count");
    assert_eq!(count, 1);
}

#[test]
fn paused_consolidation_jobs_can_resume_without_losing_policy_identity() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("review job");
    assert_eq!(store.resume_memory_consolidation().expect("resume"), 1);
    assert_eq!(store.pause_memory_consolidation().expect("pause"), 1);
    assert_eq!(store.resume_memory_consolidation().expect("resume"), 1);
    let connection = store.connection.lock().expect("store lock");
    let (status, policy_version): (String, String) = connection
        .query_row(
            "SELECT status,policy_version FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("job status");
    assert_eq!(status, "queued");
    assert_eq!(policy_version, policy.identity().expect("policy identity"));
}

#[test]
fn persistent_consumer_reconciles_a_terminal_candidate_job() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("review job");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_consolidation_jobs SET status='running' WHERE candidate_id=?1",
                [&candidate.id],
            )
            .expect("running job");
        connection
            .execute(
                "UPDATE memory_candidates SET status='accepted' WHERE id=?1",
                [&candidate.id],
            )
            .expect("accepted candidate");
    }

    let outcomes = store
        .process_pending_memory_consolidation(
            &policy,
            "owner",
            &["*".into()],
            true,
            policy.max_queue,
        )
        .expect("recover queue");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "cancelled");
    let connection = store.connection.lock().expect("store lock");
    let status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| row.get(0),
        )
        .expect("job status");
    assert_eq!(status, "cancelled");
}

#[test]
fn discard_classification_atomically_rejects_the_candidate() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut input = candidate_input("work", None);
    input.retention_tier = "durable".into();
    input.content = "x".into();
    input.confidence = 0.1;
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };

    let outcome = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("reject candidate");
    assert_eq!(outcome.status, "rejected");
    assert_eq!(outcome.decision.decision, ConsolidationDecision::Reject);
    assert_eq!(
        store
            .memory_candidate(&candidate.id)
            .expect("candidate")
            .expect("candidate row")
            .status,
        "rejected"
    );
    assert_eq!(store.memory_stats().expect("memory stats").total, 0);
}

#[test]
fn persistent_consumer_recovers_an_explicit_approval() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut input = candidate_input("work", None);
    input.retention_tier = "durable".into();
    input.confidence = 0.2;
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("pause for review");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_consolidation_jobs
                     SET decision='approve',status='running' WHERE candidate_id=?1",
                [&candidate.id],
            )
            .expect("simulate approved crash");
    }

    let outcomes = store
        .process_pending_memory_consolidation(&policy, "agent-a", &["work".into()], true, 10)
        .expect("recover approval");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "accepted");
}

#[test]
fn policy_changes_cancel_stale_jobs_before_scheduling() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let first_policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &first_policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("first policy");
    let mut second_policy = first_policy.clone();
    second_policy.auto_retain_min_importance = 0.7;
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &second_policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("second policy");

    let connection = store.connection.lock().expect("store lock");
    let stale_status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs WHERE policy_version=?1",
            [first_policy.identity().expect("first identity")],
            |row| row.get(0),
        )
        .expect("stale job");
    assert_eq!(stale_status, "cancelled");
}

#[test]
fn legacy_terminal_outcome_also_reconciles_a_current_running_job() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("current job");
    {
        let connection = store.connection.lock().expect("store lock");
        connection
            .execute(
                "UPDATE memory_consolidation_jobs SET status='running' WHERE candidate_id=?1",
                [&candidate.id],
            )
            .expect("running current job");
        connection
            .execute(
                "INSERT INTO memory_consolidation_jobs(
                       id,candidate_id,policy_version,classification,decision,status,priority,
                       attempts,last_error,memory_id,created_at,updated_at)
                     SELECT ?2,candidate_id,?3,classification,decision,'complete',priority,
                       1,NULL,NULL,created_at,updated_at
                     FROM memory_consolidation_jobs WHERE candidate_id=?1",
                params![candidate.id, "legacy-terminal", policy.version],
            )
            .expect("legacy terminal job");
        connection
            .execute(
                "UPDATE memory_candidates SET status='accepted' WHERE id=?1",
                [&candidate.id],
            )
            .expect("terminal candidate");
    }

    let outcomes = store
        .process_pending_memory_consolidation(&policy, "owner", &["*".into()], true, 10)
        .expect("recover jobs");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "complete");
    let connection = store.connection.lock().expect("store lock");
    let current_status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs WHERE candidate_id=?1 AND policy_version=?2",
            params![candidate.id, policy.identity().expect("policy identity")],
            |row| row.get(0),
        )
        .expect("current status");
    assert_eq!(current_status, "cancelled");
}

#[test]
fn terminal_candidate_without_a_job_gets_idempotent_lifecycle_history() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let candidate = store
        .propose_memory_candidate(
            &candidate_input("work", None),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("candidate");
    assert!(
        store
            .cancel_memory_candidate_scoped(&candidate.id, "agent-a", &["work".into()], false,)
            .expect("cancel candidate")
    );
    let policy = crate::consolidation::ConsolidationPolicy::default();

    let first = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("terminal outcome");
    let retry = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("idempotent terminal outcome");
    assert_eq!(first.status, "dead-letter");
    assert_eq!(retry.status, "dead-letter");
    // Audit rows are buffered; write them before counting table rows.
    store.flush_audit().expect("flush audit");
    let connection = store.connection.lock().expect("store lock");
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| row.get(0),
        )
        .expect("job count");
    assert_eq!(count, 1);
    let audit_count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action='memory.consolidation.reconcile' AND outcome='dead-letter'",
            [],
            |row| row.get(0),
        )
        .expect("audit count");
    assert_eq!(audit_count, 2);
}

#[test]
fn policy_supersession_cannot_cancel_an_unrelated_candidate_job() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let first = store
        .propose_memory_candidate(
            &candidate_input("work", Some("first-policy-job")),
            "agent-a",
            &["work".into()],
            false,
        )
        .expect("first candidate");
    let second = store
        .propose_memory_candidate(
            &candidate_input("personal", Some("second-policy-job")),
            "agent-b",
            &["personal".into()],
            false,
        )
        .expect("second candidate");
    let first_policy = crate::consolidation::ConsolidationPolicy::default();
    store
        .consolidate_memory_candidate(
            &first.id,
            &first_policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("first job");
    store
        .consolidate_memory_candidate(
            &second.id,
            &first_policy,
            "agent-b",
            &["personal".into()],
            false,
            false,
        )
        .expect("second job");
    let mut changed_policy = first_policy.clone();
    changed_policy.auto_retain_min_importance = 0.7;
    store
        .consolidate_memory_candidate(
            &first.id,
            &changed_policy,
            "agent-a",
            &["work".into()],
            false,
            false,
        )
        .expect("replace first policy");

    let connection = store.connection.lock().expect("store lock");
    let second_status: String = connection
        .query_row(
            "SELECT status FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&second.id],
            |row| row.get(0),
        )
        .expect("second job status");
    assert_eq!(second_status, "paused");
}

#[test]
fn encoded_cosine_matches_decoded_cosine_bit_for_bit() {
    let query = [0.25_f32, -1.5, 3.0, 0.125, 7.75];
    let query_norm = embedding_norm(&query);
    for stored in [
        vec![1.0_f32, 2.0, -3.0, 0.5, 0.0],
        vec![-0.333, 0.1, 9.0, -2.5, 1e-7],
        vec![0.0; 5],
    ] {
        let encoded = encode_embedding(&stored);
        assert_eq!(
            cosine_with_encoded(&query, query_norm, &encoded)
                .expect("valid blob")
                .to_bits(),
            cosine(&query, &stored).to_bits()
        );
    }
    // Long enough for the eight-lane body plus a tail.
    let query = (0..21)
        .map(|index| (index as f32 * 0.37).sin())
        .collect::<Vec<_>>();
    let query_norm = embedding_norm(&query);
    for stored in [
        (0..21)
            .map(|index| (index as f32 * 1.13).cos())
            .collect::<Vec<_>>(),
        query.clone(),
        vec![0.0; 21],
    ] {
        let encoded = encode_embedding(&stored);
        assert_eq!(
            cosine_with_encoded(&query, query_norm, &encoded)
                .expect("valid blob")
                .to_bits(),
            cosine(&query, &stored).to_bits()
        );
    }
    assert_eq!(
        cosine_with_encoded(&query, query_norm, &encode_embedding(&[1.0, 2.0])).expect("valid"),
        0.0,
        "dimension mismatch scores zero like the decoded path"
    );
    assert!(cosine_with_encoded(&query, query_norm, &[0, 0, 0]).is_err());
}

#[test]
fn semantic_candidates_are_acl_scoped_ranked_and_bounded() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut restricted = document("restricted", "restricted");
    restricted.acl = vec!["finance".into()];
    store
        .upsert(&restricted, &[("restricted".into(), vec![1.0, 0.0])])
        .expect("insert restricted");
    for (source_id, embedding) in [("near", vec![0.9, 0.1]), ("far", vec![0.0, 1.0])] {
        store
            .upsert(
                &document(source_id, source_id),
                &[(source_id.into(), embedding)],
            )
            .expect("insert public");
    }
    let source_ids = |candidates: Vec<(String, f32)>| {
        let ids = candidates.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        let by_id = store
            .chunks_by_ids(&ids)
            .expect("chunks")
            .into_iter()
            .map(|chunk| (chunk.id, chunk.source_id))
            .collect::<HashMap<_, _>>();
        ids.iter().map(|id| by_id[id].clone()).collect::<Vec<_>>()
    };

    let engineering = store
        .semantic_ids_scoped(&[1.0, 0.0], None, None, 5, &["engineering".into()])
        .expect("engineering candidates");
    assert_eq!(source_ids(engineering), ["near", "far"]);

    let finance = store
        .semantic_ids_scoped(&[1.0, 0.0], None, None, 2, &["finance".into()])
        .expect("finance candidates");
    assert_eq!(source_ids(finance), ["restricted", "near"]);

    assert!(
        store
            .semantic_ids_scoped(&[1.0, 0.0], None, None, 0, &["*".into()])
            .expect("empty limit")
            .is_empty()
    );
}

#[test]
fn metadata_references_match_ascii_case_and_preserve_sorted_distinct_targets() {
    let metadata = serde_json::json!({
        "extraction": [{"pArEnT_uRi": "z"}, {"rEfS": ["b", "a", "b"]}],
        "UrL": {"nested": "A"},
        "lİnk": "non-ASCII",
        "url_suffix": "partial",
        "related ": "trailing space",
    });
    assert_eq!(metadata_reference_strings(&metadata), ["A", "a", "b", "z"]);
}

#[test]
fn graph_links_resolve_every_reference_form_in_both_directions() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let with = |source_id: &str, uri: Option<&str>, links: &[&str]| {
        let mut value = document(source_id, source_id);
        value.uri = uri.map(str::to_string);
        value.metadata = serde_json::json!({ "links": links });
        value
    };
    let target_by_id = with("by-id", None, &[]);
    let target_id = stable_id("test", "by-id");
    let documents = [
        with(
            "hub",
            Some("https://example.test/hub"),
            &[&target_id, "by-source-id", "https://example.test/by-uri"],
        ),
        target_by_id,
        with("by-source-id", None, &[]),
        with("by-uri", Some("https://example.test/by-uri"), &[]),
        with("inbound", None, &["https://example.test/hub"]),
    ];
    for value in &documents {
        store.upsert(value, &[]).expect("insert document");
    }
    let mut other_project = with("other-project", None, &["hub"]);
    other_project.project = "elsewhere".into();
    store
        .upsert(&other_project, &[])
        .expect("insert other project");

    let hub = stable_id("test", "hub");
    let links = store
        .graph_document_links_scoped(std::slice::from_ref(&hub), &["*".into()], 100)
        .expect("graph links");
    let mut pairs = links
        .iter()
        .map(|link| {
            (
                link.source.source_id.as_str(),
                link.target.source_id.as_str(),
            )
        })
        .collect::<Vec<_>>();
    pairs.sort_unstable();
    assert_eq!(
        pairs,
        [
            ("hub", "by-id"),
            ("hub", "by-source-id"),
            ("hub", "by-uri"),
            ("inbound", "hub"),
        ]
    );
}

#[test]
fn writer_uses_wal_with_normal_sync_and_falls_back_to_full_without_wal() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let writer = store.writer();
    let journal: String = writer
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("journal mode");
    let synchronous: i64 = writer
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .expect("synchronous");
    assert_eq!(journal, "wal");
    assert_eq!(synchronous, 1, "NORMAL under WAL");
    drop(writer);

    // An in-memory database cannot use WAL, so NORMAL would be unsafe there.
    let memory = Connection::open_in_memory().expect("in-memory database");
    configure_durability(&memory).expect("configure durability");
    let synchronous: i64 = memory
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .expect("synchronous");
    assert_eq!(synchronous, 2, "FULL without WAL");
}

#[test]
fn a_panic_holding_the_writer_rolls_back_and_the_store_keeps_working() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let panicking = store.clone();
    let outcome = std::thread::spawn(move || {
        let writer = panicking.writer();
        writer
            .execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO meta(key,value) VALUES('half-written','yes');",
            )
            .expect("open a write transaction");
        panic!("simulated handler panic while holding the writer");
    })
    .join();
    assert!(outcome.is_err(), "the thread panicked");
    assert!(store.connection.is_poisoned());

    // The next caller recovers instead of panicking, and the transaction the
    // panic left open is rolled back rather than committed.
    store
        .upsert(&document("after-panic", "still writable"), &[])
        .expect("write after recovery");
    assert!(
        !store.connection.is_poisoned(),
        "recovery clears the poison"
    );
    let leftover: Option<String> = store
        .reader()
        .query_row(
            "SELECT value FROM meta WHERE key='half-written'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("read meta");
    assert_eq!(leftover, None);
    assert!(
        store
            .document_scoped(&stable_id("test", "after-panic"), &["*".into()], 1_000)
            .expect("read after recovery")
            .is_some()
    );
}

#[test]
fn a_panic_holding_a_reader_does_not_take_reads_down() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(&document("readable", "content"), &[])
        .expect("insert document");
    for _ in 0..store.readers.len() {
        let panicking = store.clone();
        let _ = std::thread::spawn(move || {
            let _reader = panicking.reader();
            panic!("simulated panic while holding a reader");
        })
        .join();
    }
    for _ in 0..store.readers.len() * 2 {
        assert!(
            store
                .document_scoped(&stable_id("test", "readable"), &["*".into()], 1_000)
                .expect("read after reader panics")
                .is_some()
        );
    }
}

#[test]
fn reads_do_not_wait_for_the_writer_and_see_its_commits() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .upsert(&document("committed", "visible"), &[])
        .expect("insert document");
    assert!((2..=4).contains(&store.readers.len()));

    // Hold the writer mid-transaction, as a long sync batch does. Reads must
    // still complete, from the last committed snapshot.
    let writer = store.writer();
    writer
        .execute_batch(
            "BEGIN IMMEDIATE;
             UPDATE documents SET title='uncommitted' WHERE source_id='committed';",
        )
        .expect("open a write transaction");
    let reading = store.clone();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let detail = reading
            .document_scoped(&stable_id("test", "committed"), &["*".into()], 1_000)
            .expect("read while the writer is busy")
            .expect("document");
        // Every search, graph and answer request reads the corpus revision
        // and the caches first; readiness reads the public ACL summary.
        reading.corpus_revision().expect("revision");
        reading.cached_query("absent", 60).expect("answer cache");
        reading
            .cached_embedding("model", "absent")
            .expect("embedding cache");
        reading.public_acl_summary().expect("acl summary");
        reading.meta_get("absent").expect("meta");
        let _ = sent.send(detail.summary.title);
    });
    let title = received
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("a read finished while the writer was held");
    assert_eq!(title, "committed");
    writer.execute_batch("COMMIT").expect("commit");
    drop(writer);
    let detail = store
        .document_scoped(&stable_id("test", "committed"), &["*".into()], 1_000)
        .expect("read after commit")
        .expect("document");
    assert_eq!(detail.summary.title, "uncommitted");

    // Two readers can be held at once.
    let first = store.reader();
    let second = store.reader();
    assert!(!std::ptr::eq(&*first, &*second));
}

#[test]
fn cache_hits_are_buffered_off_the_write_path_and_flushed_on_drop() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .cache_embedding("model", "text", &[0.5, 0.5])
        .expect("cache embedding");
    store.cache_query("key", "answer", 8).expect("cache query");
    let data_version = |store: &Store| -> i64 {
        store
            .reader()
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .expect("data version")
    };
    let stored_hits = |store: &Store| -> (i64, i64) {
        let connection = store.reader();
        (
            connection
                .query_row("SELECT hits FROM embedding_cache", [], |row| row.get(0))
                .expect("embedding hits"),
            connection
                .query_row("SELECT hits FROM query_cache", [], |row| row.get(0))
                .expect("query hits"),
        )
    };
    let before = data_version(&store);
    for _ in 0..3 {
        assert!(
            store
                .cached_embedding("model", "text")
                .expect("hit")
                .is_some()
        );
        assert!(store.cached_query("key", 60).expect("hit").is_some());
    }
    // Hits neither commit nor invalidate other connections' snapshots, but
    // this process still reports them.
    assert_eq!(data_version(&store), before);
    assert_eq!(stored_hits(&store), (0, 0));
    let stats = store.stats().expect("stats");
    assert_eq!((stats.embedding_cache_hits, stats.query_cache_hits), (3, 3));

    let clone = store.clone();
    drop(store);
    assert_eq!(stored_hits(&clone), (0, 0), "a live clone keeps the buffer");
    drop(clone);
    let reopened = Store::open(&path).expect("reopen store");
    assert_eq!(stored_hits(&reopened), (3, 3));
    let stats = reopened.stats().expect("stats");
    assert_eq!((stats.embedding_cache_hits, stats.query_cache_hits), (3, 3));
}

#[test]
fn buffered_hits_reach_the_lru_before_a_prune() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .cache_embedding("model", "old", &[1.0])
        .expect("cache old");
    std::thread::sleep(std::time::Duration::from_millis(5));
    store
        .cache_embedding("model", "new", &[1.0])
        .expect("cache new");
    std::thread::sleep(std::time::Duration::from_millis(5));
    // The older entry is used again, so the prune must evict the other one.
    assert!(
        store
            .cached_embedding("model", "old")
            .expect("hit")
            .is_some()
    );
    assert_eq!(store.prune_embedding_cache(1).expect("prune"), 1);
    assert!(
        store
            .cached_embedding("model", "old")
            .expect("kept")
            .is_some()
    );
    assert!(
        store
            .cached_embedding("model", "new")
            .expect("evicted")
            .is_none()
    );
}

fn fts_memory_input(title: &str, content: &str, dedupe_key: &str) -> crate::memory::MemoryInput {
    crate::memory::MemoryInput {
        kind: "preference".into(),
        project: "work".into(),
        title: title.into(),
        content: content.into(),
        source: "agent".into(),
        source_id: "session-fts".into(),
        dedupe_key: Some(dedupe_key.into()),
        confidence: 0.9,
        importance: 0.8,
        acl: vec!["work".into()],
        provenance: serde_json::json!({}),
        supersedes_id: None,
        valid_until: None,
    }
}

/// (FTS rows, FTS rows whose rowid does not name the same chunk, chunks).
fn chunk_fts_alignment(connection: &Connection) -> (i64, i64, i64) {
    connection
        .query_row(
            "SELECT (SELECT count(*) FROM chunks_fts),
                    (SELECT count(*) FROM chunks_fts f
                     WHERE NOT EXISTS(SELECT 1 FROM chunks c
                                      WHERE c.rowid=f.rowid AND c.id=f.chunk_id)),
                    (SELECT count(*) FROM chunks)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("chunk FTS alignment")
}

/// (FTS rows, FTS rows whose rowid does not name the same memory).
fn memory_fts_alignment(connection: &Connection) -> (i64, i64) {
    connection
        .query_row(
            "SELECT (SELECT count(*) FROM memories_fts),
                    (SELECT count(*) FROM memories_fts f
                     WHERE NOT EXISTS(SELECT 1 FROM memories m
                                      WHERE m.rowid=f.rowid AND m.id=f.memory_id))",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("memory FTS alignment")
}

#[test]
fn chunk_fts_rows_share_chunk_rowids_through_replace_and_reconcile() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let three = vec![
        ("alpha first".to_string(), vec![0.1, 0.2]),
        ("alpha second".to_string(), vec![0.2, 0.1]),
        ("alpha third".to_string(), vec![0.3, 0.1]),
    ];
    store
        .upsert(&document("a", "alpha"), &three)
        .expect("upsert a");
    store
        .upsert(
            &document("b", "beta"),
            &[("beta only".to_string(), vec![0.1, 0.1])],
        )
        .expect("upsert b");
    assert_eq!(chunk_fts_alignment(&store.writer()), (4, 0, 4));

    // Replacing a document's chunks removes exactly its old FTS rows.
    store
        .upsert(
            &document("a", "alpha revised"),
            &[("gamma replacement".to_string(), vec![0.1, 0.2])],
        )
        .expect("replace a");
    assert_eq!(chunk_fts_alignment(&store.writer()), (2, 0, 2));
    let stale: i64 = store
        .writer()
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'alpha'",
            [],
            |row| row.get(0),
        )
        .expect("stale rows");
    assert_eq!(stale, 0);

    // Structured upserts and reconcile deletions keep the same invariant.
    let specs = crate::chunking::chunk_document(&document("b", "beta structured text"));
    let structured = specs
        .into_iter()
        .map(|spec| (spec, vec![0.1, 0.1]))
        .collect::<Vec<_>>();
    store
        .upsert_structured(&document("b", "beta structured text"), &structured)
        .expect("structured b");
    let (fts, misaligned, chunks) = chunk_fts_alignment(&store.writer());
    assert_eq!((fts, misaligned), (chunks, 0));
    store
        .reconcile("test", "demo", &["a".to_string()])
        .expect("reconcile");
    assert_eq!(chunk_fts_alignment(&store.writer()), (1, 0, 1));

    // Reconcile removes several documents whose chunk rowids interleave
    // with the survivors' and come back in no particular order.
    for (index, source_id) in ["c", "d", "e", "f", "g"].iter().enumerate() {
        store
            .upsert(
                &document(source_id, "omega"),
                &[
                    (format!("omega {index} one"), vec![0.1, 0.2]),
                    (format!("omega {index} two"), vec![0.2, 0.1]),
                ],
            )
            .expect("upsert");
    }
    store
        .reconcile(
            "test",
            "demo",
            &["a".to_string(), "d".to_string(), "f".to_string()],
        )
        .expect("reconcile several");
    assert_eq!(chunk_fts_alignment(&store.writer()), (5, 0, 5));
    let omega = store
        .lexical_ids("omega", None, None, 20)
        .expect("lexical after reconcile");
    assert_eq!(omega.len(), 4, "{omega:?}");

    // The delete is a rowid lookup, not a scan of the UNINDEXED chunk_id.
    let plan = store
        .writer()
        .prepare("EXPLAIN QUERY PLAN DELETE FROM chunks_fts WHERE rowid=?1 AND chunk_id=?2")
        .expect("plan")
        .query_map(["x", "y"], |row| row.get::<_, String>(3))
        .expect("plan rows")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("plan rows");
    assert!(
        plan.iter()
            .any(|step| step.contains("chunks_fts VIRTUAL TABLE INDEX 0:=")),
        "{plan:?}"
    );
}

#[test]
fn memory_fts_rows_follow_memory_rowids_through_update_and_retraction() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let first = store
        .remember(&fts_memory_input("Release", "ship notes weekly", "fts-a"))
        .expect("remember a");
    store
        .remember(&fts_memory_input("Other", "keep other memory", "fts-b"))
        .expect("remember b");
    // Same dedupe key: the memory is updated in place and re-indexed.
    let updated = store
        .remember(&fts_memory_input("Release", "ship notes monthly", "fts-a"))
        .expect("update a");
    assert_eq!(first.id, updated.id);
    assert_eq!(memory_fts_alignment(&store.writer()), (2, 0));
    let weekly: i64 = store
        .writer()
        .query_row(
            "SELECT count(*) FROM memories_fts WHERE memories_fts MATCH 'weekly'",
            [],
            |row| row.get(0),
        )
        .expect("stale memory text");
    assert_eq!(weekly, 0);
    assert!(store.forget_memory(&first.id).expect("retract"));
    assert_eq!(memory_fts_alignment(&store.writer()), (1, 0));
}

#[test]
fn fts_rowid_migration_rekeys_legacy_rows_and_drops_orphans() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .upsert(
            &document("a", "alpha"),
            &[
                ("alpha one".to_string(), vec![0.1, 0.2]),
                ("alpha two".to_string(), vec![0.2, 0.1]),
            ],
        )
        .expect("upsert a");
    store
        .upsert(
            &document("b", "beta"),
            &[("beta one".to_string(), vec![0.1, 0.1])],
        )
        .expect("upsert b");
    let memory = store
        .remember(&fts_memory_input(
            "Legacy",
            "legacy memory text",
            "fts-legacy",
        ))
        .expect("remember");
    drop(store);

    // Rebuild both indexes the way older binaries wrote them: rowids chosen
    // by FTS5, unrelated to the source rows, plus an orphaned row.
    let connection = Connection::open(&path).expect("raw connection");
    connection
        .execute_batch(
            "CREATE TEMP TABLE saved_chunks AS SELECT chunk_id,title,content FROM chunks_fts;
             CREATE TEMP TABLE saved_memories AS SELECT memory_id,title,content FROM memories_fts;
             DELETE FROM chunks_fts;
             DELETE FROM memories_fts;
             INSERT INTO chunks_fts(rowid,chunk_id,title,content) VALUES(900,'orphan:0','x','orphan text');
             INSERT INTO chunks_fts(chunk_id,title,content) SELECT * FROM saved_chunks ORDER BY chunk_id DESC;
             INSERT INTO memories_fts(rowid,memory_id,title,content) VALUES(700,'gone','x','orphan memory');
             INSERT INTO memories_fts(memory_id,title,content) SELECT * FROM saved_memories;
             DELETE FROM meta WHERE key='fts_rowids_schema';",
        )
        .expect("simulate legacy FTS rowids");
    let (fts, misaligned, _) = chunk_fts_alignment(&connection);
    assert_eq!(fts, 4);
    assert!(misaligned > 0);
    drop(connection);

    let store = Store::open(&path).expect("migrate");
    assert_eq!(chunk_fts_alignment(&store.writer()), (3, 0, 3));
    assert_eq!(memory_fts_alignment(&store.writer()), (1, 0));
    let hits = store
        .lexical_ids_scoped("alpha", Some("demo"), None, 10, &["*".into()])
        .expect("lexical search after migration");
    assert_eq!(hits.len(), 2);

    // Rowid-based maintenance now removes the migrated rows.
    store
        .upsert(
            &document("a", "alpha new"),
            &[("delta".to_string(), vec![0.1, 0.2])],
        )
        .expect("replace a");
    assert_eq!(chunk_fts_alignment(&store.writer()), (2, 0, 2));
    assert!(store.forget_memory(&memory.id).expect("retract"));
    assert_eq!(memory_fts_alignment(&store.writer()), (0, 0));
    drop(store);

    // The migration is recorded and does not run again.
    let store = Store::open(&path).expect("reopen");
    assert_eq!(
        store
            .meta_get("fts_rowids_schema")
            .expect("marker")
            .as_deref(),
        Some("1")
    );
    assert_eq!(chunk_fts_alignment(&store.writer()), (2, 0, 2));
    drop(store);

    // An older binary appends an FTS row under a fresh rowid after the
    // migration ran: the next open notices and re-keys again.
    let connection = Connection::open(&path).expect("raw connection");
    connection
        .execute_batch(
            "DELETE FROM chunks_fts;
             INSERT INTO chunks_fts(rowid,chunk_id,title,content)
               SELECT rowid+1000,id,'alpha new',content FROM chunks;",
        )
        .expect("simulate an older binary's insert");
    drop(connection);
    let store = Store::open(&path).expect("re-key");
    assert_eq!(chunk_fts_alignment(&store.writer()), (2, 0, 2));
}

#[test]
fn audit_rows_are_buffered_off_the_writer_and_flushed_for_reads_and_drop() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let stored_rows = || -> i64 {
        Connection::open(&path)
            .expect("raw connection")
            .query_row("SELECT count(*) FROM audit_events", [], |row| row.get(0))
            .expect("count audit rows")
    };
    // The writer is busy (held here), yet recording does not block or fail.
    {
        let _writer = store.writer();
        for index in 0..5 {
            assert!(
                store
                    .record_audit("agent", "search", None, None, "ok", Some(index), 1, 3)
                    .expect("record audit")
            );
        }
    }
    assert_eq!(stored_rows(), 0, "a request must not commit its audit row");
    // Only the newest `max_events` rows are kept while queued.
    assert_eq!(store.audit.pending_len(), 3);

    let events = store.audit_events(10).expect("audit events");
    assert_eq!(
        events
            .iter()
            .map(|event| event.result_count)
            .collect::<Vec<_>>(),
        vec![Some(4), Some(3), Some(2)]
    );
    assert_eq!(stored_rows(), 3);

    // Rows queued after a read reach the export and survive drop.
    store
        .record_audit("agent", "answer", None, None, "ok", Some(9), 1, 3)
        .expect("record audit");
    let export = store.audit_events_for_export(10).expect("export");
    assert_eq!(export.last().and_then(|event| event.result_count), Some(9));
    assert_eq!(export.len(), 3);
    store
        .record_audit("agent", "answer", None, None, "ok", Some(10), 1, 3)
        .expect("record audit");
    drop(store);
    assert_eq!(stored_rows(), 3);
    let reopened = Store::open(&path).expect("reopen");
    assert_eq!(
        reopened.audit_events(1).expect("events")[0].result_count,
        Some(10)
    );
}

#[test]
fn a_due_audit_flush_runs_on_the_blocking_pool_inside_a_runtime() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .build()
        .expect("runtime");
    runtime.block_on({
        let store = store.clone();
        async move {
            tokio::spawn(async move {
                for index in 0..AUDIT_TEST_ROWS {
                    store
                        .record_audit("agent", "search", None, None, "ok", Some(index), 1, 10_000)
                        .expect("record audit");
                }
            })
            .await
            .expect("worker task")
        }
    });
    // The 256th row queues a flush on the blocking pool; it lands without
    // any explicit flush.
    let started = std::time::Instant::now();
    while store.audit.pending_len() > 0 {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "queued audit flush never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(runtime);
    let stored: i64 = Connection::open(&path)
        .expect("raw connection")
        .query_row("SELECT count(*) FROM audit_events", [], |row| row.get(0))
        .expect("count");
    assert_eq!(stored, AUDIT_TEST_ROWS as i64);
}

const AUDIT_TEST_ROWS: usize = 256;

#[test]
fn ensure_fingerprint_does_not_write_once_the_generation_is_recorded() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store.ensure_fingerprint("model:a").expect("record");
    // Another process holds the write lock: a matching check must not wait
    // for it (the old INSERT OR IGNORE timed out here after 5 s).
    let other = Connection::open(&path).expect("raw connection");
    other.execute_batch("BEGIN IMMEDIATE").expect("write lock");
    let started = std::time::Instant::now();
    store
        .ensure_fingerprint("model:a")
        .expect("matching generation");
    store
        .ensure_managed_fingerprint("model:a")
        .expect("matching managed generation remains read-only");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(store.ensure_fingerprint("model:b").is_err());
    assert!(store.ensure_managed_fingerprint("model:b").is_err());
    other.execute_batch("ROLLBACK").expect("release");
}

#[test]
fn audit_rows_do_not_invalidate_status_statistics_per_request() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.stats().expect("prime stats");
    let computations = stats_computations(&store);
    for _ in 0..10 {
        store
            .record_audit("agent", "search", None, None, "ok", None, 1, 1_000)
            .expect("record audit");
        store.stats().expect("cached stats");
    }
    assert_eq!(stats_computations(&store), computations);
}

#[test]
fn pure_reads_do_not_need_the_writer_connection() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let doc = document("reads", "reader pool content");
    store
        .upsert(&doc, &[("reader pool content".to_string(), vec![0.1, 0.2])])
        .expect("upsert");
    store
        .record_audit("agent", "search", None, None, "ok", None, 1, 10)
        .expect("record audit");
    store.audit_events(1).expect("flush audit");
    // Holding the writer here would deadlock any read that still used it.
    let _writer = store.writer();
    assert!(!store.needs_update(&doc).expect("needs_update"));
    assert!(
        store
            .needs_structured_update(&doc)
            .expect("needs_structured_update")
    );
    assert_eq!(
        store
            .all_chunks(Some("demo"), None)
            .expect("all chunks")
            .len(),
        1
    );
    assert_eq!(
        store
            .embedding_rebuild_chunks(None, 10)
            .expect("rebuild page")
            .len(),
        1
    );
    store
        .code_relations(
            "missing",
            Some("demo"),
            &["*".into()],
            RelationQuery::Neighborhood,
            1,
            None,
            10,
        )
        .expect("code relations");
    assert_eq!(store.audit_events_for_export(10).expect("export").len(), 1);
    store.integrity_check().expect("integrity check");
    let backup = directory.path().join("backup.sqlite3");
    store.backup(&backup).expect("backup from a reader");
    Store::verify(&backup).expect("verify backup");
}

#[track_caller]
fn assert_tenant_document_count(store: &Store, expected: u64) {
    let writer = store.writer();
    let actual: u64 = sync_state::tenant_document_count(&writer).expect("tenant count");
    let counted: i64 = writer
        .query_row("SELECT count(*) FROM documents", [], |row| row.get(0))
        .expect("count");
    assert_eq!(actual, counted.unsigned_abs(), "tenant.documents drifted");
    assert_eq!(actual, expected);
}

#[test]
fn tenant_document_count_stays_exact_through_adds_updates_and_deletes() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .upsert(&document("early", "before the markers"), &[])
        .expect("early");
    store.meta_set("tenant.max_documents", "6").expect("quota");
    store
        .meta_set("tenant.storage_quota_bytes", "100000")
        .expect("quota");
    // The first check counts the table once.
    store.upsert(&document("a", "alpha"), &[]).expect("a");
    assert_tenant_document_count(&store, 2);
    store
        .upsert(&document("a", "alpha two"), &[])
        .expect("update");
    assert_tenant_document_count(&store, 2);
    let structured = document("s", "# One\nalpha\n\n# Two\nbeta");
    let specs = crate::chunking::chunk_document(&structured)
        .into_iter()
        .map(|spec| (spec, vec![0.0_f32, 1.0]))
        .collect::<Vec<_>>();
    store
        .upsert_structured(&structured, &specs)
        .expect("structured");
    let imported = document("p", "one");
    store
        .upsert_preserving_project(&imported, &[("one".into(), vec![1.0, 1.0])])
        .expect("import");
    store
        .upsert_preserving_project(&imported, &[("two".into(), vec![1.0, 1.0])])
        .expect("reimport");
    assert_tenant_document_count(&store, 4);
    // A refused write changes nothing.
    store.upsert(&document("b", "b"), &[]).expect("b");
    store.upsert(&document("c", "c"), &[]).expect("c");
    assert!(store.upsert(&document("d", "d"), &[]).is_err());
    assert_tenant_document_count(&store, 6);
    store
        .reconcile("test", "demo", &["a".into(), "s".into(), "c".into()])
        .expect("reconcile");
    assert_tenant_document_count(&store, 3);
    store.reconcile("test", "demo", &[]).expect("reconcile all");
    assert_tenant_document_count(&store, 0);
    store.upsert(&document("d", "d"), &[]).expect("room again");
    assert_tenant_document_count(&store, 1);
    // A writer that bypasses the count (an older binary, raw SQL) is
    // corrected when the store is next opened.
    store
        .writer()
        .execute("DELETE FROM documents", [])
        .expect("raw delete");
    drop(store);
    let store = Store::open(&path).expect("reopen");
    assert_tenant_document_count(&store, 0);
    let stored: Option<String> = store.meta_get("tenant.documents").expect("meta");
    assert_eq!(stored.as_deref(), Some("0"));
}

#[test]
fn tenant_byte_accounting_counts_utf8_bytes_on_update_and_delete() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.meta_set("tenant.max_documents", "10").expect("quota");
    store
        .meta_set("tenant.storage_quota_bytes", "10000")
        .expect("quota");
    let used = || -> u64 {
        store
            .meta_get("tenant.bytes_used")
            .expect("bytes meta")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    // 100 three-byte characters: 300 bytes, 100 SQLite characters.
    let wide = "\u{20ac}".repeat(100);
    store.upsert(&document("wide", &wide), &[]).expect("upsert");
    assert_eq!(used(), 300);
    // Replacing it must release all 300 bytes, not 100 characters.
    store
        .upsert(&document("wide", "ascii"), &[])
        .expect("update");
    assert_eq!(used(), 5);
    store.upsert(&document("wide", &wide), &[]).expect("update");
    store.reconcile("test", "demo", &[]).expect("reconcile");
    assert_eq!(used(), 0);
}

#[test]
fn embedding_rebuild_refuses_unstaged_chunks_even_when_counts_match() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .ensure_fingerprint("old:model:2")
        .expect("fingerprint");
    for name in ["one", "two"] {
        store
            .upsert(&document(name, name), &[(name.into(), vec![1.0, 0.0])])
            .expect("insert");
    }
    store
        .begin_embedding_rebuild("old:model:2", "new:model:2")
        .expect("begin rebuild");
    let page = store.embedding_rebuild_chunks(None, 10).expect("page");
    store
        .stage_embedding_rebuild(
            &page
                .iter()
                .map(|(id, _)| (id.clone(), vec![0.5, 0.5]))
                .collect::<Vec<_>>(),
        )
        .expect("stage all");
    // One staged chunk disappears and an unstaged one arrives: two staged
    // rows, two chunks, but one chunk has no replacement vector.
    store
        .reconcile("test", "demo", &["one".to_string()])
        .expect("remove two");
    store
        .upsert(
            &document("three", "three"),
            &[("three".into(), vec![1.0, 0.0])],
        )
        .expect("insert three");
    let error = store
        .commit_embedding_rebuild("old:model:2", "new:model:2")
        .expect_err("unstaged chunk must block the commit");
    assert!(
        error.to_string().contains("1 of 2 chunks are not staged"),
        "{error}"
    );
}

#[test]
fn semantic_top_k_keeps_the_same_ties_as_the_full_ranking() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for name in ["c", "a", "d", "b"] {
        store
            .upsert(&document(name, name), &[(name.into(), vec![1.0, 0.0])])
            .expect("insert");
    }
    let all = store
        .semantic_ids(&[1.0, 0.0], None, None, 10)
        .expect("full ranking");
    for limit in 1..=4 {
        let top = store
            .semantic_ids(&[1.0, 0.0], Some("demo"), None, limit)
            .expect("top k");
        assert_eq!(top, all[..limit], "limit {limit}");
    }
    // Candidate chunks for ranking carry no vector.
    let chunks = store
        .chunks_by_ids_scoped(&[all[0].0.clone()], &["*".into()])
        .expect("chunks");
    assert_eq!(chunks.len(), 1);
    assert!(chunks[0].embedding.is_empty());
}

#[test]
fn code_index_freshness_uses_backfilled_cache_key_column() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let mut code = document("repo:src/lib.rs", "pub fn stable_symbol() {}");
    code.source = "code".into();
    code.metadata = serde_json::json!({"code": {"repository_id": "repo", "revision": "aaa"}});
    store
        .upsert(&code, &[(code.content.clone(), vec![1.0])])
        .expect("index");
    assert!(!store.needs_update(&code).expect("fresh"));
    drop(store);
    // A database written before the column existed: no key, no marker.
    Connection::open(&path)
        .expect("raw")
        .execute_batch(
            "UPDATE code_indexes SET cache_key=NULL;
             DELETE FROM meta WHERE key='code_index_cache_key_schema';",
        )
        .expect("simulate legacy rows");
    let store = Store::open(&path).expect("reopen");
    assert!(!store.needs_update(&code).expect("backfilled key is fresh"));
    // Freshness reads the columns, not the stored projection's contents;
    // only its shape is checked, so a damaged projection is rebuilt.
    store
        .writer()
        .execute(
            "UPDATE code_indexes SET output_json='{\"symbols\":[],\"relations\":[]}'",
            [],
        )
        .expect("projection body");
    assert!(!store.needs_update(&code).expect("columns decide"));
    store
        .writer()
        .execute("UPDATE code_indexes SET output_json='{}'", [])
        .expect("damaged projection body");
    assert!(
        store
            .needs_update(&code)
            .expect("damaged projection is stale")
    );
    store
        .writer()
        .execute(
            "UPDATE code_indexes SET output_json='{\"symbols\":[],\"relations\":[]}'",
            [],
        )
        .expect("projection body");
    store
        .writer()
        .execute("UPDATE code_indexes SET cache_key='stale'", [])
        .expect("stale key");
    assert!(store.needs_update(&code).expect("stale key forces rebuild"));
}

#[test]
fn document_detail_lists_time_nearest_neighbours_from_both_sides() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let base: DateTime<Utc> = "2026-01-10T00:00:00Z".parse().expect("time");
    // Hours from the anchor document (0): nearest first should be
    // +1, -2, +3, -4, ... and an equal distance prefers the newer one.
    for (name, hours) in [
        ("anchor", 0),
        ("plus1", 1),
        ("minus2", -2),
        ("plus3", 3),
        ("minus3", -3),
        ("minus10", -10),
        ("plus20", 20),
    ] {
        let mut item = document(name, name);
        item.updated_at = base + Duration::hours(hours);
        store.upsert(&item, &[]).expect("insert");
    }
    let mut other_source = document("elsewhere", "elsewhere");
    other_source.source = "other".into();
    other_source.updated_at = base;
    store
        .upsert(&other_source, &[])
        .expect("insert other source");

    let detail = store
        .document_scoped(&stable_id("test", "anchor"), &["*".into()], 1024)
        .expect("detail")
        .expect("visible");
    assert_eq!(
        detail
            .surrounding
            .iter()
            .map(|reference| reference.source_id.as_str())
            .collect::<Vec<_>>(),
        ["plus1", "minus2", "plus3", "minus3", "minus10", "plus20"]
    );
}

#[test]
fn maintenance_gate_and_ledger_are_claimed_atomically_across_stores() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let stores = (0..4)
        .map(|_| Store::open(&path).expect("open store"))
        .collect::<Vec<_>>();
    let barrier = std::sync::Barrier::new(stores.len());
    let (gates, records): (Vec<bool>, Vec<bool>) = std::thread::scope(|scope| {
        let handles = stores
            .iter()
            .map(|store| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    let gate = store.acquire_maintenance_gate("race").is_ok();
                    let record = store
                        .record_migration("003-once", false, true)
                        .expect("record migration");
                    (gate, record)
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .unzip()
    });
    assert_eq!(gates.iter().filter(|held| **held).count(), 1);
    assert_eq!(records.iter().filter(|recorded| **recorded).count(), 1);
    assert_eq!(stores[0].list_migrations().expect("ledger").len(), 1);
    stores[0].release_maintenance_gate().expect("release");
    assert!(stores[1].release_maintenance_gate().is_err());
}

#[test]
fn future_expiry_guard_tolerates_malformed_memory_acl() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut input = fts_memory_input("Expiring", "expiring memory", "expiring");
    input.valid_until = Some((Utc::now() + Duration::hours(1)).to_rfc3339());
    store.remember(&input).expect("remember");
    store
        .writer()
        .execute("UPDATE memories SET acl_json='not json'", [])
        .expect("corrupt acl");
    assert!(
        !store
            .has_visible_future_memory_expiry(&["work".into()], false)
            .expect("malformed ACL is not visible, not an error")
    );
}

#[test]
fn consolidation_dead_letters_a_canonical_write_the_policy_refuses() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    // A retired memory owns the dedupe key, so remember() refuses it.
    let retired = store
        .remember(&fts_memory_input(
            "Retired",
            "retired memory",
            "retired-key",
        ))
        .expect("remember");
    assert!(store.forget_memory(&retired.id).expect("retract"));
    let mut input = candidate_input("work", Some("retired-key"));
    input.retention_tier = "durable".into();
    let candidate = store
        .propose_memory_candidate(&input, "agent-a", &["work".into()], false)
        .expect("candidate");
    store.configure_audit_limit(7);
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    let outcome = store
        .consolidate_memory_candidate(
            &candidate.id,
            &policy,
            "agent-a",
            &["work".into()],
            false,
            true,
        )
        .expect("consolidation outcome");
    assert_eq!(outcome.status, "dead-letter");
    assert_eq!(outcome.memory_id, None);
    let last_error: String = store
        .writer()
        .query_row(
            "SELECT last_error FROM memory_consolidation_jobs WHERE candidate_id=?1",
            [&candidate.id],
            |row| row.get(0),
        )
        .expect("job");
    assert!(
        last_error
            .starts_with("canonical-write-rejected: memory dedupe key belongs to a retired memory"),
        "{last_error}"
    );
    assert_eq!(store.audit_max_events(), 7);
}

/// Deterministic xorshift for the vector-prefilter tests.
fn test_vectors(seed: u64, count: usize, dimension: usize) -> Vec<Vec<f32>> {
    let mut state = seed;
    (0..count)
        .map(|_| {
            (0..dimension)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    (state >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                })
                .collect()
        })
        .collect()
}

/// (chunk_vectors rows, rows without a chunk, chunks without a row, pending).
fn chunk_vector_alignment(connection: &Connection) -> (i64, i64, i64, i64) {
    connection
        .query_row(
            "SELECT (SELECT count(*) FROM chunk_vectors),
                    (SELECT count(*) FROM chunk_vectors v
                     WHERE NOT EXISTS(SELECT 1 FROM chunks c WHERE c.rowid=v.chunk_rowid)),
                    (SELECT count(*) FROM chunks c
                     WHERE NOT EXISTS(SELECT 1 FROM chunk_vectors v
                                      WHERE v.chunk_rowid=c.rowid
                                        AND v.document_rowid IS
                                            (SELECT rowid FROM documents d
                                             WHERE d.id=c.document_id))),
                    (SELECT count(*) FROM chunk_vectors WHERE quantized IS NULL)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("chunk vector alignment")
}

#[test]
fn quantized_vector_prefilter_returns_the_exact_ranking() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let vectors = test_vectors(0x5eed, 240, 24);
    for (index, chunk_vectors) in vectors.chunks(3).enumerate() {
        let mut document = document(&format!("doc-{index:03}"), "text");
        document.project = ["alpha", "beta"][index % 2].into();
        document.source = ["mail", "notes", "wiki"][index % 3].into();
        document.acl = match index % 4 {
            0 => Vec::new(),
            1 => vec!["team-a".into()],
            2 => vec!["team-b".into()],
            _ => vec!["team-a".into(), "team-b".into()],
        };
        // Every fifth document repeats one vector, so equal scores straddle
        // the prefilter boundary and must be ordered by chunk id.
        let chunks = chunk_vectors
            .iter()
            .enumerate()
            .map(|(ordinal, vector)| {
                let vector = if index % 5 == 0 {
                    vectors[7].clone()
                } else {
                    vector.clone()
                };
                (format!("chunk {index} {ordinal}"), vector)
            })
            .collect::<Vec<_>>();
        store.upsert(&document, &chunks).expect("upsert");
    }
    assert_eq!(chunk_vector_alignment(&store.writer()), (240, 0, 0, 0));
    let queries = test_vectors(0xfeed, 6, 24)
        .into_iter()
        .chain([vectors[7].clone(), vectors[100].clone()])
        .collect::<Vec<_>>();
    let principals: [&[String]; 3] = [&["*".into()], &["team-a".into()], &["team-b".into()]];
    let scopes = [
        (None, None),
        (Some("alpha"), None),
        (None, Some("notes")),
        (Some("beta"), Some("wiki")),
    ];
    for query in &queries {
        for principal in principals {
            for (project, source) in scopes {
                for limit in [1, 5, 20, 400] {
                    let exact = store
                        .semantic_ids_exact_scoped(query, project, source, limit, principal)
                        .expect("exact");
                    let approximate = store
                        .semantic_ids_scoped(query, project, source, limit, principal)
                        .expect("prefiltered");
                    assert_eq!(
                        approximate, exact,
                        "{principal:?} {project:?} {source:?} limit {limit}"
                    );
                }
            }
        }
    }
    // A zero query scores everything zero; the ranking is by id.
    let zero = store
        .semantic_ids_scoped(&[0.0; 24], None, None, 3, &["*".into()])
        .expect("zero query");
    assert_eq!(
        zero,
        store
            .semantic_ids_exact_scoped(&[0.0; 24], None, None, 3, &["*".into()])
            .expect("exact zero query")
    );
}

#[test]
fn chunk_vectors_follow_chunk_writes_from_any_writer() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .upsert(
            &document("a", "alpha"),
            &[
                ("alpha one".into(), vec![1.0, 0.0]),
                ("alpha two".into(), vec![0.0, 1.0]),
            ],
        )
        .expect("upsert a");
    store
        .upsert(&document("b", "beta"), &[("beta".into(), vec![0.6, 0.8])])
        .expect("upsert b");
    assert_eq!(chunk_vector_alignment(&store.writer()), (3, 0, 0, 0));

    // Replacing, re-embedding in place, and cascading deletes keep the rows.
    store
        .upsert(
            &document("a", "alpha revised"),
            &[("alpha only".into(), vec![0.0, 1.0])],
        )
        .expect("replace a");
    store
        .upsert_preserving_project(&document("b", "beta"), &[("beta".into(), vec![0.0, 1.0])])
        .expect("re-embed b");
    assert_eq!(chunk_vector_alignment(&store.writer()), (2, 0, 0, 0));
    let top = store
        .semantic_ids(&[0.0, 1.0], None, None, 1)
        .expect("search");
    assert!((top[0].1 - 1.0).abs() < 1e-6, "{top:?}");
    store
        .reconcile("test", "demo", &["b".to_string()])
        .expect("reconcile");
    assert_eq!(chunk_vector_alignment(&store.writer()), (1, 0, 0, 0));

    // An external writer re-embeds in place: the row turns pending, the scan
    // scores it exactly, and reopening the store quantizes it again.
    let document_id = stable_id("test", "b");
    let b_chunk = format!("{document_id}:0");
    store
        .writer()
        .execute(
            "UPDATE chunks SET embedding_blob=?2 WHERE id=?1",
            params![b_chunk, encode_embedding(&[1.0, 0.0])],
        )
        .expect("legacy re-embed");
    assert_eq!(chunk_vector_alignment(&store.writer()), (1, 0, 0, 1));
    let found = store
        .semantic_ids(&[1.0, 0.0], None, None, 1)
        .expect("search with pending row");
    assert_eq!(found[0].0, b_chunk);
    assert!((found[0].1 - 1.0).abs() < 1e-6, "{found:?}");

    // An external writer inserts a chunk, with no vector row; reopening the
    // store adds and quantizes it.
    store
        .writer()
        .execute(
            "INSERT INTO chunks(id,document_id,ordinal,content,embedding_blob)
             VALUES(?1,?2,5,'external',?3)",
            params![
                format!("{document_id}:5"),
                document_id,
                encode_embedding(&[0.6, 0.8])
            ],
        )
        .expect("legacy insert");
    assert_eq!(chunk_vector_alignment(&store.writer()).2, 1);
    // Until then the search notices the gap and scans exactly.
    let found = store
        .semantic_ids(&[0.6, 0.8], None, None, 1)
        .expect("search with a missing vector row");
    assert_eq!(found[0].0, format!("{document_id}:5"));
    drop(store);
    let store = Store::open(&path).expect("reopen");
    assert_eq!(chunk_vector_alignment(&store.writer()), (2, 0, 0, 0));
    let found = store
        .semantic_ids(&[0.6, 0.8], None, None, 1)
        .expect("search after reopen");
    assert_eq!(found[0].0, format!("{document_id}:5"));
}

#[test]
fn chunk_vector_migration_backfills_a_store_from_the_previous_schema() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    for (name, vector) in [("a", vec![1.0, 0.0]), ("b", vec![0.6, 0.8])] {
        store
            .upsert(&document(name, name), &[(name.into(), vector)])
            .expect("upsert");
    }
    let before = store
        .semantic_ids(&[0.6, 0.8], None, None, 2)
        .expect("search");
    drop(store);

    // The previous schema had no vector table, triggers, or marker.
    let connection = Connection::open(&path).expect("raw connection");
    connection
        .execute_batch(
            "DROP TRIGGER chunk_vectors_after_update;
             DROP TRIGGER chunk_vectors_after_delete;
             DROP TABLE chunk_vectors;
             DELETE FROM meta WHERE key='chunk_vectors_schema';",
        )
        .expect("downgrade schema");
    drop(connection);

    let store = Store::open(&path).expect("migrate");
    assert_eq!(chunk_vector_alignment(&store.writer()), (2, 0, 0, 0));
    assert_eq!(
        store
            .semantic_ids(&[0.6, 0.8], None, None, 2)
            .expect("search"),
        before
    );
    drop(store);
    // Idempotent: reopening changes nothing.
    let store = Store::open(&path).expect("reopen");
    assert_eq!(chunk_vector_alignment(&store.writer()), (2, 0, 0, 0));
}

#[test]
fn vector_search_skips_documents_with_unreadable_acls() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for (name, vector) in [("good", vec![0.9, 0.1]), ("bad", vec![1.0, 0.0])] {
        store
            .upsert(&document(name, name), &[(name.into(), vector)])
            .expect("upsert");
    }
    store
        .writer()
        .execute(
            "UPDATE documents SET acl_json='not json' WHERE id=?1",
            [stable_id("test", "bad")],
        )
        .expect("damage ACL");
    for (project, source) in [(None, None), (Some("demo"), None)] {
        let hits = store
            .semantic_ids(&[1.0, 0.0], project, source, 5)
            .expect("search skips the damaged document");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].0.starts_with(&stable_id("test", "good")));
        let exact = store
            .semantic_ids_exact_scoped(&[1.0, 0.0], project, source, 5, &["*".into()])
            .expect("exact scan skips the damaged document");
        assert_eq!(exact, hits);
    }
}

#[test]
fn source_stats_match_chunk_counts_across_interleaved_groups() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    // Document ids (hashes) interleave across groups; chunk counts differ.
    let mut expected = HashMap::<(String, String), (i64, i64)>::new();
    for index in 0..40_usize {
        let mut item = document(&format!("doc-{index}"), "text");
        item.project = ["alpha", "beta", "gamma"][index % 3].into();
        item.source = ["mail", "notes"][index % 2].into();
        item.acl = if index % 4 == 0 {
            vec!["secret".into()]
        } else {
            Vec::new()
        };
        let chunks = (0..=(index % 5))
            .map(|ordinal| (format!("chunk {ordinal}"), vec![1.0, 0.0]))
            .collect::<Vec<_>>();
        store.upsert(&item, &chunks).expect("upsert");
        if index % 4 != 0 {
            let entry = expected
                .entry((item.source.clone(), item.project.clone()))
                .or_default();
            entry.0 += 1;
            entry.1 += chunks.len() as i64;
        }
    }
    let owner = store.stats().expect("owner stats");
    let total: i64 = store
        .writer()
        .query_row("SELECT COUNT(*) FROM chunks", [], |row| row.get(0))
        .expect("chunk count");
    assert_eq!(owner.chunks, total);
    assert_eq!(
        owner
            .sources
            .iter()
            .map(|source| source.chunks)
            .sum::<i64>(),
        total
    );
    let scoped = store
        .stats_scoped(&["public".into()], &HashSet::new())
        .expect("scoped stats");
    let actual = scoped
        .sources
        .iter()
        .map(|source| {
            (
                (source.source.clone(), source.project.clone()),
                (source.documents, source.chunks),
            )
        })
        .collect::<HashMap<_, _>>();
    assert_eq!(actual, expected);
    assert_eq!(
        scoped.chunks,
        expected.values().map(|(_, chunks)| chunks).sum::<i64>()
    );
}

#[test]
fn memory_recall_reads_past_a_ranking_page_of_filtered_rows() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    // Equal bm25 scores rank by rowid, so the 80 other-project memories
    // fill the first ranking page (64 rows) ahead of the wanted ones.
    for index in 0..80 {
        let mut input = fts_memory_input("Shared", "paging marker text", &format!("other-{index}"));
        input.project = "other".into();
        store.remember(&input).expect("remember other");
    }
    for index in 0..3 {
        store
            .remember(&fts_memory_input(
                "Shared",
                "paging marker text",
                &format!("work-{index}"),
            ))
            .expect("remember work");
    }
    let hits = store
        .recall_memories("paging marker", Some("work"), None, 1, &["work".into()])
        .expect("recall");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory.project, "work");
    let all = store
        .recall_memories("paging marker", Some("work"), None, 10, &["work".into()])
        .expect("recall all");
    assert_eq!(all.len(), 3);
}

#[test]
fn request_reads_skip_documents_with_unreadable_acls() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut good = document("good", "shared needle good");
    good.metadata = serde_json::json!({"links": ["bad"]});
    let mut bad = document("bad", "shared needle bad");
    bad.metadata = serde_json::json!({"links": ["good"]});
    for item in [&good, &bad] {
        store
            .upsert(item, &[(item.content.clone(), vec![1.0, 0.0])])
            .expect("upsert");
    }
    let bad_id = stable_id("test", "bad");
    let good_id = stable_id("test", "good");
    store
        .writer()
        .execute(
            "UPDATE documents SET acl_json='{\"not\":\"a list\"}' WHERE id=?1",
            [&bad_id],
        )
        .expect("damage ACL");
    let everyone: &[String] = &["*".into()];

    let lexical = store
        .lexical_ids_scoped("needle", None, None, 10, everyone)
        .expect("lexical search skips the damaged document");
    assert_eq!(lexical, [format!("{good_id}:0")]);
    let chunks = store
        .chunks_by_ids_scoped(&[format!("{good_id}:0"), format!("{bad_id}:0")], everyone)
        .expect("chunks skip the damaged document");
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].source_id, "good");
    let neighbors = store
        .neighboring_content_scoped(&[format!("{bad_id}:0")], 1, 1024, everyone)
        .expect("neighbors skip the damaged document");
    assert!(neighbors.is_empty());

    // The damaged document is hidden; its neighbour still opens, without it.
    assert!(
        store
            .document_scoped(&bad_id, everyone, 1024)
            .expect("detail of the damaged document")
            .is_none()
    );
    assert!(
        store
            .document_summary_scoped(&bad_id, everyone)
            .expect("summary of the damaged document")
            .is_none()
    );
    let detail = store
        .document_scoped(&good_id, everyone, 1024)
        .expect("detail beside a damaged document")
        .expect("visible document");
    assert!(detail.backlinks.iter().all(|link| link.id != bad_id));
    assert!(detail.surrounding.iter().all(|item| item.id != bad_id));
}

/// The prefilter fixture: 80 documents over two projects, three sources and
/// four ACLs, three 24-dimension chunks each, with repeated vectors.
fn vector_cache_fixture(store: &Store) -> Vec<Vec<f32>> {
    let vectors = test_vectors(0x5eed, 240, 24);
    for (index, chunk_vectors) in vectors.chunks(3).enumerate() {
        let mut document = document(&format!("doc-{index:03}"), "text");
        document.project = ["alpha", "beta"][index % 2].into();
        document.source = ["mail", "notes", "wiki"][index % 3].into();
        document.acl = match index % 4 {
            0 => Vec::new(),
            1 => vec!["team-a".into()],
            2 => vec!["team-b".into()],
            _ => vec!["team-a".into(), "team-b".into()],
        };
        let chunks = chunk_vectors
            .iter()
            .enumerate()
            .map(|(ordinal, vector)| {
                let vector = if index % 5 == 0 {
                    vectors[7].clone()
                } else {
                    vector.clone()
                };
                (format!("chunk {index} {ordinal}"), vector)
            })
            .collect::<Vec<_>>();
        store.upsert(&document, &chunks).expect("upsert");
    }
    vectors
}

/// Every scope, principal and limit the cache must answer like SQLite.
fn assert_vector_cache_parity(store: &Store, queries: &[Vec<f32>], context: &str) {
    let principals: [&[String]; 3] = [&["*".into()], &["team-a".into()], &["team-b".into()]];
    let scopes = [
        (None, None),
        (Some("alpha"), None),
        (None, Some("notes")),
        (Some("beta"), Some("wiki")),
        (Some("missing"), None),
    ];
    for query in queries {
        for principal in principals {
            for (project, source) in scopes {
                for limit in [1, 5, 20, 400] {
                    let exact = store
                        .semantic_ids_exact_scoped(query, project, source, limit, principal)
                        .expect("exact");
                    let cached = store
                        .semantic_ids_scoped(query, project, source, limit, principal)
                        .expect("cached");
                    assert_eq!(
                        cached, exact,
                        "{context}: {principal:?} {project:?} {source:?} limit {limit}"
                    );
                }
            }
        }
    }
}

#[test]
fn vector_cache_returns_the_uncached_ranking() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let vectors = vector_cache_fixture(&store);
    {
        let connection = store.writer();
        // An unreadable ACL hides its document; an unquantizable vector and
        // one of another dimension are always rescored.
        connection
            .execute(
                "UPDATE documents SET acl_json='not json' WHERE source_id='doc-004'",
                [],
            )
            .expect("break an ACL");
        connection
            .execute(
                "UPDATE chunk_vectors SET quantized=x'' WHERE chunk_rowid=(SELECT min(chunk_rowid) FROM chunk_vectors)",
                [],
            )
            .expect("unquantizable row");
        connection
            .execute(
                "UPDATE chunk_vectors SET quantized=x'0102' WHERE chunk_rowid=(SELECT max(chunk_rowid) FROM chunk_vectors)",
                [],
            )
            .expect("other dimension row");
    }
    let queries = test_vectors(0xfeed, 4, 24)
        .into_iter()
        .chain([vectors[7].clone(), vectors[100].clone(), vec![0.0; 24]])
        .collect::<Vec<_>>();
    let principals: [&[String]; 2] = [&["*".into()], &["team-a".into()]];
    let uncached = queries
        .iter()
        .flat_map(|query| {
            principals.iter().map(|principal| {
                store
                    .semantic_ids_scoped(query, Some("alpha"), None, 20, principal)
                    .expect("uncached")
            })
        })
        .collect::<Vec<_>>();
    assert!(!store.vector_cache.is_loaded(), "off by default");

    store
        .configure_vector_cache(true, std::time::Duration::from_secs(600))
        .expect("enable");
    assert_vector_cache_parity(&store, &queries, "cached");
    assert!(store.vector_cache.is_loaded());
    assert!(store.vector_cache_resident_bytes() > 240 * 24);
    let cached = queries
        .iter()
        .flat_map(|query| {
            principals.iter().map(|principal| {
                store
                    .semantic_ids_scoped(query, Some("alpha"), None, 20, principal)
                    .expect("cached")
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(cached, uncached);

    store
        .configure_vector_cache(false, std::time::Duration::from_secs(600))
        .expect("disable");
    assert_eq!(
        store.vector_cache_resident_bytes(),
        0,
        "disabling releases it"
    );
}

/// Vectors clustered around `topics` centres, as a real corpus's are.
fn clustered_vectors(seed: u64, count: usize, dimension: usize, topics: usize) -> Vec<Vec<f32>> {
    let centres = test_vectors(seed, topics, dimension);
    let noise = test_vectors(seed ^ 0xa5a5, count, dimension);
    noise
        .into_iter()
        .enumerate()
        .map(|(index, noise)| {
            centres[(index * 7919) % topics]
                .iter()
                .zip(noise)
                .map(|(centre, noise)| centre + 0.5 * noise)
                .collect()
        })
        .collect()
}

#[test]
fn approximate_vector_index_keeps_recall_and_acl_scope() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let vectors = clustered_vectors(0xa11, 3_000, 32, 40);
    for (index, chunk_vectors) in vectors.chunks(3).enumerate() {
        let mut document = document(&format!("doc-{index:04}"), "text");
        document.project = ["alpha", "beta"][index % 2].into();
        document.acl = match index % 3 {
            0 => Vec::new(),
            1 => vec!["team-a".into()],
            _ => vec!["team-b".into()],
        };
        let chunks = chunk_vectors
            .iter()
            .enumerate()
            .map(|(ordinal, vector)| (format!("chunk {index} {ordinal}"), vector.clone()))
            .collect::<Vec<_>>();
        store.upsert(&document, &chunks).expect("upsert");
    }
    store
        .configure_vector_cache(true, std::time::Duration::from_secs(600))
        .expect("enable cache");
    store.configure_vector_ann_synchronous(1_000);
    let queries = clustered_vectors(0xa11, 30, 32, 40)
        .into_iter()
        .map(|vector| vector.iter().map(|value| value * 1.01).collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let principals: [&[String]; 2] = [&["*".into()], &["team-a".into()]];
    let mut found = 0_usize;
    let mut wanted = 0_usize;
    for query in &queries {
        for principal in principals {
            for project in [None, Some("beta")] {
                let approximate = store
                    .semantic_ids_scoped(query, project, None, 10, principal)
                    .expect("approximate");
                assert!(store.vector_cache.ann_ready(), "the index was built");
                let exact = store
                    .semantic_ids_exact_scoped(query, project, None, 10, principal)
                    .expect("exact");
                let in_scope = store
                    .semantic_ids_exact_scoped(query, project, None, 10_000, principal)
                    .expect("everything in scope")
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect::<HashSet<_>>();
                assert!(
                    approximate.iter().all(|(id, _)| in_scope.contains(id)),
                    "the index never widens the scope"
                );
                let approximate = approximate
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect::<HashSet<_>>();
                wanted += exact.len();
                found += exact
                    .iter()
                    .filter(|(id, _)| approximate.contains(id))
                    .count();
                // A limit past the corpus probes every partition: exact.
                assert_eq!(
                    store
                        .semantic_ids_scoped(query, project, None, 2_000, principal)
                        .expect("approximate, every candidate"),
                    store
                        .semantic_ids_exact_scoped(query, project, None, 2_000, principal)
                        .expect("exact, every candidate"),
                );
            }
        }
    }
    let recall = found as f64 / wanted as f64;
    assert!(recall >= 0.99, "recall@10 {recall:.4} is below 0.99");

    store.configure_vector_ann_synchronous(0);
    store
        .semantic_ids_scoped(&queries[0], None, None, 10, &["*".into()])
        .expect("search");
    assert!(
        !store.vector_cache.ann_ready(),
        "turning it off drops the index"
    );
}

#[test]
fn vector_cache_follows_writes_from_any_writer() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    store
        .ensure_fingerprint("old:model:24")
        .expect("fingerprint");
    let vectors = vector_cache_fixture(&store);
    store
        .configure_vector_cache(true, std::time::Duration::from_secs(600))
        .expect("enable");
    let probe = test_vectors(0xabc, 1, 24).remove(0);
    let queries = [probe.clone(), vectors[7].clone()];
    assert_vector_cache_parity(&store, &queries, "loaded");
    let top = |store: &Store| {
        store
            .semantic_ids_scoped(&probe, None, None, 1, &["*".into()])
            .expect("search")
            .first()
            .map(|(id, _)| id.clone())
    };

    // A new chunk equal to the query wins at once.
    let mut new_document = document("new", "new");
    new_document.project = "alpha".into();
    store
        .upsert(&new_document, &[("probe".into(), probe.clone())])
        .expect("insert");
    let inserted = top(&store).expect("a result");
    assert_vector_cache_parity(&store, &queries, "after insert");

    // Re-embedding it in place moves it away again.
    store
        .upsert_preserving_project(&new_document, &[("probe".into(), vectors[1].clone())])
        .expect("re-embed");
    assert_ne!(top(&store).as_deref(), Some(inserted.as_str()));
    assert_vector_cache_parity(&store, &queries, "after re-embed");

    // A write through another connection set, as another process writes.
    let other = Store::open(&path).expect("open other");
    new_document.content = "rewritten elsewhere".into();
    other
        .upsert(
            &new_document,
            &[("rewritten elsewhere".into(), probe.clone())],
        )
        .expect("other process insert");
    assert_eq!(top(&store), Some(inserted.clone()));
    assert_vector_cache_parity(&store, &queries, "after another writer");

    // Deleting the document drops its chunk.
    let kept = (0..80)
        .step_by(2)
        .map(|index| format!("doc-{index:03}"))
        .collect::<Vec<_>>();
    assert_eq!(
        other.reconcile("test", "alpha", &kept).expect("reconcile"),
        1
    );
    assert_vector_cache_parity(&store, &queries, "after delete");
    assert!(
        store
            .semantic_ids_scoped(&probe, None, None, 400, &["*".into()])
            .expect("search")
            .iter()
            .all(|(id, _)| id != &inserted)
    );

    // ACL changes reach the cached visibility.
    store
        .backfill_project_acls(&[("alpha".into(), vec!["team-b".into()])])
        .expect("backfill");
    assert_vector_cache_parity(&store, &queries, "after an ACL change");

    // A new embedding generation replaces every vector.
    store
        .begin_embedding_rebuild("old:model:24", "new:model:24")
        .expect("begin rebuild");
    let chunks = store
        .embedding_rebuild_chunks(None, 10_000)
        .expect("rebuild chunks");
    let replacements = test_vectors(0x7777, chunks.len(), 24);
    store
        .stage_embedding_rebuild(
            &chunks
                .into_iter()
                .zip(replacements)
                .map(|((id, _), vector)| (id, vector))
                .collect::<Vec<_>>(),
        )
        .expect("stage");
    store
        .commit_embedding_rebuild("old:model:24", "new:model:24")
        .expect("commit");
    assert_vector_cache_parity(&store, &queries, "after a rebuild");
}

#[test]
fn vector_cache_is_released_after_the_idle_period() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let vectors = vector_cache_fixture(&store);
    store
        .configure_vector_cache(true, std::time::Duration::from_millis(50))
        .expect("enable");
    store
        .semantic_ids_scoped(&vectors[0], None, None, 5, &["*".into()])
        .expect("search");
    assert!(store.vector_cache.is_loaded());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while store.vector_cache.is_loaded() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!store.vector_cache.is_loaded(), "released when idle");
    assert_eq!(store.vector_cache_resident_bytes(), 0);
    // The next search loads it again.
    store
        .semantic_ids_scoped(&vectors[0], None, None, 5, &["*".into()])
        .expect("search");
    assert!(store.vector_cache.is_loaded());
}

#[test]
fn memory_recall_finds_punctuated_words() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let cases = [
        ("docker-compose", "Start the stack with docker-compose up"),
        ("node.js", "The gateway runs on Node.js"),
        ("ops@example.com", "Send alerts to ops@example.com"),
        ("v1.2.3", "Pinned at v1.2.3 until spring"),
        ("don't", "Please don't restart the queue"),
        ("src/main.rs", "Entry point is src/main.rs"),
    ];
    for (index, (_, content)) in cases.iter().enumerate() {
        store
            .remember(&fts_memory_input(
                &format!("Fact {index}"),
                content,
                &format!("fact-{index}"),
            ))
            .expect("remember");
    }
    for (query, content) in cases {
        let results = store
            .recall_memories(query, None, None, 10, &["*".into()])
            .expect("recall");
        assert_eq!(
            results
                .iter()
                .map(|result| result.memory.content.as_str())
                .collect::<Vec<_>>(),
            [content],
            "query {query}"
        );
        assert!(
            results[0].relevance_score > 0.55,
            "query {query} scored {}",
            results[0].relevance_score
        );
    }
}

#[test]
fn memory_recall_scores_do_not_depend_on_query_case() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store
        .remember(&fts_memory_input("Gateway", "The Gateway uses Redis", "gw"))
        .expect("remember");
    let score = |query: &str| {
        store
            .recall_memories(query, None, None, 1, &["*".into()])
            .expect("recall")[0]
            .relevance_score
    };
    assert!((score("Gateway Redis") - score("gateway redis")).abs() < 0.001);
}

#[test]
fn writes_wait_for_another_process_holding_the_write_lock() {
    let directory = tempdir().expect("temporary directory");
    let path = directory.path().join("store.sqlite3");
    let store = Store::open(&path).expect("open store");
    let other = Connection::open(&path).expect("second process connection");
    other
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO meta(key,value) VALUES('other','1');")
        .expect("hold the write lock");
    let holder = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        other.execute_batch("COMMIT").expect("release the lock");
    });
    store
        .remember(&fts_memory_input("Busy", "Waits for the lock", "busy"))
        .expect("remember waits for the writer");
    holder.join().expect("lock holder");
}

#[test]
fn document_and_candidate_filters_ignore_case_beyond_ascii() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut accented = document("uber", "body");
    accented.title = "Über ÉTÉ".into();
    store
        .upsert(&accented, &[("body".into(), vec![1.0])])
        .expect("insert document");
    let mut candidate = candidate_input("work", Some("uber"));
    candidate.title = "Über ÉTÉ".into();
    store
        .propose_memory_candidate(&candidate, "agent-a", &["work".into()], false)
        .expect("candidate");
    for query in ["über", "Über", "été"] {
        let page = store
            .list_documents_scoped(None, None, Some(query), None, 10, &["*".into()])
            .expect("browse");
        assert_eq!(page.documents.len(), 1, "documents for {query}");
        let reviews = store
            .list_memory_candidate_reviews(
                None,
                None,
                None,
                10,
                "agent-a",
                &["work".into()],
                false,
                Some(query),
                None,
            )
            .expect("candidate reviews");
        assert_eq!(reviews.candidates.len(), 1, "candidates for {query}");
    }
}

#[test]
fn lexical_search_ignores_standalone_punctuation() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    for (id, content) in [
        ("weak", "alpha alpha alpha"),
        (
            "exact",
            "alpha then a much longer body that also mentions omega once",
        ),
    ] {
        store
            .upsert(&document(id, content), &[(content.into(), vec![1.0])])
            .expect("insert document");
    }
    let ids = |query: &str| {
        store
            .lexical_ids_scoped(query, None, None, 10, &["*".into()])
            .expect("lexical search")
    };
    let expected = ids("alpha omega");
    assert_eq!(ids("alpha - omega"), expected);
    assert_eq!(ids("alpha ... omega"), expected);
    assert_eq!(ids("- alpha omega"), expected);
    assert_eq!(ids("alpha omega al\0pha"), expected);
    assert!(ids("-").is_empty());
}

/// Every table that still holds `text`, search tables included.
fn tables_holding(store: &Store, text: &str) -> Vec<String> {
    let connection = store.connection.lock().expect("store lock");
    let tables = connection
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' ORDER BY name")
        .expect("schema")
        .query_map([], |row| row.get::<_, String>(0))
        .expect("tables")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("table names");
    tables
        .into_iter()
        .filter(|table| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{table}\""))
                .expect("read table");
            let columns = statement.column_count();
            let mut rows = statement.query([]).expect("rows");
            while let Some(row) = rows.next().expect("row") {
                for column in 0..columns {
                    use rusqlite::types::ValueRef;
                    if let ValueRef::Text(bytes) | ValueRef::Blob(bytes) =
                        row.get_ref(column).expect("value")
                        && bytes
                            .windows(text.len())
                            .any(|part| part.eq_ignore_ascii_case(text.as_bytes()))
                    {
                        return true;
                    }
                }
            }
            false
        })
        .collect()
}

#[test]
fn forgetting_a_memory_removes_its_text_everywhere_even_after_it_was_replaced() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let owner_acl = ["*".to_string()];
    let mut input = candidate_input("work", None);
    input.title = "Door code".into();
    input.content = "The side entrance opens with quokkaword".into();
    input.provenance = serde_json::json!({"quote": "quokkaword"});
    let candidate = store
        .propose_memory_candidate(&input, "owner", &owner_acl, true)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    let id = store
        .consolidate_memory_candidate(&candidate.id, &policy, "owner", &owner_acl, true, true)
        .expect("approve")
        .memory_id
        .expect("memory");
    store
        .remember(&crate::memory::MemoryInput {
            kind: "semantic".into(),
            project: "work".into(),
            title: "Door code".into(),
            content: "The side entrance is closed".into(),
            source: "test".into(),
            source_id: String::new(),
            dedupe_key: None,
            confidence: 0.8,
            importance: 0.5,
            acl: vec!["work".into()],
            provenance: serde_json::json!({}),
            supersedes_id: Some(id.clone()),
            valid_until: None,
        })
        .expect("replacement");
    assert_eq!(
        store.memory(&id).expect("read").expect("old").status,
        "superseded"
    );

    assert!(store.forget_memory(&id).expect("forget"));

    let forgotten = store.memory(&id).expect("read").expect("tombstone");
    assert_eq!(forgotten.status, "retracted");
    assert_eq!(tables_holding(&store, "quokkaword"), Vec::<String>::new());
    // The decision stays on record, without the text it was about.
    let kept = store
        .memory_candidate(&candidate.id)
        .expect("read")
        .expect("candidate");
    assert_eq!(
        (kept.status.as_str(), kept.content.as_str()),
        ("accepted", "")
    );
    assert!(!store.forget_memory(&id).expect("repeat"));
}

#[test]
fn an_answer_cached_before_the_clock_went_back_is_not_fresh() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    store.cache_query("key", "answer", 10).expect("cache");
    assert_eq!(
        store.cached_query("key", 60).expect("fresh").as_deref(),
        Some("answer")
    );
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "UPDATE query_cache SET created_at=?1",
            [(Utc::now() + Duration::days(30)).to_rfc3339()],
        )
        .expect("move the clock");
    assert_eq!(store.cached_query("key", 60).expect("lookup"), None);
}

#[test]
fn a_file_whose_parse_ran_out_of_time_gets_its_symbols_at_the_next_sync() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let mut code = document("src/lib.rs", "pub fn slow_to_parse() {}\n");
    code.metadata = serde_json::json!({"code": {"repository_id": "repo"}});
    store
        .upsert(&code, &[("pub fn slow_to_parse() {}".into(), vec![1.0])])
        .expect("ingest");
    // What a busy machine leaves behind: no symbols, for this very content.
    store
        .connection
        .lock()
        .expect("store lock")
        .execute(
            "UPDATE code_indexes SET status='timedout',
               output_json=json_set(output_json,'$.status','timed_out','$.symbols',json('[]'))",
            [],
        )
        .expect("time out");
    let symbols = || {
        store
            .search_code_symbols(
                "slow_to_parse",
                Some("demo"),
                None,
                &Default::default(),
                &["*".into()],
                5,
            )
            .expect("symbols")
            .len()
    };
    assert_eq!(symbols(), 0);

    store.refresh_timestamp(&code).expect("next sync");

    assert_eq!(symbols(), 1);
}

#[test]
fn an_edit_made_while_a_candidate_is_approved_is_what_gets_remembered() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let owner_acl = ["*".to_string()];
    let read = store
        .propose_memory_candidate(&candidate_input("work", None), "owner", &owner_acl, true)
        .expect("candidate");
    let policy = crate::consolidation::ConsolidationPolicy {
        enabled: true,
        ..Default::default()
    };
    store
        .edit_memory_candidate_scoped(
            &read.id,
            "Corrected",
            "The corrected statement",
            "owner",
            &owner_acl,
            true,
        )
        .expect("edit")
        .expect("pending");
    // The approval had read the candidate just before that edit.
    let stale = store
        .consolidate_loaded_memory_candidate(&read, &policy, "owner", &owner_acl, true, true, false)
        .expect("approve");
    assert!(stale.is_none());
    assert_eq!(store.memory_stats().expect("stats").total, 0);

    let memory = store
        .consolidate_memory_candidate(&read.id, &policy, "owner", &owner_acl, true, true)
        .expect("approve")
        .memory_id
        .expect("memory");
    assert_eq!(
        store
            .memory(&memory)
            .expect("read")
            .expect("memory")
            .content,
        "The corrected statement"
    );
}

#[test]
fn an_integrity_check_does_not_mistake_a_new_write_for_damage() {
    let directory = tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("open store");
    let write = |name: &str| {
        store
            .upsert(&document(name, "body"), &[("body".into(), vec![1.0])])
            .expect("write");
    };
    write("one");
    store.integrity_check().expect("an intact database");
    write("two");
    store.integrity_check().expect("an intact database");
}
