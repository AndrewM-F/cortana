use cortana::{model::Document, store::Store};
use tempfile::tempdir;

#[test]
fn purge_is_scoped_and_removes_derived_evidence_with_an_audit_receipt() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = Store::open(&path).unwrap();
    for (source, project, id) in [
        ("notes", "work", "one"),
        ("notes", "home", "two"),
        ("other", "work", "three"),
    ] {
        let document = Document {
            source: source.into(),
            source_id: id.into(),
            title: id.into(),
            content: "purge-marker".into(),
            uri: None,
            updated_at: chrono::Utc::now(),
            project: project.into(),
            acl: vec![],
            metadata: serde_json::json!({}),
        };
        store
            .upsert(&document, &[("purge-marker".into(), vec![1.0, 0.0])])
            .unwrap();
    }
    let setup = rusqlite::Connection::open(&path).unwrap();
    setup.execute("INSERT INTO document_links(document_id,target) SELECT id,'linked-target' FROM documents WHERE source='notes' AND project='work'", []).unwrap();
    setup.execute("INSERT INTO code_indexes(document_id,language,parser_version,content_hash,status,output_json) SELECT id,'rust','test','hash','ok','{}' FROM documents WHERE source='notes' AND project='work'", []).unwrap();
    store.cache_query("old-answer", "purge-marker", 10).unwrap();
    store
        .cache_embedding("test", "purge-marker", &[1.0, 0.0])
        .unwrap();
    store
        .configure_vector_cache(true, std::time::Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        store
            .semantic_ids_scoped(&[1.0, 0.0], None, None, 10, &["*".into()])
            .unwrap()
            .len(),
        3
    );
    assert!(store.vector_cache_resident_bytes() > 0);
    assert_eq!(store.purge_source("notes", "work").unwrap(), 1);
    assert_eq!(store.vector_cache_resident_bytes(), 0);
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 2);
    let connection = rusqlite::Connection::open(&path).unwrap();
    for table in ["documents", "chunks", "chunks_fts"] {
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2, "{table}");
    }
    for table in ["document_links", "code_indexes"] {
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    assert!(store.cached_query("old-answer", 60).unwrap().is_none());
    let cached_vectors: i64 = connection
        .query_row("SELECT COUNT(*) FROM embedding_cache", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cached_vectors, 0);
    let events = store.audit_events(10).unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.action == "source.purge" && e.result_count == Some(1))
    );
    assert_eq!(store.purge_source("notes", "work").unwrap(), 0);
}

#[test]
fn purge_rolls_back_when_its_audit_cannot_be_written() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("store.db");
    let store = Store::open(&path).unwrap();
    let document = Document {
        source: "notes".into(),
        source_id: "one".into(),
        title: "one".into(),
        content: "retained".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: "work".into(),
        acl: vec![],
        metadata: serde_json::json!({}),
    };
    store
        .upsert(&document, &[("retained".into(), vec![1.0, 0.0])])
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DROP TABLE audit_events", [])
        .unwrap();
    assert!(store.purge_source("notes", "work").is_err());
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
}

#[test]
fn purge_rechecks_the_preview_revision_inside_its_transaction() {
    let dir = tempdir().unwrap();
    let store = Store::open(&dir.path().join("store.db")).unwrap();
    let preview_revision = store.corpus_revision().unwrap();
    let document = Document {
        source: "notes".into(),
        source_id: "new".into(),
        title: "New evidence".into(),
        content: "synced after preview".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: "work".into(),
        acl: vec![],
        metadata: serde_json::json!({}),
    };
    store
        .upsert(&document, &[(document.content.clone(), vec![1.0, 0.0])])
        .unwrap();
    assert!(
        store
            .purge_source_at_revision("notes", "work", Some(preview_revision))
            .is_err()
    );
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
}
