use assert_cmd::Command;
use predicates::prelude::*;
use rusqlite::Connection;
use std::{fs, process::Command as ProcessCommand};
use tempfile::tempdir;

fn assert_invalid_snapshot_preserves_index(invalid_id: &str, second_source: &str) {
    let directory = tempdir().expect("temporary directory");
    let data = directory.path().join("data");
    let config = directory.path().join("config.toml");
    let input = directory.path().join("external.jsonl");
    // Compile a tiny std-only reader instead of depending on /bin/cat or a
    // platform shell. The same executable works on Windows and Unix.
    let reader = directory
        .path()
        .join(format!("snapshot-reader{}", std::env::consts::EXE_SUFFIX));
    let source = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/external_snapshot.rs"
    );
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = ProcessCommand::new(compiler)
        .args(["--edition=2024", source, "-o"])
        .arg(&reader)
        .output()
        .expect("run Rust compiler for snapshot reader");
    assert!(
        output.status.success(),
        "snapshot reader compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(
        &config,
        format!(
            "data_dir = {data:?}\n[embedding]\ndimension = 1024\n\
             [[sources]]\nname = \"external-demo\"\nkind = \"external\"\nproject = \"demo\"\n\
             command = [{reader:?}, {input:?}]\n"
        ),
    )
    .expect("write config");
    let original = concat!(
        "{\"source\":\"upstream\",\"source_id\":\"one\",\"title\":\"Original\",\"content\":\"first\"}\n",
        "{\"source\":\"upstream\",\"source_id\":\"two\",\"title\":\"Keep\",\"content\":\"second\"}\n",
    );
    fs::write(&input, original).expect("write initial snapshot");
    let sync = || {
        let mut command = Command::cargo_bin("cortana").expect("binary exists");
        command.args(["--offline", "--config"]).arg(&config).args([
            "sync",
            "--source",
            "external-demo",
        ]);
        command
    };
    sync().assert().success();
    let connection = Connection::open(data.join("cortana.sqlite3")).expect("open index");
    let snapshot = || {
        let mut query = connection
            .prepare("SELECT source_id, title, content FROM documents WHERE source='external-demo' ORDER BY source_id")
            .expect("prepare query");
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .expect("query documents")
            .collect::<Result<Vec<_>, _>>()
            .expect("read documents")
    };
    let before = snapshot();
    assert_eq!(before.len(), 2);

    let bad_snapshot = format!(
        "{{\"source\":\"upstream\",\"source_id\":\"one\",\"title\":\"Changed\",\"content\":\"changed\"}}\n\
         {{\"source\":\"{second_source}\",\"source_id\":\"{invalid_id}\",\"title\":\"Invalid\",\"content\":\"bad\"}}\n"
    );
    fs::write(&input, bad_snapshot).expect("write invalid snapshot");
    sync()
        .assert()
        .failure()
        .stderr(predicate::str::contains("source identity"));
    assert_eq!(snapshot(), before, "preflight must precede index mutation");

    fs::write(
        &input,
        r#"{"source":"upstream","source_id":"one","title":"Updated","content":"changed"}
"#,
    )
    .expect("write valid snapshot");
    sync()
        .assert()
        .success()
        .stdout(predicate::str::contains("deleted=1"));
    assert_eq!(
        snapshot(),
        vec![("one".into(), "Updated".into(), "changed".into())]
    );
}

#[test]
fn blank_identity_cannot_mutate_or_reconcile_the_index() {
    assert_invalid_snapshot_preserves_index("", "upstream");
}

#[test]
fn whitespace_identity_cannot_mutate_or_reconcile_the_index() {
    assert_invalid_snapshot_preserves_index("   ", "upstream");
}

#[test]
fn duplicate_identity_after_source_normalization_cannot_mutate_or_reconcile_the_index() {
    assert_invalid_snapshot_preserves_index("one", "other");
}
