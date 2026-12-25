//! Randomized checks of the store and of device sync against small models.
//!
//! Every run is a seed, so a failure names what to repeat:
//! `CORTANA_MODEL_SEED=<seed> CORTANA_MODEL_RUNS=1 cargo test -p cortana-core --lib model_tests`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{Duration, Utc};
use rusqlite::params;
use tempfile::TempDir;

use crate::device_identity;
use crate::memory::MemoryInput;
use crate::model::Document;
use crate::store::{Store, stable_id};
use crate::sync_engine::{ApplyReport, SYNC_SELF_DEVICE_META, SyncExport};

/// SplitMix64: enough randomness for choosing steps, and no dependency.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(limit).expect("limit")).expect("index")
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

fn seeds(default_runs: u64) -> impl Iterator<Item = u64> {
    let read = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
    };
    let first = read("CORTANA_MODEL_SEED").unwrap_or(1_u64);
    first..first + read("CORTANA_MODEL_RUNS").unwrap_or(default_runs)
}

fn trace(line: impl FnOnce() -> String) {
    if std::env::var_os("CORTANA_MODEL_TRACE").is_some() {
        eprintln!("{}", line());
    }
}

fn document(name: &str, word: &str, acl: &[&str]) -> Document {
    Document {
        source: "model".into(),
        source_id: name.into(),
        title: format!("title {name}"),
        content: format!("first {word} part second {word} part"),
        uri: None,
        updated_at: Utc::now(),
        project: "demo".into(),
        acl: acl.iter().map(|label| (*label).to_string()).collect(),
        metadata: serde_json::json!({}),
    }
}

fn chunks(word: &str) -> Vec<(String, Vec<f32>)> {
    vec![
        (format!("first {word} part"), vec![1.0, 0.0]),
        (format!("second {word} part"), vec![0.0, 1.0]),
    ]
}

fn memory(
    word: &str,
    key: Option<String>,
    supersedes: Option<String>,
    acl: &[&str],
) -> MemoryInput {
    MemoryInput {
        kind: "semantic".into(),
        project: "demo".into(),
        title: "fact".into(),
        content: format!("the {word} fact"),
        source: "model".into(),
        source_id: String::new(),
        dedupe_key: key,
        confidence: 0.9,
        importance: 0.8,
        acl: acl.iter().map(|label| (*label).to_string()).collect(),
        provenance: serde_json::json!({}),
        supersedes_id: supersedes,
        valid_until: None,
    }
}

fn rows(store: &Store, sql: &str) -> Vec<String> {
    let connection = store.sync_write_connection().lock().expect("lock");
    let mut statement = connection.prepare(sql).expect("prepare");
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("rows")
}

fn count(store: &Store, sql: &str) -> i64 {
    store
        .sync_write_connection()
        .lock()
        .expect("lock")
        .query_row(sql, [], |row| row.get(0))
        .expect("count")
}

/// Every derived table describes exactly the canonical rows.
fn check_derived(store: &Store, context: &str) {
    for (what, sql) in [
        (
            "chunk without its search row",
            "SELECT COUNT(*) FROM chunks c JOIN documents d ON d.id=c.document_id
             WHERE NOT EXISTS(SELECT 1 FROM chunks_fts f
               WHERE f.rowid=c.rowid AND f.chunk_id=c.id AND f.content=c.content AND f.title=d.title)",
        ),
        (
            "search row without its chunk",
            "SELECT COUNT(*) FROM chunks_fts f
             WHERE NOT EXISTS(SELECT 1 FROM chunks c WHERE c.rowid=f.rowid AND c.id=f.chunk_id)",
        ),
        (
            "vector without its chunk",
            "SELECT COUNT(*) FROM chunk_vectors v
             WHERE NOT EXISTS(SELECT 1 FROM chunks c WHERE c.rowid=v.rowid)",
        ),
        (
            "memory without its search row",
            "SELECT COUNT(*) FROM memories m WHERE m.status<>'retracted'
             AND NOT EXISTS(SELECT 1 FROM memories_fts f WHERE f.rowid=m.rowid
               AND f.memory_id=m.id AND f.title=m.title AND f.content=m.content)",
        ),
        (
            "search row without its memory",
            "SELECT COUNT(*) FROM memories_fts f WHERE NOT EXISTS(
               SELECT 1 FROM memories m WHERE m.rowid=f.rowid AND m.id=f.memory_id
                 AND m.status<>'retracted')",
        ),
        (
            "forgotten memory with text",
            "SELECT COUNT(*) FROM memories WHERE status='retracted' AND content<>''",
        ),
        (
            "row with a missing parent",
            "SELECT COUNT(*) FROM pragma_foreign_key_check",
        ),
    ] {
        assert_eq!(count(store, sql), 0, "{context}: {what}");
    }
}

