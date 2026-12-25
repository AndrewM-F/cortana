use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use cortana::model::Document;
use cortana::store::Store;
use cortana::vault_export::{VaultExportOptions, export_vault};

fn insert_document(store: &Store, project: &str, source_id: &str, content: &str, acl: Vec<String>) {
    insert_document_with_metadata(
        store,
        project,
        source_id,
        content,
        acl,
        serde_json::json!({"access_token": "must-not-export"}),
    );
}

fn insert_document_with_metadata(
    store: &Store,
    project: &str,
    source_id: &str,
    content: &str,
    acl: Vec<String>,
    metadata: serde_json::Value,
) {
    store
        .upsert(
            &Document {
                source: "notes".into(),
                source_id: source_id.into(),
                title: format!("Note {source_id}"),
                content: content.into(),
                uri: Some(format!("https://example.test/{source_id}")),
                updated_at: Utc::now(),
                project: project.into(),
                acl,
                metadata,
            },
            &[(content.into(), vec![1.0; 16])],
        )
        .expect("insert document");
}

/// A temporary directory holding an empty store.
fn open_store() -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("store.sqlite3")).unwrap();
    (directory, store)
}

/// Export the `work` workspace for a `work` principal into `<directory>/vault`.
fn work_options(directory: &std::path::Path) -> VaultExportOptions {
    VaultExportOptions {
        output: directory.join("vault"),
        workspaces: BTreeSet::from(["work".into()]),
        principal_acl: vec!["work".into()],
        dry_run: false,
        cancel: Arc::new(AtomicBool::new(false)),
        progress: None,
    }
}

/// The export's in-progress staging directory beside the vault.
fn staging_directory(parent: &std::path::Path) -> std::path::PathBuf {
    std::fs::read_dir(parent)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".vault.cortana-staging-")
        })
        .expect("stage is present")
        .path()
}

#[test]
fn edited_projection_is_not_reported_as_unchanged() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    std::fs::write(&first.files[0], "local edits").unwrap();
    let result = export_vault(&store, &options);
    assert!(
        result.is_err(),
        "edited file must not be reported as unchanged"
    );
    assert_eq!(
        std::fs::read_to_string(&first.files[0]).unwrap(),
        "local edits"
    );
}

#[test]
fn edited_projection_survives_canonical_change_and_scope_removal() {
    for change in ["update", "remove-scope"] {
        let (directory, store) = open_store();
        insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
        let mut options = work_options(directory.path());
        let first = export_vault(&store, &options).unwrap();
        std::fs::write(&first.files[0], "local edits").unwrap();
        if change == "update" {
            insert_document(&store, "work", "one", "new canonical", vec!["work".into()]);
        } else {
            options.workspaces = BTreeSet::from(["other".into()]);
        }
        let result = export_vault(&store, &options);
        assert!(
            result.is_err(),
            "{change} must preserve the edited projection"
        );
        assert_eq!(
            std::fs::read_to_string(&first.files[0]).unwrap(),
            "local edits"
        );
        assert!(!directory.path().join(".vault.cortana-previous").exists());
    }
}

#[test]
fn changed_staged_copy_is_not_published_when_live_source_matches() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let mut options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    let original = std::fs::read(&first.files[0]).unwrap();
    insert_document(&store, "work", "two", "other", vec!["work".into()]);
    let parent = directory.path().to_path_buf();
    options.progress = Some(Arc::new(move |progress| {
        if progress.phase == "writing" && progress.files_written == 1 {
            let stage = staging_directory(&parent);
            // Reproduce the post-copy state of a torn read after the live source
            // has already been restored: source bytes match but staged bytes do not.
            std::fs::write(stage.join("work/notes/one.md"), "torn staged bytes").unwrap();
        }
    }));
    let error = export_vault(&store, &options).expect_err("corrupt staged copy must not publish");
    assert!(
        error
            .to_string()
            .contains("staged vault document does not match")
    );
    assert_eq!(std::fs::read(&first.files[0]).unwrap(), original);
    assert!(!directory.path().join(".vault.cortana-previous").exists());
}

