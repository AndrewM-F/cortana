use assert_cmd::Command;
use tempfile::tempdir;

#[test]
fn removing_configuration_keeps_evidence_until_an_explicit_purge() {
    let dir = tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let data = dir.path().join("data");
    let config_text = format!(
        "data_dir = {data:?}\n[[sources]]\nname = 'notes'\nkind = 'filesystem'\nroot = {dir:?}\nproject = 'work'\n",
        dir = dir.path()
    );
    std::fs::write(&config, &config_text).unwrap();
    let store = cortana::store::Store::open(&data.join("cortana.sqlite3")).unwrap();
    let doc = cortana::model::Document {
        source: "notes".into(),
        source_id: "one".into(),
        title: "one".into(),
        content: "retained evidence".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: "work".into(),
        acl: vec![],
        metadata: serde_json::json!({}),
    };
    store
        .upsert(&doc, &[(doc.content.clone(), vec![1.0, 0.0])])
        .unwrap();
    let connection = rusqlite::Connection::open(data.join("cortana.sqlite3")).unwrap();
    connection.execute("INSERT INTO document_links(document_id,target) SELECT id,'fixture-target' FROM documents", []).unwrap();
    connection.execute("INSERT INTO code_indexes(document_id,language,parser_version,content_hash,status,output_json) SELECT id,'rust','fixture','hash','ok','{}' FROM documents", []).unwrap();
    let preview = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["source", "remove", "notes", "--purge", "--plan"])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(preview["documents"], 1);
    assert_eq!(preview["chunks"], 1);
    assert_eq!(
        cortana::config::Config::load(Some(&config))
            .unwrap()
            .sources
            .len(),
        1
    );
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
    Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["source", "remove", "notes"])
        .assert()
        .success();
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
    for table in [
        "documents",
        "chunks",
        "chunks_fts",
        "code_indexes",
        "document_links",
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1, "non-purge retained {table}");
    }
    assert!(
        cortana::config::Config::load(Some(&config))
            .unwrap()
            .sources
            .is_empty()
    );
    std::fs::write(&config, &config_text).unwrap();
    Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["source", "remove", "notes", "--purge"])
        .assert()
        .success();
    assert!(store.all_chunks(None, None).unwrap().is_empty());
    for table in [
        "documents",
        "chunks",
        "chunks_fts",
        "code_indexes",
        "document_links",
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "purge removed {table}");
    }
}

#[test]
fn purge_refuses_a_config_changed_after_the_preview() {
    let dir = tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let original_data = dir.path().join("original");
    let replacement_data = dir.path().join("replacement");
    let original = format!(
        "data_dir = {original_data:?}\n[[sources]]\nname = 'notes'\nkind = 'filesystem'\nroot = {root:?}\nproject = 'work'\n",
        root = dir.path()
    );
    std::fs::write(&config, original).unwrap();
    let preview = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["source", "remove", "notes", "--purge", "--plan"])
        .output()
        .unwrap();
    assert!(preview.status.success());
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    let fingerprint = preview["configuration_fingerprint"]
        .as_str()
        .expect("preview receipt");
    let replacement = format!(
        "data_dir = {replacement_data:?}\n[[sources]]\nname = 'notes'\nkind = 'filesystem'\nroot = {root:?}\nproject = 'personal'\n",
        root = dir.path()
    );
    std::fs::write(&config, &replacement).unwrap();
    let store = cortana::store::Store::open(&replacement_data.join("cortana.sqlite3")).unwrap();
    let doc = cortana::model::Document {
        source: "notes".into(),
        source_id: "one".into(),
        title: "Personal evidence".into(),
        content: "must survive a stale confirmation".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: "personal".into(),
        acl: vec![],
        metadata: serde_json::json!({}),
    };
    store
        .upsert(&doc, &[(doc.content.clone(), vec![1.0, 0.0])])
        .unwrap();
    Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args([
            "source",
            "remove",
            "notes",
            "--purge",
            "--expected-fingerprint",
            fingerprint,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "source configuration changed since the preview",
        ));
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), replacement);
}

#[test]
fn purge_requires_a_new_preview_when_a_sync_changes_the_corpus() {
    let dir = tempdir().unwrap();
    let config = dir.path().join("config.toml");
    let data = dir.path().join("data");
    let config_text = format!(
        "data_dir = {data:?}\n[[sources]]\nname = 'notes'\nkind = 'filesystem'\nproject = 'work'\nroot = {root:?}\n",
        root = dir.path()
    );
    std::fs::write(&config, &config_text).unwrap();
    let preview = Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args(["source", "remove", "notes", "--purge", "--plan"])
        .output()
        .unwrap();
    assert!(preview.status.success());
    let preview: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
    let fingerprint = preview["configuration_fingerprint"].as_str().unwrap();
    let store = cortana::store::Store::open(&data.join("cortana.sqlite3")).unwrap();
    let document = cortana::model::Document {
        source: "notes".into(),
        source_id: "new".into(),
        title: "New evidence".into(),
        content: "arrived after preview".into(),
        uri: None,
        updated_at: chrono::Utc::now(),
        project: "work".into(),
        acl: vec![],
        metadata: serde_json::json!({}),
    };
    store
        .upsert(&document, &[(document.content.clone(), vec![1.0, 0.0])])
        .unwrap();
    Command::cargo_bin("cortana")
        .unwrap()
        .arg("--config")
        .arg(&config)
        .args([
            "source",
            "remove",
            "notes",
            "--purge",
            "--expected-fingerprint",
            fingerprint,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("indexed evidence changed"));
    assert_eq!(store.all_chunks(None, None).unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), config_text);
}