type RememberedText = (String, &'static str, Vec<&'static str>, Option<String>);

#[derive(Clone, Default)]
struct Model {
    /// Name to unique word and labels.
    documents: BTreeMap<String, (String, Vec<&'static str>)>,
    /// ID to unique word, status, labels and key.
    memories: BTreeMap<String, RememberedText>,
}

fn check_store(store: &Store, model: &Model, context: &str) {
    check_derived(store, context);
    store.integrity_check().expect("integrity");
    let everyone = ["*".to_string()];
    for principal in ["team", "private"] {
        let labels = [principal.to_string()];
        let visible = |acl: &[&str]| acl.is_empty() || acl.contains(&principal);
        for (name, (word, acl)) in &model.documents {
            let found = store
                .lexical_ids_scoped(word, Some("demo"), None, 10, &labels)
                .expect("search");
            assert_eq!(
                found.len(),
                if visible(acl) { 2 } else { 0 },
                "{context}: {name}"
            );
        }
        for (id, (word, status, acl, _)) in &model.memories {
            let found = store
                .recall_memories(word, Some("demo"), None, 10, &labels)
                .expect("recall");
            // A memory without labels gets the one of its workspace.
            let expected = *status == "active" && !acl.is_empty() && visible(acl);
            assert_eq!(
                found.iter().any(|hit| hit.memory.id == *id),
                expected,
                "{context}: memory {id}"
            );
        }
    }
    let listed = rows(store, "SELECT source_id FROM documents ORDER BY source_id");
    assert_eq!(
        listed,
        model.documents.keys().cloned().collect::<Vec<_>>(),
        "{context}"
    );
    for (id, (_, status, _, _)) in &model.memories {
        let stored = store.memory(id).expect("read").expect("memory");
        assert_eq!(stored.status, *status, "{context}: {id}");
    }
    assert_eq!(
        count(store, "SELECT COUNT(*) FROM memories"),
        i64::try_from(model.memories.len()).expect("count"),
        "{context}"
    );
    let hits = store
        .lexical_ids_scoped("part", Some("demo"), None, 50, &everyone)
        .expect("search");
    assert_eq!(hits.len(), model.documents.len() * 2, "{context}");
}

const LABELS: [&[&str]; 3] = [&[], &["team"], &["private"]];

#[test]
fn the_store_agrees_with_a_model_over_random_operations() {
    for seed in seeds(6) {
        let mut random = Random(seed);
        let directory = TempDir::new().expect("temp dir");
        let path = directory.path().join("store.sqlite3");
        // Two connections, as the server and a command line run have.
        let mut stores = [
            Store::open(&path).expect("open"),
            Store::open(&path).expect("open again"),
        ];
        let mut model = Model::default();
        let mut saved: Option<(std::path::PathBuf, Model)> = None;
        for step in 0..60 {
            let operation = random.below(14);
            let context = format!("seed {seed} step {step} operation {operation}");
            trace(|| context.clone());
            let store = &stores[random.below(2)];
            let word = format!("word{seed}x{step}");
            let name = format!("doc{}", random.below(5));
            let labels = LABELS[random.below(3)];
            let pick = |random: &mut Random, status: &str| {
                // IDs are random, so order by the word to repeat a seed.
                let mut found: Vec<_> = model
                    .memories
                    .iter()
                    .filter(|(_, memory)| memory.1 == status)
                    .map(|(id, memory)| (&memory.0, id))
                    .collect();
                found.sort();
                (!found.is_empty()).then(|| found[random.below(found.len())].1.clone())
            };
            match operation {
                0..=2 => {
                    let written = store
                        .upsert(&document(&name, &word, labels), &chunks(&word))
                        .expect("write");
                    assert!(written, "{context}");
                    model.documents.insert(name, (word, labels.to_vec()));
                }
                3 => {
                    // The same content again.
                    if let Some((word, labels)) = model.documents.get(&name) {
                        store
                            .upsert(&document(&name, word, labels), &chunks(word))
                            .expect("write");
                    }
                }
                4 => {
                    model.documents.remove(&name);
                    let seen: Vec<_> = model.documents.keys().cloned().collect();
                    store.reconcile("model", "demo", &seen).expect("reconcile");
                }
                5 => {
                    store
                        .backfill_project_acls(&[("demo".into(), vec!["team".into()])])
                        .expect("label");
                    for (_, labels) in model.documents.values_mut() {
                        if labels.is_empty() {
                            labels.push("team");
                        }
                    }
                }
                6 | 7 => {
                    let key = random.chance(50).then(|| format!("key{}", random.below(3)));
                    let holder = model
                        .memories
                        .iter()
                        .find(|(_, memory)| key.is_some() && memory.3 == key)
                        .map(|(id, memory)| (id.clone(), memory.1));
                    let result = store.remember(&memory(&word, key.clone(), None, labels));
                    match holder {
                        Some((_, status)) if status != "active" => {
                            assert!(result.is_err(), "{context}");
                        }
                        holder => {
                            let stored = result.expect("remember");
                            if let Some((id, _)) = holder {
                                assert_eq!(id, stored.id, "{context}");
                            }
                            model
                                .memories
                                .insert(stored.id, (word, "active", labels.to_vec(), key));
                        }
                    }
                }
                8 => {
                    if let Some(old) = pick(&mut random, "active") {
                        let new = store
                            .remember(&memory(&word, None, Some(old.clone()), labels))
                            .expect("supersede");
                        model.memories.get_mut(&old).expect("old").1 = "superseded";
                        model
                            .memories
                            .insert(new.id, (word, "active", labels.to_vec(), None));
                    }
                }
                9 | 10 => {
                    let status = ["active", "superseded", "retracted"][random.below(3)];
                    if let Some(id) = pick(&mut random, status) {
                        assert_eq!(
                            store.forget_memory(&id).expect("forget"),
                            status != "retracted",
                            "{context}"
                        );
                        model.memories.get_mut(&id).expect("memory").1 = "retracted";
                    }
                }
                11 => {
                    store
                        .sync_write_connection()
                        .lock()
                        .expect("lock")
                        .execute_batch("VACUUM")
                        .expect("vacuum");
                }
                12 => {
                    let backup = directory.path().join(format!("backup-{step}.sqlite3"));
                    store.backup(&backup).expect("backup");
                    saved = Some((backup, model.clone()));
                }
                _ => {
                    if let Some((backup, before)) = saved.clone() {
                        drop(stores);
                        Store::restore(&path, &backup, None).expect("restore");
                        model = before;
                        stores = [
                            Store::open(&path).expect("open"),
                            Store::open(&path).expect("open again"),
                        ];
                    }
                }
            }
            check_store(&stores[random.below(2)], &model, &context);
        }
    }
}

struct Device {
    guard: TempDir,
    name: String,
    store: Store,
    skew: Duration,
}

impl Device {
    /// Date what this device just wrote by its own clock, the way the journal
    /// does: never earlier than the version the change was made on.
    fn skewed<T>(&self, write: impl FnOnce(&Store) -> T) -> T {
        let high = count(
            &self.store,
            "SELECT COALESCE(MAX(journal_id),0) FROM sync_journal",
        );
        let result = write(&self.store);
        let mut connection = self.store.sync_write_connection().lock().expect("lock");
        let transaction = connection.transaction().expect("transaction");
        let entries: Vec<(i64, String, String, i64)> = transaction
            .prepare(
                "SELECT journal_id,object_kind,object_id,revision FROM sync_journal
                 WHERE journal_id>?1 ORDER BY journal_id",
            )
            .expect("prepare")
            .query_map([high], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("entries");
        for (journal_id, kind, id, revision) in entries {
            let before: Option<String> = transaction
                .query_row(
                    "SELECT MAX(changed_at) FROM sync_journal
                     WHERE object_kind=?1 AND object_id=?2 AND revision=?3-1",
                    params![kind, id, revision],
                    |row| row.get(0),
                )
                .expect("before");
            let own = Utc::now() + self.skew;
            let after = before
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                .map(|value| value.with_timezone(&Utc) + Duration::milliseconds(1));
            transaction
                .execute(
                    "UPDATE sync_journal SET changed_at=?2 WHERE journal_id=?1",
                    params![
                        journal_id,
                        after.map_or(own, |after| after.max(own)).to_rfc3339()
                    ],
                )
                .expect("date");
        }
        transaction.commit().expect("commit");
        result
    }

    fn document(&self, name: &str) -> Option<(String, String)> {
        self.store
            .sync_write_connection()
            .lock()
            .expect("lock")
            .query_row(
                "SELECT content,acl_json FROM documents WHERE id=?1",
                [stable_id("model", name)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok()
    }
}

fn deliver(export: &SyncExport, from: &str, to: &Store) -> anyhow::Result<ApplyReport> {
    to.sync_import_bundle(
        from,
        Some(&export.fence),
        export.entries.clone(),
        export.up_to,
    )
}

fn state(store: &Store) -> (Vec<String>, Vec<String>) {
    (
        rows(
            store,
            "SELECT source_id||' '||content||' '||acl_json FROM documents ORDER BY id",
        ),
        rows(
            store,
            "SELECT id||' '||status||' '||content||' '||COALESCE(dedupe_key,'-')||' '||acl_json
             FROM memories ORDER BY id",
        ),
    )
}

fn settle(devices: &[Device; 3], may_quarantine: bool, context: &str) {
    for _ in 0..8 {
        for from in 0..3 {
            for to in 0..3 {
                if from == to {
                    continue;
                }
                let export = devices[from]
                    .store
                    .sync_export_bundle(&devices[to].name, 100)
                    .expect("export");
                let report =
                    deliver(&export, &devices[from].name, &devices[to].store).expect("deliver");
                trace(|| format!("settle {from}->{to} {report:?}"));
                assert!(
                    may_quarantine || (!report.quarantined && report.quarantined_entries == 0),
                    "{context}: {report:?}"
                );
            }
        }
        if (1..3).all(|other| state(&devices[0].store) == state(&devices[other].store))
            && devices.iter().enumerate().all(|(from, device)| {
                devices.iter().enumerate().all(|(to, peer)| {
                    from == to
                        || device
                            .store
                            .sync_export_bundle(&peer.name, 100)
                            .expect("export")
                            .entries
                            .is_empty()
                })
            })
        {
            return;
        }
    }
    for device in devices {
        trace(|| {
            let journal = rows(
                &device.store,
                "SELECT journal_id||' '||object_kind||' '||object_id||' r'||revision||' by '
                   ||origin_device||' '||substr(fingerprint,1,14)||' '||changed_at
                 FROM sync_journal ORDER BY object_id,journal_id",
            );
            format!("{} {:?} {journal:#?}", device.name, device.skew)
        });
    }
    panic!(
        "{context}: the devices never agree\n{:#?}",
        devices
            .iter()
            .map(|device| state(&device.store))
            .collect::<Vec<_>>()
    );
}

#[test]
fn three_devices_agree_whatever_order_their_bundles_arrive_in() {
    for seed in seeds(4) {
        let mut random = Random(seed);
        // The owner's answers to conflicts, and restored backups, may bring
        // back what was deleted. The devices still have to agree then.
        let owner_decides = seed % 3 == 1;
        let restores = seed % 3 == 2;
        let mut devices = ["alpha", "beta", "gamma"].map(|name| {
            let guard = TempDir::new().expect("temp dir");
            let store = Store::open(&guard.path().join("store.sqlite3")).expect("open");
            if random.chance(30) {
                // Saved before the device was paired.
                store
                    .upsert(&document("doc0", name, &[]), &chunks(name))
                    .expect("write");
                store
                    .remember(&memory(name, Some("key0".into()), None, &[]))
                    .expect("remember");
            }
            if restores {
                // A restore wants the whole identity, which takes longer.
                device_identity::initialize(&store, name, 100).expect("identity");
            } else {
                store
                    .meta_set(SYNC_SELF_DEVICE_META, name)
                    .expect("identity");
            }
            let name = store.sync_self_device().expect("read").expect("identity");
            Device {
                guard,
                name,
                store,
                skew: Duration::minutes([-90, 0, 0, 90][random.below(4)]),
            }
        });
        // Every bundle ever made: any may arrive late, twice or never.
        let mut bundles: Vec<(usize, usize, SyncExport)> = Vec::new();
        let mut backups: Vec<(usize, std::path::PathBuf)> = Vec::new();
        for round in 0..4 {
            // What this round did, by object, to tell what the outcome may be.
            let mut written = BTreeSet::new();
            let mut deleted = BTreeSet::new();
            let mut restricted = BTreeSet::new();
            let mut edited = BTreeSet::new();
            let mut forgotten = BTreeSet::new();
            for step in 0..25 {
                let at = random.below(3);
                let device = &devices[at];
                let operation = random.below(15);
                let word = format!("w{round}x{step}");
                let name = format!("doc{}", random.below(4));
                trace(|| {
                    format!(
                        "round {round} step {step}: {} operation {operation} {name}",
                        device.name
                    )
                });
                let memories = |status: &str| {
                    rows(
                        &device.store,
                        &format!("SELECT id FROM memories WHERE status='{status}' ORDER BY rowid"),
                    )
                };
                match operation {
                    0 | 1 => {
                        // Labels are only ever added, as `acl apply` does.
                        let held = device.document(&name);
                        let labels: &[&str] = match &held {
                            Some((_, acl)) if acl != "[]" => &["team"],
                            _ if random.chance(30) => &["team"],
                            _ => &[],
                        };
                        if !labels.is_empty() {
                            restricted.insert(name.clone());
                        }
                        written.insert(name.clone());
                        device.skewed(|store| {
                            store
                                .upsert(&document(&name, &word, labels), &chunks(&word))
                                .expect("write");
                        });
                    }
                    2 => {
                        if device.document(&name).is_some() {
                            let keep: Vec<_> =
                                rows(&device.store, "SELECT source_id FROM documents")
                                    .into_iter()
                                    .filter(|other| *other != name)
                                    .collect();
                            device.skewed(|store| {
                                store.reconcile("model", "demo", &keep).expect("delete");
                            });
                            deleted.insert(name);
                        }
                    }
                    3 => {
                        let key = random.chance(60).then(|| format!("key{}", random.below(3)));
                        let result =
                            device.skewed(|store| store.remember(&memory(&word, key, None, &[])));
                        if let Ok(stored) = result {
                            edited.insert(stored.id);
                        }
                    }
                    4 => {
                        if let Some(old) = memories("active").first() {
                            device.skewed(|store| {
                                store
                                    .remember(&memory(&word, None, Some(old.clone()), &[]))
                                    .expect("supersede");
                            });
                        }
                    }
                    5 => {
                        let ids = memories(["active", "superseded"][random.below(2)]);
                        if !ids.is_empty() {
                            let id = ids[random.below(ids.len())].clone();
                            device.skewed(|store| store.forget_memory(&id).expect("forget"));
                            forgotten.insert(id);
                        }
                    }
                    12 => {
                        device.skewed(|store| {
                            store
                                .backfill_project_acls(&[("demo".into(), vec!["team".into()])])
                                .expect("label");
                        });
                        // For a peer this is an edit like any other: it may
                        // win over a deletion this device did not know of.
                        let labelled = rows(&device.store, "SELECT source_id FROM documents");
                        written.extend(labelled.iter().cloned());
                        restricted.extend(labelled);
                    }
                    13 if owner_decides => {
                        let open = device.store.sync_list_conflicts(50).expect("conflicts");
                        if !open.is_empty() {
                            let conflict = open[random.below(open.len())].conflict_id;
                            let accept = random.chance(50);
                            let answer = device
                                .skewed(|store| store.sync_resolve_conflict(conflict, accept));
                            trace(|| format!("  answer {accept} {answer:?}"));
                        }
                    }
                    14 if restores => {
                        let path = device.guard.path().join("store.sqlite3");
                        let own: Vec<_> = backups.iter().filter(|(of, _)| *of == at).collect();
                        if own.is_empty() || random.chance(50) {
                            let backup = device
                                .guard
                                .path()
                                .join(format!("backup-{round}-{step}.sqlite3"));
                            device.store.backup(&backup).expect("backup");
                            backups.push((at, backup));
                        } else {
                            let backup = own[random.below(own.len())].1.clone();
                            devices[at].store =
                                Store::open(&device.guard.path().join("closed.sqlite3"))
                                    .expect("open");
                            Store::restore(&path, &backup, None).expect("restore");
                            devices[at].store = Store::open(&path).expect("open");
                        }
                    }
                    6..=8 => {
                        let to = (at + 1 + random.below(2)) % 3;
                        let limit = 1 + random.below(6);
                        let export = device
                            .store
                            .sync_export_bundle(&devices[to].name, limit)
                            .expect("export");
                        bundles.push((at, to, export));
                    }
                    _ => {
                        if !bundles.is_empty() {
                            let (from, to, export) = &bundles[random.below(bundles.len())];
                            let report = deliver(export, &devices[*from].name, &devices[*to].store);
                            trace(|| format!("  deliver {from}->{to} {report:?}"));
                        }
                    }
                }
                check_derived(
                    &devices[at].store,
                    &format!("seed {seed} round {round} step {step}"),
                );
            }
            let context = format!("seed {seed} round {round}");
            settle(&devices, restores, &context);
            for device in &devices {
                let context = format!("{context} on {}", device.name);
                check_derived(&device.store, &context);
                if owner_decides || restores {
                    continue;
                }
                for name in deleted.difference(&written) {
                    assert!(
                        device.document(name).is_none(),
                        "{context}: {name} came back"
                    );
                }
                for name in restricted.difference(&deleted) {
                    let (_, acl) = device.document(name).expect("kept");
                    assert_eq!(acl, "[\"team\"]", "{context}: {name} is open to everyone");
                }
                for id in forgotten.difference(&edited) {
                    let memory = device.store.memory(id).expect("read").expect("kept");
                    assert_eq!(memory.status, "retracted", "{context}: {id} came back");
                }
            }
            if restores {
                continue;
            }
            // Old bundles that turn up after everything settled change nothing.
            let settled = state(&devices[0].store);
            for _ in 0..10 {
                if bundles.is_empty() {
                    break;
                }
                let (from, to, export) = &bundles[random.below(bundles.len())];
                let _ = deliver(export, &devices[*from].name, &devices[*to].store);
                assert_eq!(
                    state(&devices[*to].store),
                    settled,
                    "{context}: late bundle"
                );
            }
        }
    }
}