#[test]
fn missing_staged_document_is_not_published() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let mut options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    let original = std::fs::read(&first.files[0]).unwrap();
    insert_document(&store, "work", "two", "other", vec!["work".into()]);
    let parent = directory.path().to_path_buf();
    options.progress = Some(Arc::new(move |progress| {
        if progress.phase == "writing" && progress.files_written == 1 {
            let stage = staging_directory(&parent);
            std::fs::remove_file(stage.join("work/notes/one.md")).unwrap();
        }
    }));
    let error = export_vault(&store, &options).expect_err("missing staged file");
    assert!(
        error
            .to_string()
            .contains("staged vault document is missing")
    );
    assert_eq!(std::fs::read(&first.files[0]).unwrap(), original);
    assert!(!directory.path().join(".vault.cortana-previous").exists());
}

#[test]
fn edit_during_staging_stops_publication_without_discarding_the_edit() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "first", vec!["work".into()]);
    let mut options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    insert_document(&store, "work", "one", "new canonical", vec!["work".into()]);
    let edited = first.files[0].clone();
    options.progress = Some(Arc::new(move |progress| {
        if progress.phase == "writing" {
            std::fs::write(&edited, "changed during export").unwrap();
        }
    }));
    assert!(export_vault(&store, &options).is_err());
    assert_eq!(
        std::fs::read_to_string(&first.files[0]).unwrap(),
        "changed during export"
    );
    assert!(!directory.path().join(".vault.cortana-previous").exists());
}

#[test]
fn missing_generated_file_can_be_rebuilt() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    std::fs::remove_file(&first.files[0]).unwrap();
    let rebuilt = export_vault(&store, &options).unwrap();
    assert_eq!(rebuilt.content_rewrites, 1);
    assert!(
        std::fs::read_to_string(&first.files[0])
            .unwrap()
            .contains("canonical")
    );
}

#[cfg(unix)]
#[test]
fn symlinked_managed_document_is_not_followed() {
    use std::os::unix::fs::symlink;
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    let outside = directory.path().join("outside");
    std::fs::write(&outside, "outside data").unwrap();
    std::fs::remove_file(&first.files[0]).unwrap();
    symlink(&outside, &first.files[0]).unwrap();
    assert!(export_vault(&store, &options).is_err());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "outside data");
}

#[test]
fn vault_manifest_cannot_reference_files_outside_the_vault() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    export_vault(&store, &options).unwrap();
    let outside = directory.path().join("outside");
    std::fs::write(&outside, "outside data").unwrap();
    let manifest = options.output.join(".cortana-vault.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    let documents = value["documents"].as_object_mut().unwrap();
    documents.values_mut().next().unwrap()["path"] = "../outside".into();
    std::fs::write(manifest, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(export_vault(&store, &options).is_err());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "outside data");
}

#[test]
fn editing_current_vault_does_not_modify_previous_vault() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    let original = std::fs::read(&first.files[0]).unwrap();
    let settings = options.output.join(".obsidian");
    std::fs::create_dir(&settings).unwrap();
    std::fs::write(settings.join("settings.json"), "old settings").unwrap();
    insert_document(
        &store,
        "work",
        "two",
        "another document",
        vec!["work".into()],
    );
    let next = export_vault(&store, &options).unwrap();
    let previous = next.previous_vault.unwrap();
    std::fs::write(&first.files[0], "local edit").unwrap();
    std::fs::write(settings.join("settings.json"), "new settings").unwrap();
    assert_eq!(
        std::fs::read(previous.join("work/notes/one.md")).unwrap(),
        original,
        "previous vault must not share writable file content"
    );
    assert_eq!(
        std::fs::read_to_string(previous.join(".obsidian/settings.json")).unwrap(),
        "old settings"
    );
}

#[test]
fn vault_export_is_scoped_incremental_atomic_and_reversible() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    insert_document_with_metadata(
        &store,
        "work",
        "one",
        "first body",
        vec!["work".into()],
        serde_json::json!({
            "folder": "Research",
            "attachments": [
                "https://cdn.example.test/research/diagram.png",
                "/Users/private/secret.pdf",
                "javascript:alert(1)"
            ],
            "access_token": "must-not-export"
        }),
    );
    insert_document(
        &store,
        "personal",
        "private",
        "private body",
        vec!["personal".into()],
    );
    let output = directory.path().join("Cortana Vault");
    let cancel = Arc::new(AtomicBool::new(false));
    let options = VaultExportOptions {
        output: output.clone(),
        workspaces: BTreeSet::from(["work".into()]),
        principal_acl: vec!["work".into()],
        dry_run: false,
        cancel: cancel.clone(),
        progress: None,
    };

    let first = export_vault(&store, &options).expect("first export");
    assert_eq!(first.documents, 1);
    assert_eq!(first.content_rewrites, 1);
    assert_eq!(first.deleted_documents, 0);
    let markdown = std::fs::read_to_string(&first.files[0]).expect("markdown");
    assert!(markdown.contains("cortana_document_id:"));
    assert!(markdown.contains("workspace: \"work\""));
    assert!(markdown.contains("source_id: \"one\""));
    assert!(
        markdown.contains("attachments:\n  - \"https://cdn.example.test/research/diagram.png\"")
    );
    assert!(markdown.contains("first body"));
    assert!(!markdown.contains("must-not-export"));
    assert!(!markdown.contains("/Users/private"));
    assert!(!markdown.contains("javascript:"));
    assert!(!markdown.contains("private body"));
    assert!(first.files[0].ends_with("work/notes/Research/one.md"));
    assert!(output.join(".cortana-vault.json").is_file());

    let unchanged = export_vault(&store, &options).expect("unchanged export");
    assert_eq!(unchanged.documents, 1);
    assert_eq!(unchanged.content_rewrites, 0);
    assert_eq!(unchanged.unchanged_documents, 1);

    insert_document_with_metadata(
        &store,
        "work",
        "one",
        "updated first body",
        vec!["work".into()],
        serde_json::json!({"folder": "Research", "access_token": "must-not-export"}),
    );
    let updated = export_vault(&store, &options).expect("updated export");
    assert_eq!(updated.content_rewrites, 1);
    assert!(
        updated
            .previous_vault
            .as_ref()
            .is_some_and(|path| path.is_dir())
    );
    assert!(
        std::fs::read_to_string(&updated.files[0])
            .expect("updated markdown")
            .contains("updated first body")
    );

    let personal_options = VaultExportOptions {
        workspaces: BTreeSet::from(["personal".into()]),
        principal_acl: vec!["personal".into()],
        ..options.clone()
    };
    let replaced = export_vault(&store, &personal_options).expect("replace selected scope");
    assert_eq!(replaced.documents, 1);
    assert_eq!(replaced.deleted_documents, 1);
    assert!(!replaced.files[0].to_string_lossy().contains("work"));
    let previous = replaced.previous_vault.expect("previous complete vault");
    assert!(
        std::fs::read_to_string(previous.join("work/notes/Research/one.md"))
            .expect("reversible previous document")
            .contains("updated first body")
    );
}

#[test]
fn vault_export_dry_run_and_cancellation_do_not_publish_partial_output() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    insert_document(&store, "work", "one", "first body", Vec::new());
    let output = directory.path().join("dry-run-parent/vault");
    let cancel = Arc::new(AtomicBool::new(false));
    let mut options = VaultExportOptions {
        output: output.clone(),
        workspaces: BTreeSet::from(["work".into()]),
        principal_acl: vec!["*".into()],
        dry_run: true,
        cancel: cancel.clone(),
        progress: None,
    };

    let dry_run = export_vault(&store, &options).expect("dry run");
    assert_eq!(dry_run.content_rewrites, 1);
    assert!(!output.exists());
    assert!(!output.parent().expect("output parent").exists());

    options.dry_run = false;
    cancel.store(true, Ordering::SeqCst);
    let error = export_vault(&store, &options).expect_err("cancelled export");
    assert!(error.to_string().contains("cancelled"));
    assert!(!output.exists());
}

#[test]
fn vault_export_reports_progress_and_mid_export_cancellation_keeps_previous_vault() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    insert_document(&store, "work", "one", "first body", Vec::new());
    let output = directory.path().join("vault");
    let cancel = Arc::new(AtomicBool::new(false));
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut options = VaultExportOptions {
        output: output.clone(),
        workspaces: BTreeSet::from(["work".into()]),
        principal_acl: vec!["*".into()],
        dry_run: false,
        cancel: cancel.clone(),
        progress: Some({
            let events = events.clone();
            Arc::new(move |progress| events.lock().expect("events").push(progress))
        }),
    };
    export_vault(&store, &options).expect("initial export");
    assert_eq!(
        events
            .lock()
            .expect("events")
            .last()
            .expect("completion event")
            .phase,
        "complete"
    );
    let previous_markdown =
        std::fs::read_to_string(output.join("work/notes/one.md")).expect("previous complete vault");

    insert_document(&store, "work", "one", "changed body", Vec::new());
    options.progress = Some({
        let cancel = cancel.clone();
        Arc::new(move |progress| {
            if progress.phase == "writing" {
                cancel.store(true, Ordering::SeqCst);
            }
        })
    });
    let error = export_vault(&store, &options).expect_err("cancel during staged write");
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(
        std::fs::read_to_string(output.join("work/notes/one.md")).expect("usable old vault"),
        previous_markdown
    );
    assert!(
        std::fs::read_dir(directory.path())
            .expect("temporary root")
            .flatten()
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .contains("cortana-staging"))
    );
}

#[test]
fn vault_export_refuses_unmanaged_or_symlink_destinations_and_keeps_manifest_private() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    insert_document(&store, "work", "one", "first body", Vec::new());
    let unmanaged = directory.path().join("unmanaged");
    std::fs::create_dir(&unmanaged).expect("unmanaged directory");
    std::fs::write(unmanaged.join("keep.txt"), "keep").expect("unmanaged file");
    let options = VaultExportOptions {
        output: unmanaged.clone(),
        workspaces: BTreeSet::from(["work".into()]),
        principal_acl: vec!["*".into()],
        dry_run: false,
        cancel: Arc::new(AtomicBool::new(false)),
        progress: None,
    };
    let error = export_vault(&store, &options).expect_err("unmanaged destination");
    assert!(error.to_string().contains("unmanaged directory"));
    assert_eq!(
        std::fs::read_to_string(unmanaged.join("keep.txt")).expect("preserved unmanaged file"),
        "keep"
    );

    let empty = directory.path().join("selected-empty-folder");
    std::fs::create_dir(&empty).expect("empty picker destination");
    let empty_options = VaultExportOptions {
        output: empty.clone(),
        ..options.clone()
    };
    export_vault(&store, &empty_options).expect("empty selected folder");
    assert!(empty.join(".cortana-vault.json").is_file());

    let output = directory.path().join("managed");
    let managed_options = VaultExportOptions {
        output: output.clone(),
        ..options.clone()
    };
    export_vault(&store, &managed_options).expect("managed export");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let mode = std::fs::metadata(output.join(".cortana-vault.json"))
            .expect("manifest metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let linked = directory.path().join("linked");
        symlink(&output, &linked).expect("vault symlink");
        let linked_options = VaultExportOptions {
            output: linked,
            ..managed_options
        };
        let error = export_vault(&store, &linked_options).expect_err("symlink destination");
        assert!(error.to_string().contains("symbolic link"));
    }
}

#[test]
fn vault_export_bounds_the_machine_readable_file_preview() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
    for index in 0..101 {
        insert_document(
            &store,
            "work",
            &format!("note-{index:03}"),
            "bounded body",
            Vec::new(),
        );
    }
    let report = export_vault(
        &store,
        &VaultExportOptions {
            output: directory.path().join("vault"),
            workspaces: BTreeSet::from(["work".into()]),
            principal_acl: vec!["*".into()],
            dry_run: true,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: None,
        },
    )
    .expect("bounded dry run");
    assert_eq!(report.documents, 101);
    assert_eq!(report.files.len(), 100);
    assert!(report.files_truncated);
}

#[test]
fn notes_added_to_the_vault_are_never_discarded() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    export_vault(&store, &options).unwrap();
    let own_note = options.output.join("work").join("My own note.md");
    let attachment = options.output.join("Files").join("plan.bin");
    std::fs::write(&own_note, "written by hand").unwrap();
    std::fs::create_dir(attachment.parent().unwrap()).unwrap();
    std::fs::write(&attachment, [0_u8, 159, 146]).unwrap();
    std::fs::write(options.output.join(".DS_Store"), "junk").unwrap();
    // A scheduled export runs again and again; none may lose the note or stop.
    for revision in 0..3 {
        let content = format!("revision {revision}");
        insert_document(&store, "work", "one", &content, vec!["work".into()]);
        let report = export_vault(&store, &options).expect("the export still finishes");
        assert_eq!(report.documents, 1);
        assert!(
            std::fs::read_to_string(&report.files[0])
                .unwrap()
                .contains(&content)
        );
        assert_eq!(
            std::fs::read_to_string(&own_note).unwrap(),
            "written by hand"
        );
        assert_eq!(std::fs::read(&attachment).unwrap(), [0_u8, 159, 146]);
    }
    assert!(!options.output.join(".DS_Store").exists());
}

#[test]
fn a_new_document_does_not_take_the_place_of_a_note_added_to_the_vault() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let options = work_options(directory.path());
    let first = export_vault(&store, &options).unwrap();
    let own_note = first.files[0].with_file_name("Two.md");
    std::fs::write(&own_note, "written by hand").unwrap();
    for revision in 0..2 {
        insert_document(
            &store,
            "work",
            "two",
            &format!("from the source {revision}"),
            vec!["work".into()],
        );
        let report = export_vault(&store, &options).expect("both fit");
        assert_eq!(report.documents, 2);
        assert_eq!(
            std::fs::read_to_string(&own_note).unwrap(),
            "written by hand"
        );
        let markdown = report
            .files
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect::<String>();
        assert!(markdown.contains(&format!("from the source {revision}")));
        assert!(markdown.contains("canonical"));
    }
}

#[test]
fn a_note_edited_while_the_vault_is_exported_is_not_replaced_by_its_old_text() {
    let (directory, store) = open_store();
    insert_document(&store, "work", "one", "canonical", vec!["work".into()]);
    let mut options = work_options(directory.path());
    export_vault(&store, &options).unwrap();
    let own_note = options.output.join("My own note.md");
    std::fs::write(&own_note, "draft").unwrap();
    insert_document(&store, "work", "one", "changed", vec!["work".into()]);
    let edited = own_note.clone();
    options.progress = Some(Arc::new(move |progress| {
        if progress.phase == "writing" {
            std::fs::write(&edited, "draft, now finished").unwrap();
        }
    }));
    let error = export_vault(&store, &options).expect_err("the note changed underneath");
    assert!(
        error.to_string().contains("while it was exported"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(&own_note).unwrap(),
        "draft, now finished"
    );
    options.progress = None;
    export_vault(&store, &options).expect("the next export finishes");
    assert_eq!(
        std::fs::read_to_string(&own_note).unwrap(),
        "draft, now finished"
    );
}

#[test]
fn documents_changed_during_the_scan_are_exported_exactly_once() {
    let (directory, store) = open_store();
    let started = Utc::now() - chrono::Duration::days(1);
    let entry = |index: i64, updated_at| Document {
        source: "notes".into(),
        source_id: format!("doc-{index:03}"),
        title: format!("Note {index}"),
        content: format!("body {index}"),
        uri: None,
        updated_at,
        project: "work".into(),
        acl: vec!["work".into()],
        metadata: serde_json::json!({}),
    };
    for index in 0..150 {
        store
            .upsert(
                &entry(index, started - chrono::Duration::minutes(index)),
                &[(format!("body {index}"), vec![1.0; 16])],
            )
            .unwrap();
    }
    let mut options = work_options(directory.path());
    let writer = Mutex::new(Store::open(&directory.path().join("store.sqlite3")).unwrap());
    options.progress = Some(Arc::new(move |progress| {
        if progress.phase == "scanning" && progress.documents_completed == 50 {
            let writer = writer.lock().unwrap();
            // Not yet read: moves ahead of the scan position.
            writer.refresh_timestamp(&entry(140, Utc::now())).unwrap();
            // Already read: moves behind the scan position.
            writer
                .refresh_timestamp(&entry(3, started - chrono::Duration::days(9)))
                .unwrap();
        }
    }));
    let report = export_vault(&store, &options).unwrap();
    assert_eq!(report.documents, 150);
    let mut names = std::fs::read_dir(options.output.join("work/notes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        (0..150)
            .map(|index| format!("doc-{index:03}.md"))
            .collect::<Vec<_>>()
    );
}
