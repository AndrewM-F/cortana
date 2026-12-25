//! Revisioned change journal and encrypted sync-bundle application
//! (`cortana.sync.bundle.v1`).
//!
//! Implements the store half of ADR 0003's encrypted personal multi-device
//! mode: a per-object revision journal with tombstones, per-peer watermarks,
//! deterministic conflict resolution with a user-reviewable conflict queue,
//! and atomic bundle application so a partial transfer can never become a
//! revision authority. Derived state (chunks, embeddings, code indexes) is
//! never synchronized; it is rebuilt locally after a bundle applies.

use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

use crate::store::{PendingChunkFtsDeletes, Store, bump_corpus_revision, bump_memory_revision};

pub const SYNC_SELF_DEVICE_META: &str = "sync.self_device";
/// Random identifier of this store's journal ID space. A restore replaces it.
pub const SYNC_INCARNATION_META: &str = "sync.incarnation";
/// Number of restores in this store's lineage. Zero means never restored.
pub const SYNC_GENERATION_META: &str = "sync.generation";
/// Minimum peer acknowledgement at the last journal compaction. Imports only
/// re-run compaction once acknowledgements have advanced past it.
const SYNC_COMPACTED_THROUGH_META: &str = "sync.compacted_through";
/// Journal history a store keeps while no sync peer is registered. Older
/// superseded entries are compacted; every object's latest entry stays, so a
/// device that pairs later receives the full current state instead of the
/// history (see [`compact_journal_by_retention`]).
pub const SYNC_JOURNAL_RETENTION_DAYS: i64 = 30;
/// Unix time of the last no-peer retention pass. Journaled writes run the
/// pass at most once per [`SYNC_RETENTION_CHECK_INTERVAL_SECONDS`].
const SYNC_RETENTION_CHECKED_META: &str = "sync.retention_checked_at";
const SYNC_RETENTION_CHECK_INTERVAL_SECONDS: i64 = 6 * 60 * 60;
/// Set once content from before this store had a device identity is journaled.
const SYNC_EXISTING_JOURNALED_META: &str = "sync.existing_content_journaled";
/// How long journaling that content may hold the write lock at a time, and how
/// long it then leaves the lock free. Other processes give up after 5 seconds.
const EXISTING_CONTENT_BATCH_TIME: std::time::Duration = std::time::Duration::from_millis(100);
const EXISTING_CONTENT_BATCH_PAUSE: std::time::Duration = std::time::Duration::from_millis(30);
const DOCUMENT_COLUMNS: &[&str] = &[
    "id",
    "source",
    "source_id",
    "title",
    "uri",
    "content_hash",
    "updated_at",
    "project",
    "acl_json",
    "metadata_json",
    "content",
];
const MEMORY_COLUMNS: &[&str] = &[
    "id",
    "kind",
    "content_type",
    "retention_tier",
    "scope",
    "project",
    "title",
    "content",
    "source",
    "source_id",
    "dedupe_key",
    "confidence",
    "importance",
    "status",
    "acl_json",
    "provenance_json",
    "observed_at",
    "valid_from",
    "valid_until",
    "supersedes_id",
    "created_at",
    "updated_at",
];

/// One journal entry with its full payload, as transferred in a bundle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncEntry {
    pub journal_id: i64,
    pub object_kind: String,
    pub object_id: String,
    pub revision: i64,
    pub origin_device: String,
    pub fingerprint: String,
    pub tombstone: bool,
    pub changed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

/// Restore-fencing facts that travel inside every sealed bundle payload.
///
/// Journal IDs are only comparable within one `incarnation` of one device. A
/// restore starts a new incarnation, so a peer can tell that "journal 3" now
/// means something different, and a receiver can tell that the sender
/// acknowledged more than it still holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFence {
    /// The sender's journal incarnation.
    pub incarnation: String,
    /// The sender's restore count; zero means its lineage was never restored.
    pub generation: i64,
    /// Highest journal ID the sender has ever issued in this incarnation.
    pub journal_high_water: i64,
    /// The sender's acknowledged watermark for the receiver: it asserts the
    /// receiver already holds everything at or below this journal ID.
    pub base_watermark: i64,
    /// What the sender has imported from the receiver's journal...
    pub ack_for_peer: i64,
    /// ...and which receiver incarnation that watermark counts in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_peer_incarnation: Option<String>,
}

/// One exported page: entries, the watermark to acknowledge, and the fence.
#[derive(Debug, Clone)]
pub struct SyncExport {
    pub entries: Vec<SyncEntry>,
    pub up_to: i64,
    pub fence: SyncFence,
}

impl SyncExport {
    /// The JSON body a sealed bundle carries.
    pub fn payload(&self, sender_device: Option<String>) -> Value {
        let mut payload = json!({
            "entries": self.entries,
            "up_to_journal_id": self.up_to,
            "fence": self.fence,
        });
        if let Some(sender) = sender_device {
            payload["sender_device"] = json!(sender);
        }
        payload
    }
}

/// Entries, watermark, and optional fence read back from a bundle payload.
/// Bundles from binaries that predate fencing carry no fence.
pub fn parse_sync_payload(payload: &Value) -> Result<(Vec<SyncEntry>, i64, Option<SyncFence>)> {
    let entries: Vec<SyncEntry> = serde_json::from_value(
        payload
            .get("entries")
            .cloned()
            .context("bundle payload is missing entries")?,
    )?;
    let up_to = payload
        .get("up_to_journal_id")
        .and_then(Value::as_i64)
        .context("bundle payload is missing the watermark")?;
    let fence = payload
        .get("fence")
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<SyncFence>(value.clone()))
        .transpose()
        .context("bundle fence is invalid")?;
    Ok((entries, up_to, fence))
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyReport {
    /// The peer's journal incarnation changed (it was restored): its cursors
    /// were reset and its state is reconciled against ours as a recovery.
    pub peer_restored: bool,
    /// The bundle assumed we already held journal IDs we do not (we were
    /// restored, or lost a bundle): nothing was applied, and our next bundle
    /// to the peer carries the facts it needs to resend from our watermark.
    pub needs_resync: bool,
    /// Every entry was already received from this peer's current incarnation
    /// (a replayed or delayed older bundle): nothing changed and no watermark
    /// or acknowledgement moved.
    pub stale_replay: bool,
    /// The bundle came from an incarnation the peer has since replaced by a
    /// restore (it was queued before the restore). Its entries were reconciled
    /// as recovery candidates without reopening that incarnation's cursors,
    /// watermark or acknowledgement.
    pub stale_incarnation: bool,
    /// The bundle contradicts what this peer's current incarnation already
    /// delivered (its journal went backwards, or reused an ID for different
    /// content) and cannot be told apart from a rollback outside the fenced
    /// restore path. Nothing was applied; the bundle is kept in
    /// `sync_quarantine` for owner review.
    pub quarantined: bool,
    /// Entries older than a later received entry for the same object whose
    /// content this device cannot prove it received. They were not applied
    /// and are kept in `sync_quarantine`; the rest of the bundle applied.
    pub quarantined_entries: usize,
    pub applied: usize,
    pub acknowledged: usize,
    pub tombstones_applied: usize,
    pub conflicts_resolved_remote: usize,
    pub conflicts_recorded_local: usize,
    pub entries: usize,
    pub up_to_journal_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncConflictRecord {
    pub conflict_id: i64,
    pub object_kind: String,
    pub object_id: String,
    pub local_revision: i64,
    pub remote_revision: i64,
    pub local_origin: String,
    pub remote_origin: String,
    pub resolution: String,
    pub remote_tombstone: bool,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

struct PendingSyncConflict {
    local_revision: i64,
    kind: String,
    object_id: String,
    resolution: String,
    remote_origin: String,
    payload_json: String,
    remote_tombstone: i64,
    local_payload_json: Option<String>,
    remote_peer_device: Option<String>,
    remote_journal_id: Option<i64>,
    remote_fingerprint: Option<String>,
    remote_changed_at: Option<String>,
}

fn fingerprint_value(parts: &[Value]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"cortana.sync.fingerprint.v1");
    for part in parts {
        hasher.update([0x1f]);
        hasher.update(part.to_string().as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").expect("formatting cannot fail");
    }
    format!("sha256:{hex}")
}

fn sync_entry_digest(entry: &SyncEntry) -> Result<String> {
    // Export intentionally resolves a journal row's payload from the current
    // canonical object, so an older journal ID can carry a newer payload after
    // a delayed acknowledgement. Digest only the immutable journal metadata.
    let serialized = serde_json::to_vec(&json!({
        "journal_id": entry.journal_id,
        "object_kind": entry.object_kind,
        "object_id": entry.object_id,
        "revision": entry.revision,
        "origin_device": entry.origin_device,
        "fingerprint": entry.fingerprint,
        "tombstone": entry.tombstone,
        "changed_at": entry.changed_at,
    }))?;
    let digest = Sha256::digest(serialized);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").expect("formatting cannot fail");
    }
    Ok(format!("sha256:{hex}"))
}

fn export_pending_entries(
    transaction: &Transaction<'_>,
    peer_device: &str,
    limit: usize,
) -> Result<(Vec<SyncEntry>, i64)> {
    let watermark: i64 = transaction
        .query_row(
            "SELECT acked_watermark FROM sync_watermarks WHERE peer_device=?1",
            params![peer_device],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let mut statement = transaction.prepare(
        "SELECT journal.journal_id, journal.object_kind, journal.object_id, journal.revision,
                journal.origin_device, journal.fingerprint, journal.tombstone, journal.changed_at
         FROM sync_journal AS journal
         WHERE journal.journal_id > ?1
           AND NOT EXISTS (
             SELECT 1 FROM sync_journal AS later
             WHERE later.object_kind=journal.object_kind
               AND later.object_id=journal.object_id
               AND later.journal_id > journal.journal_id
           )
         ORDER BY journal.journal_id LIMIT ?2",
    )?;
    let entries = statement
        .query_map(
            params![watermark, i64::try_from(limit).unwrap_or(i64::MAX)],
            |row| {
                Ok(SyncEntry {
                    journal_id: row.get(0)?,
                    object_kind: row.get(1)?,
                    object_id: row.get(2)?,
                    revision: row.get(3)?,
                    origin_device: row.get(4)?,
                    fingerprint: row.get(5)?,
                    tombstone: row.get::<_, i64>(6)? != 0,
                    changed_at: row.get(7)?,
                    payload: None,
                })
            },
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let up_to = entries
        .last()
        .map(|entry| entry.journal_id)
        .unwrap_or(watermark);
    Ok((entries, up_to))
}

fn hydrate_exported_payloads(
    transaction: &Transaction<'_>,
    entries: &mut [SyncEntry],
) -> Result<()> {
    for entry in entries {
        if entry.tombstone {
            continue;
        }
        // Export lists only each object's latest entry, so a live latest entry
        // without a canonical row means the journal and tables disagree.
        let payload = object_payload(transaction, &entry.object_kind, &entry.object_id)?;
        ensure!(
            payload.is_some(),
            "latest sync journal entry is missing its object payload"
        );
        entry.payload = payload;
    }
    Ok(())
}

fn columns_for_kind(kind: &str) -> Result<(&'static [&'static str], &'static str)> {
    match kind {
        "document" => Ok((DOCUMENT_COLUMNS, "documents")),
        "memory" => Ok((MEMORY_COLUMNS, "memories")),
        other => bail!("unsupported sync object kind {other}"),
    }
}

fn row_fingerprint_in_transaction(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
) -> Result<Option<String>> {
    let (columns, table) = columns_for_kind(kind)?;
    let sql = format!("SELECT {} FROM {table} WHERE id = ?1", columns.join(", "));
    let mut statement = transaction.prepare_cached(&sql)?;
    let mut rows = statement.query(params![object_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut parts = Vec::with_capacity(columns.len());
    for index in 0..columns.len() {
        parts.push(json_value_from_column(row, index)?);
    }
    Ok(Some(fingerprint_value(&parts)))
}

/// Convert a column value into JSON, mirroring SQLite storage affinity.
fn json_value_from_column(row: &rusqlite::Row<'_>, index: usize) -> Result<Value> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(value) => json!(value),
        ValueRef::Real(value) => json!(value),
        ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(blob) => json!(BASE64_STANDARD.encode(blob)),
    })
}

/// SQLite value from a JSON payload value for dynamic bundle inserts.
fn column_value(value: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as SqliteValue;
    match value {
        Value::Null => SqliteValue::Null,
        Value::Bool(flag) => SqliteValue::Integer(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                SqliteValue::Integer(int)
            } else {
                SqliteValue::Real(number.as_f64().unwrap_or_default())
            }
        }
        Value::String(text) => SqliteValue::Text(text.clone()),
        other => SqliteValue::Text(other.to_string()),
    }
}

fn document_metadata(payload: &Value) -> Result<Value> {
    let metadata_json = payload
        .get("metadata_json")
        .and_then(Value::as_str)
        .context("synced document metadata must be JSON text")?;
    serde_json::from_str(metadata_json).context("synced document metadata is invalid JSON")
}

/// Settle a dedupe key two devices used for different memories before they
/// synced. A project holds one memory per key, so exactly one keeps it: the
/// active one, then the later `updated_at`, then the larger id. The other is
/// superseded and loses the key, the way a second write on one device would
/// have replaced the first. Both devices reach the same rows from either side.
///
/// Returns the payload to store instead when the incoming memory loses.
fn settle_memory_key(
    transaction: &Transaction<'_>,
    object_id: &str,
    payload: &Value,
) -> Result<Option<Value>> {
    let text = |field: &str| {
        payload
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    if text("dedupe_key").is_empty() {
        return Ok(None);
    }
    let holder: Option<(String, String, String)> = transaction
        .query_row(
            "SELECT id, status, updated_at FROM memories
             WHERE project=?1 AND dedupe_key=?2 AND id<>?3",
            params![text("project"), text("dedupe_key"), object_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((holder_id, holder_status, holder_updated_at)) = holder else {
        return Ok(None);
    };
    let incoming_wins = (text("status") == "active")
        .cmp(&(holder_status == "active"))
        .then_with(|| changed_at_order(text("updated_at"), &holder_updated_at))
        .then_with(|| object_id.cmp(&holder_id))
        .is_gt();
    if incoming_wins {
        transaction.execute(
            "UPDATE memories SET dedupe_key=NULL,
               valid_until=CASE WHEN status='active' THEN ?2 ELSE valid_until END,
               status=CASE WHEN status='active' THEN 'superseded' ELSE status END
             WHERE id=?1",
            params![holder_id, text("updated_at")],
        )?;
        journal_in_transaction(transaction, "memory", &holder_id)?;
        return Ok(None);
    }
    let mut settled = payload.clone();
    settled["dedupe_key"] = Value::Null;
    if text("status") == "active" {
        settled["status"] = json!("superseded");
        settled["valid_until"] = json!(holder_updated_at);
    }
    Ok(Some(settled))
}

/// Upsert one canonical sync object. A document's chunk FTS rows are
/// queued in `fts_deletes`, which the caller flushes before commit.
fn apply_payload(
    transaction: &Transaction<'_>,
    kind: &str,
    payload: &Value,
    fts_deletes: &mut PendingChunkFtsDeletes,
) -> Result<()> {
    let (columns, table) = columns_for_kind(kind)?;
    let object_id = payload
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "document" {
        let incoming_bytes = payload
            .get("content")
            .and_then(Value::as_str)
            .map_or(0, |content| content.len() as u64);
        Store::enforce_tenant_quota(transaction, object_id, incoming_bytes)?;
    }
    let settled = if kind == "memory" {
        settle_memory_key(transaction, object_id, payload)?
    } else {
        None
    };
    let payload = settled.as_ref().unwrap_or(payload);
    // Chunks and code symbols are made from the text and metadata only. When
    // just the file time changed they stay valid, and without them the document
    // could not be found until this device indexes it again.
    let keep_derived = kind == "document"
        && object_payload(transaction, kind, object_id)?
            .is_some_and(|local| same_indexed_text(&local, payload));
    let values: Vec<rusqlite::types::Value> = columns
        .iter()
        .map(|column| column_value(payload.get(*column).unwrap_or(&Value::Null)))
        .collect();
    let placeholders = vec!["?"; columns.len()].join(",");
    let updates = columns
        .iter()
        .map(|column| format!("{column}=excluded.{column}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "INSERT INTO {table}({columns}) VALUES({placeholders})
         ON CONFLICT(id) DO UPDATE SET {updates}",
        columns = columns.join(","),
    );
    transaction
        .prepare_cached(&sql)?
        .execute(rusqlite::params_from_iter(values.iter()))?;
    if kind == "document" {
        // The canonical payload may have changed even though its previously
        // derived symbols and relationship links still exist locally.
        if !keep_derived {
            transaction.execute("DELETE FROM code_indexes WHERE document_id=?1", [object_id])?;
        }
        let metadata = document_metadata(payload)?;
        transaction.execute(
            "DELETE FROM document_links WHERE document_id=?1",
            [object_id],
        )?;
        for target in crate::store::metadata_reference_strings(&metadata) {
            transaction.execute(
                "INSERT OR IGNORE INTO document_links(document_id,target) VALUES(?1,?2)",
                params![object_id, target],
            )?;
        }
        // Derived chunk state is never synchronized; invalidate it so the
        // document re-chunks and re-embeds under local policy on next ingest.
        if !keep_derived {
            fts_deletes.collect(transaction, object_id)?;
            transaction.execute(
                "DELETE FROM chunks WHERE document_id=?1",
                params![object_id],
            )?;
        }
        bump_corpus_revision(transaction)?;
    } else if kind == "memory" {
        let title = payload
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if memory_status(Some(payload)) == Some("retracted") {
            crate::store::delete_memory_fts(transaction, object_id)?;
            crate::store::redact_memory_candidates(transaction, object_id)?;
        } else {
            crate::store::index_memory_fts(transaction, object_id, title, content)?;
        }
        bump_memory_revision(transaction)?;
    }
    Ok(())
}

/// Read a numeric meta value, if present.
fn sync_meta_i64(transaction: &Transaction<'_>, key: &str) -> Result<Option<i64>> {
    let value: Option<String> = transaction
        .query_row("SELECT value FROM meta WHERE key=?1", params![key], |row| {
            row.get(0)
        })
        .optional()?;
    value
        .map(|text| {
            text.parse::<i64>()
                .with_context(|| format!("meta {key} is not a number"))
        })
        .transpose()
}

/// This store's journal incarnation and restore generation, creating the
/// incarnation the first time it is needed. A restore replaces it.
pub(crate) fn ensure_incarnation(transaction: &Transaction<'_>) -> Result<(String, i64)> {
    let incarnation: Option<String> = transaction
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            params![SYNC_INCARNATION_META],
            |row| row.get(0),
        )
        .optional()?;
    let generation = sync_meta_i64(transaction, SYNC_GENERATION_META)?.unwrap_or(0);
    if let Some(incarnation) = incarnation {
        return Ok((incarnation, generation));
    }
    let incarnation = uuid::Uuid::new_v4().simple().to_string();
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![SYNC_INCARNATION_META, incarnation],
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![SYNC_GENERATION_META, generation.to_string()],
    )?;
    Ok((incarnation, generation))
}

/// Parse a journal `changed_at` as an RFC 3339 instant in UTC.
fn parse_changed_at(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|instant| instant.with_timezone(&chrono::Utc))
}

/// Order two journal timestamps by the instant they name, not their text:
/// `2026-01-01T01:00:00+01:00` and `2026-01-01T00:00:00Z` are the same
/// moment, and `Z` vs `+00:00` or differing fractional digits must not
/// decide a conflict. Unparseable local legacy values fall back to text
/// order (incoming values are validated before this is reached).
fn changed_at_order(left: &str, right: &str) -> std::cmp::Ordering {
    match (parse_changed_at(left), parse_changed_at(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        _ => left.cmp(right),
    }
}

fn minimum_peer_ack(transaction: &Transaction<'_>) -> Result<i64> {
    Ok(transaction.query_row(
        "SELECT COALESCE((SELECT MIN(acked_watermark) FROM sync_watermarks), 0)",
        [],
        |row| row.get(0),
    )?)
}

/// Delete superseded journal entries at or below `minimum_ack` and record
/// the point compaction reached. A row is superseded when a later journal
/// entry exists for the same object; the per-object index answers that
/// without grouping the whole journal.
///
/// With `compacted_through` (the ack the previous compaction reached, at or
/// below `minimum_ack`), only entries written since then are scanned, so
/// steady writes cost compaction work in proportion to what changed rather
/// than to the size of the journal. That is complete: the previous pass left
/// no superseded entry at or below its ack, and journal IDs only grow, so
/// every entry that has become removable since is superseded by one with an
/// ID above `compacted_through`.
fn compact_journal(
    transaction: &Transaction<'_>,
    minimum_ack: i64,
    compacted_through: Option<i64>,
) -> Result<usize> {
    let deleted = match compacted_through.filter(|through| *through <= minimum_ack) {
        Some(through) => transaction.execute(
            "DELETE FROM sync_journal WHERE journal_id IN (
               SELECT older.journal_id
               FROM sync_journal AS recent
               JOIN sync_journal AS older
                 ON older.object_kind = recent.object_kind
                AND older.object_id = recent.object_id
                AND older.journal_id < recent.journal_id
               WHERE recent.journal_id > ?2
                 AND older.journal_id <= ?1
             )",
            params![minimum_ack, through],
        )?,
        None => transaction.execute(
            "DELETE FROM sync_journal
             WHERE journal_id <= ?1
               AND EXISTS (
                 SELECT 1 FROM sync_journal AS newer
                 WHERE newer.object_kind = sync_journal.object_kind
                   AND newer.object_id = sync_journal.object_id
                   AND newer.journal_id > sync_journal.journal_id
               )",
            params![minimum_ack],
        )?,
    };
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![SYNC_COMPACTED_THROUGH_META, minimum_ack.to_string()],
    )?;
    Ok(deleted)
}

/// Compact inside the caller's transaction when the minimum peer ack has
/// moved past the last compaction. Every path that can raise an ack calls
/// this, so acknowledged, superseded entries never wait for some later,
/// unrelated import.
fn compact_journal_if_acks_advanced(transaction: &Transaction<'_>) -> Result<usize> {
    let minimum_ack = minimum_peer_ack(transaction)?;
    let compacted_through = sync_meta_i64(transaction, SYNC_COMPACTED_THROUGH_META)?;
    if compacted_through.is_some_and(|through| minimum_ack <= through) {
        return Ok(0);
    }
    compact_journal(transaction, minimum_ack, compacted_through)
}

fn has_sync_peers(transaction: &Transaction<'_>) -> Result<bool> {
    Ok(transaction
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sync_watermarks)")?
        .query_row([], |row| row.get(0))?)
}

/// The highest journal ID at or below which every entry is older than the
/// retention window at `now`, scanning only the entries above `from` (a
/// previous boundary). The scan stops at the first entry inside the window,
/// so a clock that stepped back can only keep entries longer; a timestamp
/// SQLite cannot parse counts as inside the window.
fn retention_boundary(
    transaction: &Transaction<'_>,
    now: chrono::DateTime<chrono::Utc>,
    from: i64,
) -> Result<i64> {
    let cutoff = now - chrono::Duration::days(SYNC_JOURNAL_RETENTION_DAYS);
    let first_retained: Option<i64> = transaction
        .prepare_cached(
            "SELECT journal_id FROM sync_journal
             WHERE journal_id > ?1
               AND COALESCE(julianday(changed_at) >= julianday(?2), 1)
             ORDER BY journal_id LIMIT 1",
        )?
        .query_row(params![from, cutoff.to_rfc3339()], |row| row.get(0))
        .optional()?;
    Ok(match first_retained {
        Some(journal_id) => journal_id - 1,
        None => journal_high_water(transaction)?,
    }
    .max(from))
}

/// With no registered peer there is no ack to compact against, and the
/// journal used to grow without bound. Keep [`SYNC_JOURNAL_RETENTION_DAYS`]
/// of history and compact superseded entries older than that, recording the
/// boundary as the compaction point. Export only ever sends each object's
/// latest entry, and compaction never removes one, so a peer whose cursor is
/// below the compaction point (a new peer has none) still receives every
/// object changed since its cursor in its current state: a snapshot. Once a
/// peer is registered, ack-based compaction takes over from that point.
fn compact_journal_by_retention(
    transaction: &Transaction<'_>,
    now: chrono::DateTime<chrono::Utc>,
    full_scan: bool,
) -> Result<usize> {
    if has_sync_peers(transaction)? {
        return Ok(0);
    }
    let compacted_through = if full_scan {
        None
    } else {
        sync_meta_i64(transaction, SYNC_COMPACTED_THROUGH_META)?
    };
    let from = compacted_through.unwrap_or(0).max(0);
    let boundary = retention_boundary(transaction, now, from)?;
    if boundary <= 0 || (compacted_through.is_some() && boundary <= from) {
        return Ok(0);
    }
    compact_journal(transaction, boundary, compacted_through)
}

/// Run [`compact_journal_by_retention`] from a journaled write, at most once
/// per check interval: one cached meta read per write otherwise.
fn compact_journal_by_retention_if_due(transaction: &Transaction<'_>) -> Result<usize> {
    let now = chrono::Utc::now();
    let checked_at: Option<i64> = transaction
        .prepare_cached("SELECT value FROM meta WHERE key=?1")?
        .query_row(params![SYNC_RETENTION_CHECKED_META], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .and_then(|value| value.parse().ok());
    if checked_at.is_some_and(|checked_at| {
        (now.timestamp() - checked_at).abs() < SYNC_RETENTION_CHECK_INTERVAL_SECONDS
    }) {
        return Ok(0);
    }
    transaction
        .prepare_cached(
            "INSERT INTO meta(key,value) VALUES(?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        )?
        .execute(params![
            SYNC_RETENTION_CHECKED_META,
            now.timestamp().to_string()
        ])?;
    compact_journal_by_retention(transaction, now, false)
}

/// Highest journal ID this store has ever issued; compaction never lowers it.
fn journal_high_water(transaction: &Transaction<'_>) -> Result<i64> {
    Ok(transaction.query_row(
        "SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name='sync_journal'), 0)",
        [],
        |row| row.get(0),
    )?)
}

/// Runs on every journaled write, so the statement stays compiled.
fn self_device_in_transaction(transaction: &Transaction<'_>) -> Result<Option<String>> {
    Ok(transaction
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row(params![SYNC_SELF_DEVICE_META], |row| {
            row.get::<_, String>(0)
        })
        .optional()?)
}

/// Journal a canonical object change inside the caller's transaction.
///
/// No-ops when device identity has not been adopted (local-only stores carry
/// zero sync overhead). Deleted rows journal as tombstones. Returns `true`
/// when a new journal entry was written.
pub(crate) fn journal_in_transaction(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
) -> Result<bool> {
    journal_state_in_transaction(transaction, kind, object_id, false)
}

/// Journal one object the journal does not describe: it is not there at all, or
/// it is a restricted document or superseded memory whose latest entry names
/// an earlier state, because older versions made those changes without an
/// entry. A repaired entry sorts right after the state it was made from, so it
/// reaches peers without beating what they changed since.
fn journal_unlisted_state(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
) -> Result<()> {
    let sql = if kind == "document" {
        "SELECT updated_at, acl_json<>'[]' FROM documents WHERE id=?1"
    } else {
        "SELECT updated_at, status='superseded' FROM memories WHERE id=?1"
    };
    let row: Option<(String, bool)> = transaction
        .prepare_cached(sql)?
        .query_row(params![object_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (Some((updated_at, repairable)), Some(origin_device)) =
        (row, self_device_in_transaction(transaction)?)
    else {
        // Deleted since it was listed, which has its own entry.
        return Ok(());
    };
    let latest: Option<(i64, String, String)> = transaction
        .prepare_cached(
            "SELECT revision, fingerprint, changed_at FROM sync_journal
             WHERE object_kind=?1 AND object_id=?2 ORDER BY revision DESC LIMIT 1",
        )?
        .query_row(params![kind, object_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    if latest.is_some() && !repairable {
        return Ok(());
    }
    let fingerprint = row_fingerprint_in_transaction(transaction, kind, object_id)?
        .context("content disappeared while it was being journaled")?;
    let now = chrono::Utc::now();
    let (revision, changed_at) = match latest {
        Some((_, latest_fingerprint, _)) if latest_fingerprint == fingerprint => return Ok(()),
        Some((revision, _, latest_changed_at)) => (
            revision + 1,
            parse_changed_at(&latest_changed_at)
                .and_then(|latest| latest.checked_add_signed(chrono::Duration::milliseconds(1)))
                .unwrap_or(now),
        ),
        None => (
            1,
            parse_changed_at(&updated_at).map_or(now, |updated| updated.min(now)),
        ),
    };
    transaction
        .prepare_cached(
            "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
             VALUES(?1,?2,?3,?4,?5,0,?6)",
        )?
        .execute(params![
            kind,
            object_id,
            revision,
            origin_device,
            fingerprint,
            changed_at.to_rfc3339()
        ])?;
    Ok(())
}

/// Re-publish the current local state after the owner keeps it over a remote
/// tombstone. The prior local revision may already be acknowledged by that
/// peer, so this deliberate resolution needs a new journal sequence even when
/// the canonical row's fingerprint has not changed.
fn journal_kept_local_in_transaction(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
) -> Result<bool> {
    journal_state_in_transaction(transaction, kind, object_id, true)
}

fn journal_state_in_transaction(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
    force: bool,
) -> Result<bool> {
    let Some(origin_device) = self_device_in_transaction(transaction)? else {
        return Ok(false);
    };
    let fingerprint = row_fingerprint_in_transaction(transaction, kind, object_id)?;
    let tombstone = i64::from(fingerprint.is_none());
    let fingerprint = fingerprint.unwrap_or_else(|| "deleted".to_string());
    let latest: Option<(i64, String, i64, String)> = transaction
        .prepare_cached(
            "SELECT revision, fingerprint, tombstone, changed_at FROM sync_journal
             WHERE object_kind=?1 AND object_id=?2 ORDER BY revision DESC LIMIT 1",
        )?
        .query_row(params![kind, object_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()?;
    let now = chrono::Utc::now();
    let (revision, changed_at) = match latest {
        Some((_revision, latest_fingerprint, latest_tombstone, _))
            if !force && latest_fingerprint == fingerprint && latest_tombstone == tombstone =>
        {
            return Ok(false);
        }
        // This change was made on top of the latest version, so it must sort
        // after it even when that version came from a device whose clock is
        // ahead of ours; peers settle conflicts by changed_at.
        Some((revision, _, _, latest_changed_at)) => {
            let changed_at = parse_changed_at(&latest_changed_at)
                .and_then(|latest| latest.checked_add_signed(chrono::Duration::milliseconds(1)))
                .map_or(now, |after_latest| after_latest.max(now));
            (revision + 1, changed_at.to_rfc3339())
        }
        None => (1, now.to_rfc3339()),
    };
    transaction.prepare_cached(
        "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
    )?
    .execute(
        params![
            kind,
            object_id,
            revision,
            origin_device,
            fingerprint,
            tombstone,
            changed_at
        ],
    )?;
    compact_journal_by_retention_if_due(transaction)?;
    Ok(true)
}

impl Store {
    /// The device identity this store operates as, when adopted.
    pub fn sync_self_device(&self) -> Result<Option<String>> {
        self.meta_get(SYNC_SELF_DEVICE_META)
    }

    /// Journal the documents and memories this store already held when it
    /// adopted a device identity, since writes before that journal nothing,
    /// and changes older versions did not journal. Without this a newly
    /// paired device never receives them, and an import takes them for
    /// objects this store does not hold. Runs once per store, before its
    /// first exchange. Entries carry the content's own `updated_at`, so
    /// older content does not beat a peer's newer copy because it was
    /// journaled later.
    ///
    /// A store can hold many thousands of documents, so this works in short
    /// transactions and lets other writers in between them. If it is
    /// interrupted, the next exchange continues where it stopped.
    fn journal_existing_content_once(&self) -> Result<()> {
        let objects = {
            let mut connection = self.writer();
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
            if self_device_in_transaction(&transaction)?.is_none()
                || sync_meta_i64(&transaction, SYNC_EXISTING_JOURNALED_META)?.is_some()
            {
                return Ok(());
            }
            let mut objects = Vec::new();
            for kind in ["document", "memory"] {
                let (_, table) = columns_for_kind(kind)?;
                let ids = transaction
                    .prepare(&format!("SELECT id FROM {table} ORDER BY updated_at, id"))?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                objects.extend(ids.into_iter().map(|id| (kind, id)));
            }
            objects
        };
        let mut objects = objects.iter().peekable();
        loop {
            let started = std::time::Instant::now();
            let mut connection = self.writer();
            let transaction = connection.transaction()?;
            while started.elapsed() < EXISTING_CONTENT_BATCH_TIME
                && let Some((kind, object_id)) = objects.next()
            {
                journal_unlisted_state(&transaction, kind, object_id)?;
            }
            let finished = objects.peek().is_none();
            if finished {
                transaction.execute(
                    "INSERT INTO meta(key,value) VALUES(?1,'1')
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    params![SYNC_EXISTING_JOURNALED_META],
                )?;
            }
            transaction.commit()?;
            drop(connection);
            if finished {
                return Ok(());
            }
            // SQLite has no queue for its write lock: a waiting process only
            // gets it if it is free at the moment that process looks again.
            std::thread::sleep(EXISTING_CONTENT_BATCH_PAUSE);
        }
    }

    /// Export the latest pending journal entry for each object with its full
    /// current payload. Superseded revisions need not travel separately; in
    /// particular, an old create must not be sent without a payload after a
    /// later tombstone removed its canonical row.
    ///
    /// Returns entries after the peer's acknowledged watermark plus the
    /// inclusive journal id the peer should acknowledge on full apply.
    ///
    /// This legacy form carries no restore fence, so it refuses to run on a
    /// restored store; use [`Store::sync_export_bundle`].
    pub fn sync_export_entries(
        &self,
        peer_device: &str,
        limit: usize,
    ) -> Result<(Vec<SyncEntry>, i64)> {
        let mut connection = self.writer();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let generation: i64 = sync_meta_i64(&transaction, SYNC_GENERATION_META)?.unwrap_or(0);
        ensure!(
            generation == 0,
            "this store was restored from a backup: export with sync_export_bundle so peers \
             can fence the new journal incarnation"
        );
        let (mut entries, up_to) = export_pending_entries(&transaction, peer_device, limit)?;
        hydrate_exported_payloads(&transaction, &mut entries)?;
        transaction.commit()?;
        Ok((entries, up_to))
    }

    /// Export one page for a peer together with the restore fence: this
    /// store's journal incarnation, the watermark it claims the peer holds,
    /// and what it has imported from the peer. Everything is read in one
    /// transaction so the ack and the entries describe the same moment.
    pub fn sync_export_bundle(&self, peer_device: &str, limit: usize) -> Result<SyncExport> {
        self.journal_existing_content_once()?;
        let mut connection = self.writer();
        // Creating the incarnation on first use writes, so this is a write
        // transaction even though most calls only read.
        let transaction = connection.transaction()?;
        let (incarnation, generation) = ensure_incarnation(&transaction)?;
        let (mut entries, up_to) = export_pending_entries(&transaction, peer_device, limit)?;
        hydrate_exported_payloads(&transaction, &mut entries)?;
        let (base_watermark, ack_for_peer, ack_peer_incarnation): (i64, i64, Option<String>) =
            transaction
                .query_row(
                    "SELECT acked_watermark, imported_watermark, peer_incarnation
                     FROM sync_watermarks WHERE peer_device=?1",
                    params![peer_device],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?
                .unwrap_or((0, 0, None));
        let journal_high_water = journal_high_water(&transaction)?;
        transaction.commit()?;
        Ok(SyncExport {
            entries,
            up_to,
            fence: SyncFence {
                incarnation,
                generation,
                journal_high_water,
                base_watermark,
                ack_for_peer,
                ack_peer_incarnation,
            },
        })
    }

    /// Apply a peer's entries atomically and acknowledge their watermark.
    ///
    /// The whole bundle applies in one transaction: a partial transfer never
    /// advances revision state or the peer watermark. Concurrent edits made
    /// locally resolve deterministically by (changed_at, origin_device); the
    /// losing side is always preserved for owner review.
    ///
    /// This legacy form has no fence. It is refused for a peer that has ever
    /// identified its journal incarnation, since an unfenced bundle from such a
    /// peer cannot be told apart from a replay across a restore. Prefer
    /// [`Store::sync_import_bundle`].
    pub fn sync_import_entries(
        &self,
        peer_device: &str,
        entries: Vec<SyncEntry>,
        up_to: i64,
    ) -> Result<ApplyReport> {
        self.sync_import_bundle(peer_device, None, entries, up_to)
    }

    /// Apply a peer's page under restore fencing, in one transaction.
    ///
    /// The fence (see [`SyncFence`]) decides, before any entry applies:
    ///
    /// * same incarnation as before: normal incremental import. A claimed
    ///   base watermark above what we hold means we lost state (restore or a
    ///   dropped bundle): nothing is applied and `needs_resync` is set.
    /// * a first, never-restored incarnation (generation 0) for a peer we have
    ///   no incarnation for: adopted, keeping any pre-fencing cursors.
    /// * any other new incarnation: the peer was restored. Its journal IDs no
    ///   longer mean what our cursors recorded, so the cursors reset and its
    ///   state reconciles as a recovery (see `recovering` below).
    ///
    /// The peer's acknowledgement of our journal rides the same transaction
    /// and only counts when it names our current incarnation.
    pub fn sync_import_bundle(
        &self,
        peer_device: &str,
        fence: Option<&SyncFence>,
        mut entries: Vec<SyncEntry>,
        up_to: i64,
    ) -> Result<ApplyReport> {
        ensure!(up_to >= 0, "bundle watermark cannot be negative");
        entries.sort_by_key(|entry| entry.journal_id);
        if let Some(last_entry) = entries.last() {
            ensure!(
                last_entry.journal_id == up_to,
                "bundle watermark must match its last journal entry"
            );
        }
        let mut journal_ids = HashSet::with_capacity(entries.len());
        for entry in &entries {
            ensure!(entry.journal_id > 0, "bundle journal IDs must be positive");
            ensure!(
                journal_ids.insert(entry.journal_id),
                "bundle contains duplicate journal ID {}",
                entry.journal_id
            );
        }
        // Invalid metadata in a present payload cannot be acknowledged or
        // saved as a conflict, even if the payload would not be applied.
        // Missing payloads retain the legacy superseded-entry behavior.
        for entry in &entries {
            columns_for_kind(&entry.object_kind)?;
            ensure!(
                parse_changed_at(&entry.changed_at).is_some(),
                "bundle entry {} has an invalid changed_at timestamp",
                entry.journal_id
            );
            if entry.tombstone {
                ensure!(
                    entry.fingerprint == "deleted",
                    "tombstone entries must use the deleted fingerprint"
                );
            }
            if !entry.tombstone
                && let Some(payload) = entry.payload.as_ref()
            {
                validate_payload_identity(&entry.object_kind, &entry.object_id, payload)?;
                if entry.object_kind == "document" {
                    document_metadata(payload)?;
                }
            }
        }
        let mut report = ApplyReport {
            peer_restored: false,
            needs_resync: false,
            stale_replay: false,
            stale_incarnation: false,
            quarantined: false,
            quarantined_entries: 0,
            applied: 0,
            acknowledged: 0,
            tombstones_applied: 0,
            conflicts_resolved_remote: 0,
            conflicts_recorded_local: 0,
            entries: entries.len(),
            up_to_journal_id: up_to,
        };
        self.journal_existing_content_once()?;
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let self_device = self_device_in_transaction(&transaction)?;
        let (own_incarnation, own_generation) = ensure_incarnation(&transaction)?;
        let (
            mut imported_watermark,
            mut legacy_imported_watermark,
            known_incarnation,
            known_generation,
            recovery_high,
        ): (i64, i64, Option<String>, Option<i64>, i64) = transaction
            .query_row(
                "SELECT imported_watermark, legacy_imported_watermark, peer_incarnation,
                        peer_generation, recovery_high_water
                 FROM sync_watermarks WHERE peer_device=?1",
                params![peer_device],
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
            .optional()?
            .unwrap_or((0, 0, None, None, 0));
        let mut recovery_high_water = recovery_high;
        // Set when the bundle comes from an incarnation the peer already
        // replaced by a restore: reconcile it, but never reopen its cursors.
        let mut retired = false;
        match fence {
            None => ensure!(
                known_incarnation.is_none(),
                "peer {peer_device} identified its journal incarnation earlier; an unfenced \
                 bundle from it cannot be told apart from a replay across a restore"
            ),
            Some(fence) => {
                ensure!(
                    !fence.incarnation.is_empty() && fence.generation >= 0,
                    "bundle fence is malformed"
                );
                ensure!(
                    fence.base_watermark >= 0
                        && fence.ack_for_peer >= 0
                        && fence.journal_high_water >= up_to,
                    "bundle fence is inconsistent with its watermark"
                );
                match known_incarnation.as_deref() {
                    Some(known) if known == fence.incarnation => {
                        let coverage = receipt_coverage(
                            &transaction,
                            peer_device,
                            &entries,
                            legacy_imported_watermark,
                        )?;
                        let contradiction = if let Some(journal_id) = coverage.reused_journal_id {
                            Some(format!(
                                "peer reused journal ID {journal_id} with different content \
                                 without a new incarnation"
                            ))
                        } else if fence.journal_high_water < imported_watermark
                            && !coverage.all_verified
                        {
                            Some(
                                "peer journal regressed below an imported watermark without a \
                                 new incarnation and carries entries this device cannot prove \
                                 it received"
                                    .to_string(),
                            )
                        } else {
                            None
                        };
                        if let Some(reason) = contradiction {
                            // Either the sender was rolled back by something other
                            // than a fenced restore (a copied database file, say) or
                            // the bundle is not what it claims. Applying it could
                            // skip or overwrite data, and dropping it could lose
                            // data: keep it, change nothing, and let the owner decide.
                            quarantine_bundle(
                                &transaction,
                                peer_device,
                                &reason,
                                Some(fence),
                                &entries,
                                up_to,
                            )?;
                            transaction.commit()?;
                            report.quarantined = true;
                            return Ok(report);
                        }
                        if fence.journal_high_water < imported_watermark {
                            // A replayed older bundle: a newer one from the same
                            // incarnation already arrived and every entry here is
                            // one this device provably received (same journal ID
                            // and digest) or already holds. Its watermark, base and ack are
                            // stale, so none of them may move anything.
                            transaction.commit()?;
                            report.stale_replay = true;
                            report.acknowledged = report.entries;
                            return Ok(report);
                        }
                    }
                    Some(_) if known_generation.is_some_and(|known| fence.generation < known) => {
                        // Queued before the peer's restore and delivered after we
                        // adopted its new incarnation. Those journal IDs belong to
                        // a retired ID space; reconcile the entries as recovery
                        // candidates without touching the current cursors.
                        retired = true;
                        report.stale_incarnation = true;
                    }
                    None if fence.generation == 0 => {
                        // Never restored, and we only knew it from before fencing:
                        // its journal IDs continue, so pre-fencing cursors stay valid.
                    }
                    _ => {
                        // A new incarnation: the peer was restored. Its old journal
                        // IDs may now name different changes, so forget every cursor
                        // for it and reconcile its snapshot as a recovery.
                        transaction.execute(
                            "DELETE FROM sync_peer_objects WHERE peer_device=?1",
                            params![peer_device],
                        )?;
                        transaction.execute(
                            "DELETE FROM sync_peer_receipts WHERE peer_device=?1",
                            params![peer_device],
                        )?;
                        imported_watermark = 0;
                        legacy_imported_watermark = 0;
                        recovery_high_water = fence.journal_high_water;
                        report.peer_restored = true;
                    }
                }
                if !retired {
                    transaction.execute(
                        "INSERT INTO sync_watermarks(peer_device,imported_watermark,
                           legacy_imported_watermark,peer_incarnation,peer_generation,recovery_high_water,
                           updated_at)
                         VALUES(?1,?2,?3,?4,?5,?6,?7)
                         ON CONFLICT(peer_device) DO UPDATE SET
                           imported_watermark=excluded.imported_watermark,
                           legacy_imported_watermark=excluded.legacy_imported_watermark,
                           peer_incarnation=excluded.peer_incarnation,
                           peer_generation=excluded.peer_generation,
                           recovery_high_water=excluded.recovery_high_water,
                           updated_at=excluded.updated_at",
                        params![
                            peer_device,
                            imported_watermark,
                            legacy_imported_watermark,
                            fence.incarnation,
                            fence.generation,
                            recovery_high_water,
                            chrono::Utc::now().to_rfc3339()
                        ],
                    )?;
                    // The peer's acknowledgement counts only for our current
                    // incarnation. When the peer was restored it is the authority on
                    // what it still holds, so it may lower our record; otherwise it
                    // only ever advances.
                    let ack_applies =
                        fence.ack_peer_incarnation.as_deref() == Some(&*own_incarnation);
                    // A peer cannot have received journal IDs this store never
                    // issued; an ack above our high water would let compaction
                    // and export skip entries the peer has not seen.
                    let ack_for_peer = fence.ack_for_peer.min(journal_high_water(&transaction)?);
                    if report.peer_restored {
                        let ack = if ack_applies { ack_for_peer } else { 0 };
                        transaction.execute(
                            "UPDATE sync_watermarks SET acked_watermark=?2 WHERE peer_device=?1",
                            params![peer_device, ack],
                        )?;
                    } else if ack_applies {
                        transaction.execute(
                            "UPDATE sync_watermarks SET acked_watermark=MAX(acked_watermark,?2)
                             WHERE peer_device=?1",
                            params![peer_device, ack_for_peer],
                        )?;
                    }
                    if fence.base_watermark > imported_watermark {
                        // The sender believes we hold journal IDs we do not. Applying
                        // this page would move our watermark over the gap and the
                        // sender would never resend it; apply nothing and let our next
                        // bundle (which carries our new incarnation and real watermark)
                        // make it resend from what we actually have.
                        report.needs_resync = true;
                        // The fence may still have advanced (or a restored
                        // peer lowered) this peer's ack.
                        compact_journal_if_acks_advanced(&transaction)?;
                        transaction.commit()?;
                        return Ok(report);
                    }
                }
            }
        }
        ensure!(
            !entries.is_empty() || up_to <= imported_watermark,
            "an empty bundle cannot advance the imported watermark"
        );
        let mut unverified = Vec::new();
        // The bundle's chunk FTS deletions, in one ascending pass before
        // commit (see `PendingChunkFtsDeletes`).
        let mut fts_deletes = PendingChunkFtsDeletes::default();
        let forgot_memory = entries
            .iter()
            .any(|entry| memory_status(entry.payload.as_ref()) == Some("retracted"));
        for entry in entries {
            if !retired && entry.journal_id <= legacy_imported_watermark {
                // Before per-object receipts existed, this peer's imported
                // watermark is the only durable record of prior entries.
                report.acknowledged += 1;
                continue;
            }
            let entry_digest = sync_entry_digest(&entry)?;
            let prior_peer_object: Option<(i64, String)> = if retired {
                // Cursors describe the current incarnation's journal IDs only.
                None
            } else {
                transaction
                    .query_row(
                        "SELECT remote_journal_id, entry_digest FROM sync_peer_objects
                     WHERE peer_device=?1 AND object_kind=?2 AND object_id=?3",
                        params![peer_device, entry.object_kind, entry.object_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?
            };
            if let Some((remote_journal_id, prior_digest)) = prior_peer_object {
                if remote_journal_id > entry.journal_id {
                    // A later change for this object already arrived from this
                    // peer, so this entry must not overwrite it. A later receipt
                    // does not prove this content was ever received, though: a
                    // sender rolled back outside the fence can write different
                    // content at an earlier ID. Acknowledge it only when it is
                    // provably old; otherwise keep it rather than drop it.
                    // Unseen entries for other objects still apply even when
                    // their IDs are below the peer-wide watermark.
                    if entry_verified(&transaction, peer_device, &entry, &entry_digest)? {
                        report.acknowledged += 1;
                    } else {
                        unverified.push(entry);
                    }
                    continue;
                }
                if remote_journal_id == entry.journal_id {
                    ensure!(
                        prior_digest == entry_digest,
                        "peer reused journal ID {} with different content",
                        entry.journal_id
                    );
                    // Exact retries are idempotent, including conflicts that
                    // were preserved rather than applied on first receipt.
                    report.acknowledged += 1;
                    continue;
                }
            }
            if !retired {
                record_receipt(&transaction, peer_device, entry.journal_id, &entry_digest)?;
                transaction.execute(
                    "INSERT INTO sync_peer_objects(peer_device,object_kind,object_id,
                       remote_journal_id,entry_digest)
                     VALUES(?1,?2,?3,?4,?5)
                     ON CONFLICT(peer_device,object_kind,object_id) DO UPDATE SET
                       remote_journal_id=excluded.remote_journal_id,
                       entry_digest=excluded.entry_digest",
                    params![
                        peer_device,
                        entry.object_kind,
                        entry.object_id,
                        entry.journal_id,
                        entry_digest
                    ],
                )?;
            }
            if !entry.tombstone && entry.payload.is_none() {
                // Older v1 exporters hydrated historical rows from the
                // current canonical table. If that object has since been
                // deleted, those superseded create/update entries arrive
                // without payload; acknowledge them and let the later
                // tombstone (or latest-state snapshot) carry the current state.
                report.acknowledged += 1;
                continue;
            }
            let local_latest: Option<(i64, String, String, i64, String)> = transaction
                .query_row(
                    "SELECT revision, fingerprint, origin_device, tombstone, changed_at
                     FROM sync_journal WHERE object_kind=?1 AND object_id=?2
                     ORDER BY revision DESC LIMIT 1",
                    params![entry.object_kind, entry.object_id],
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
                .optional()?;
            let Some((
                local_revision,
                local_fingerprint,
                local_origin,
                local_tombstone,
                local_changed_at,
            )) = local_latest
            else {
                // Unknown object here: apply it. A tombstone for something this
                // store never held changes no content but is still remembered,
                // so a peer that has not seen the deletion cannot hand the
                // object to this device afterwards.
                if entry.tombstone {
                    transaction.execute(
                        "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
                         VALUES(?1,?2,1,?3,'deleted',1,?4)",
                        params![
                            entry.object_kind,
                            entry.object_id,
                            entry.origin_device,
                            entry.changed_at
                        ],
                    )?;
                    report.acknowledged += 1;
                    continue;
                }
                let payload = require_payload(&entry)?;
                apply_payload(&transaction, &entry.object_kind, payload, &mut fts_deletes)?;
                transaction.execute(
                    "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
                     VALUES(?1,?2,1,?3,?4,0,?5)",
                    params![
                        entry.object_kind,
                        entry.object_id,
                        entry.origin_device,
                        entry.fingerprint,
                        entry.changed_at
                    ],
                )?;
                journal_if_settled(&transaction, &entry)?;
                report.applied += 1;
                continue;
            };
            if local_fingerprint == entry.fingerprint {
                // Both devices came to the same state on their own, such as by
                // deleting the same document. Take over the later date: a
                // change made here from now on has to sort after both, or the
                // peer refuses it for good.
                if changed_at_order(&entry.changed_at, &local_changed_at).is_gt() {
                    transaction.execute(
                        "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
                         VALUES(?1,?2,?3,?4,?5,?6,?7)",
                        params![
                            entry.object_kind,
                            entry.object_id,
                            local_revision + 1,
                            entry.origin_device,
                            entry.fingerprint,
                            i64::from(entry.tombstone),
                            entry.changed_at
                        ],
                    )?;
                }
                report.acknowledged += 1;
                continue;
            }
            if journal_moved_past(&transaction, &entry)? {
                // An echo of a version this store has already replaced or
                // deleted, whatever the clocks said at the time.
                report.acknowledged += 1;
                continue;
            }
            // The deterministic order every device agrees on: the later
            // changed_at, with ties broken to the larger origin device id. One
            // device can date two versions alike: a change made on top of a
            // version from a fast clock is dated just after it, and is made
            // twice when a restore undoes the first. The content decides then.
            let incoming_order = changed_at_order(&entry.changed_at, &local_changed_at)
                .then_with(|| entry.origin_device.cmp(&local_origin))
                .then_with(|| entry.fingerprint.cmp(&local_fingerprint));
            // Entries from a restored peer's snapshot (journal IDs up to the high
            // water it had when we noticed the new incarnation) are state it
            // rebuilt from a backup, not a continuation of what we already hold.
            let recovering =
                retired || (recovery_high_water > 0 && entry.journal_id <= recovery_high_water);
            if retired && journal_held_fingerprint(&transaction, &entry)? {
                // We already held exactly this version earlier: it is old
                // history, not something the restore lost.
                report.acknowledged += 1;
                continue;
            }
            if recovering
                && !retired
                && local_origin == entry.origin_device
                && incoming_order.is_lt()
            {
                // The same device authored both and our copy is newer: the
                // restored peer is replaying a version it later lost. Keep ours;
                // it flows back to the peer as ordinary newer state.
                report.acknowledged += 1;
                continue;
            }
            let local_edited_here = Some(&local_origin) == self_device.as_ref();
            // A peer can hand back changes this device authored: every peer
            // echoes the version it received until it sees the next one, and
            // after our own restore it may hold changes we lost. They are the
            // same author's history, not a concurrent edit: an older one is
            // stale, a newer one after a restore catches us up.
            let own_history =
                local_edited_here && Some(&entry.origin_device) == self_device.as_ref();
            if own_history && incoming_order.is_lt() {
                report.acknowledged += 1;
                continue;
            }
            let own_lost_history = own_history && own_generation > 0;
            if ((local_edited_here && local_tombstone == 0) || recovering) && !own_lost_history {
                // Genuine concurrent edit.
                let incoming_wins = incoming_order.is_gt();
                let local_payload =
                    object_payload(&transaction, &entry.object_kind, &entry.object_id)?;
                let local_labels = access_labels(local_payload.as_ref());
                // A memory forgotten by a peer that had received the version
                // held here, or forgotten here and only replaced over there,
                // leaves no version to review: keeping one would keep the text
                // the person asked to have forgotten.
                let forgotten = incoming_wins
                    && (replaces_forgotten(&entry, local_payload.as_ref())
                        || (memory_status(entry.payload.as_ref()) == Some("retracted")
                            && peer_received_latest(
                                &transaction,
                                &entry,
                                fence.filter(|fence| {
                                    fence.ack_peer_incarnation.as_deref() == Some(&*own_incarnation)
                                }),
                            )?));
                let same_document = same_document(&entry, local_payload.as_ref());
                if same_document {
                    // Both devices indexed the same file: nothing to review.
                } else if !forgotten {
                    record_conflict(
                        &transaction,
                        peer_device,
                        &entry,
                        local_revision,
                        &local_origin,
                        if incoming_wins {
                            "remote-wins-by-recency"
                        } else {
                            "local-wins-by-recency-remote-preserved"
                        },
                    )?;
                } else {
                    crate::store::redact_memory_conflicts(&transaction, &entry.object_id)?;
                }
                if incoming_wins {
                    apply_incoming(&transaction, &entry, local_revision, &mut fts_deletes)?;
                    if !same_document {
                        report.conflicts_resolved_remote += 1;
                    }
                    if entry.tombstone {
                        report.tombstones_applied += 1;
                    } else {
                        report.applied += 1;
                    }
                } else if same_document {
                    report.acknowledged += 1;
                } else {
                    report.conflicts_recorded_local += 1;
                }
                if !recovering {
                    let labels = local_labels.or_else(|| access_labels(entry.payload.as_ref()));
                    keep_restricted(&transaction, &entry, labels)?;
                }
                continue;
            }
            // The incoming version loses to a deletion made here, or to a newer
            // version another device already delivered. Applying it would undo
            // that, and the peers that hold the newer state would never resend
            // it. Changes that arrive from the device that made both versions
            // are ordered by its journal, whatever its clock said.
            let next_from_author =
                entry.origin_device == peer_device && local_origin == entry.origin_device;
            if incoming_order.is_lt() && !own_lost_history && !next_from_author {
                let unseen_edit = !entry.tombstone
                    && (local_edited_here || entry.origin_device == peer_device)
                    && !journal_held_fingerprint(&transaction, &entry)?
                    && !same_document(
                        &entry,
                        object_payload(&transaction, &entry.object_kind, &entry.object_id)?
                            .as_ref(),
                    );
                if unseen_edit {
                    record_conflict(
                        &transaction,
                        peer_device,
                        &entry,
                        local_revision,
                        &local_origin,
                        "local-wins-by-recency-remote-preserved",
                    )?;
                    report.conflicts_recorded_local += 1;
                } else {
                    report.acknowledged += 1;
                }
                continue;
            }
            // Plain catch-up: the local copy has not diverged.
            if memory_status(entry.payload.as_ref()) == Some("retracted") {
                crate::store::redact_memory_conflicts(&transaction, &entry.object_id)?;
            }
            if entry.tombstone {
                report.tombstones_applied += 1;
            } else {
                report.applied += 1;
            }
            apply_incoming(&transaction, &entry, local_revision, &mut fts_deletes)?;
        }
        fts_deletes.flush(&transaction)?;
        if forgot_memory {
            crate::store::purge_memory_fts_words(&transaction)?;
        }
        if !unverified.is_empty() {
            quarantine_bundle(
                &transaction,
                peer_device,
                "older than a received entry for the same object, with content this device \
                 cannot prove it received",
                fence,
                &unverified,
                up_to,
            )?;
            report.quarantined_entries = unverified.len();
        }
        if !retired {
            transaction.execute(
            "INSERT INTO sync_watermarks(peer_device,imported_watermark,updated_at) VALUES(?1,?2,?3)
             ON CONFLICT(peer_device) DO UPDATE SET
               imported_watermark=MAX(sync_watermarks.imported_watermark, excluded.imported_watermark),
               recovery_high_water=CASE
                 WHEN MAX(sync_watermarks.imported_watermark, excluded.imported_watermark)
                      >= sync_watermarks.recovery_high_water THEN 0
                 ELSE sync_watermarks.recovery_high_water END,
               updated_at=excluded.updated_at",
            params![peer_device, up_to, chrono::Utc::now().to_rfc3339()],
        )?;
        }
        transaction.commit()?;
        // Release the connection mutex before compacting; sync_compact takes
        // the same lock and std Mutexes are not reentrant.
        drop(connection);
        // Acks may have advanced; drop superseded entries every peer holds,
        // but only scan the journal when the minimum ack actually moved.
        self.sync_compact_if_acks_advanced()?;
        Ok(report)
    }

    /// Compact the journal, dropping superseded entries that every peer has
    /// acknowledged, or, with no peer registered, those older than the
    /// retention window. The latest entry per object always stays: conflict
    /// detection and catch-up decisions read it.
    pub fn sync_compact(&self) -> Result<usize> {
        self.sync_compact_at(chrono::Utc::now())
    }

    fn sync_compact_at(&self, now: chrono::DateTime<chrono::Utc>) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        // The explicit command rescans the whole journal.
        let deleted = if has_sync_peers(&transaction)? {
            let minimum_ack = minimum_peer_ack(&transaction)?;
            compact_journal(&transaction, minimum_ack, None)?
        } else {
            compact_journal_by_retention(&transaction, now, true)?
        };
        transaction.commit()?;
        Ok(deleted)
    }

    /// Compaction after an import: a no-op unless the minimum peer
    /// acknowledgement advanced since the last compaction, and then scans
    /// only the entries written since it.
    fn sync_compact_if_acks_advanced(&self) -> Result<usize> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let deleted = compact_journal_if_acks_advanced(&transaction)?;
        transaction.commit()?;
        Ok(deleted)
    }

    /// What this store has imported from the peer so far, used as the ack a
    /// bundle back to that peer should carry.
    pub fn sync_imported_watermark(&self, peer_device: &str) -> Result<i64> {
        let connection = self.writer();
        Ok(connection
            .query_row(
                "SELECT imported_watermark FROM sync_watermarks WHERE peer_device=?1",
                params![peer_device],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Record a peer's acknowledgement of this store's journal up to a point.
    ///
    /// Only advances: an out-of-order or replayed ack cannot shrink exports.
    /// Clamped to `[0, journal high water]`: a peer cannot acknowledge
    /// journal IDs this store never issued.
    pub fn sync_acknowledge_peer(&self, peer_device: &str, ack: i64) -> Result<()> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let ack = ack.clamp(0, journal_high_water(&transaction)?);
        transaction.execute(
            "INSERT INTO sync_watermarks(peer_device,acked_watermark,updated_at) VALUES(?1,?2,?3)
             ON CONFLICT(peer_device) DO UPDATE SET
               acked_watermark=MAX(acked_watermark, excluded.acked_watermark),
               updated_at=excluded.updated_at",
            params![peer_device, ack, chrono::Utc::now().to_rfc3339()],
        )?;
        // A header-only ack (bundles from binaries without restore fencing)
        // arrives here rather than through the import transaction.
        compact_journal_if_acks_advanced(&transaction)?;
        transaction.commit()?;
        Ok(())
    }

    /// Drop every cursor kept for a peer that can never sync again (revoked
    /// or wiped). It will not acknowledge anything more, so its watermark
    /// would otherwise hold superseded journal history forever.
    pub(crate) fn sync_forget_peer(&self, peer_device: &str) -> Result<()> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        for table in ["sync_watermarks", "sync_peer_objects", "sync_peer_receipts"] {
            transaction.execute(
                &format!("DELETE FROM {table} WHERE peer_device=?1"),
                params![peer_device],
            )?;
        }
        compact_journal_if_acks_advanced(&transaction)?;
        transaction.commit()?;
        Ok(())
    }

    /// Snapshot of journal size, peers, freshness, and open conflicts.
    pub fn sync_status(&self) -> Result<Value> {
        // A read-only snapshot from the pool: status polls must not queue
        // behind an import or journal write holding the writer, and every
        // count below comes from the same committed state.
        let reader = self.reader();
        let connection = reader.unchecked_transaction()?;
        let meta = |key: &str| -> Result<Option<String>> {
            Ok(connection
                .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
                    row.get(0)
                })
                .optional()?)
        };
        let self_device = meta(SYNC_SELF_DEVICE_META)?;
        let incarnation = meta(SYNC_INCARNATION_META)?;
        let generation = meta(SYNC_GENERATION_META)?;
        let journal_entries: i64 =
            connection.query_row("SELECT COUNT(*) FROM sync_journal", [], |row| row.get(0))?;
        let open_conflicts: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sync_conflicts WHERE resolved_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        let quarantined_bundles: i64 = connection.query_row(
            "SELECT COUNT(*) FROM sync_quarantine WHERE released_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        let mut peers_statement = connection.prepare(
            "SELECT peer_device, imported_watermark, acked_watermark, updated_at,
                    peer_incarnation, recovery_high_water
             FROM sync_watermarks",
        )?;
        let peers: Vec<Value> = peers_statement
            .query_map([], |row| {
                Ok(json!({
                    "peer_device": row.get::<_, String>(0)?,
                    "imported_watermark": row.get::<_, i64>(1)?,
                    "acked_watermark": row.get::<_, i64>(2)?,
                    "updated_at": row.get::<_, String>(3)?,
                    "peer_incarnation": row.get::<_, Option<String>>(4)?,
                    "recovering": row.get::<_, i64>(5)? > 0,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(json!({
            "self_device": self_device,
            "incarnation": incarnation,
            "restore_generation": generation.and_then(|text| text.parse::<i64>().ok()).unwrap_or(0),
            "journal_entries": journal_entries,
            "open_conflicts": open_conflicts,
            "quarantined_bundles": quarantined_bundles,
            "peers": peers,
        }))
    }

    /// List quarantined bundles newest-first, with their decoded fence and
    /// entries, so the owner can inspect or salvage what they carry.
    pub fn sync_list_quarantine(&self, limit: usize) -> Result<Vec<Value>> {
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT quarantine_id, peer_device, reason, fence_json, entries_json,
                    up_to_journal_id, created_at
             FROM sync_quarantine WHERE released_at IS NULL
             ORDER BY quarantine_id DESC LIMIT ?1",
        )?;
        let rows = statement
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, peer, reason, fence, entries, up_to, created_at)| {
                Ok(json!({
                    "quarantine_id": id,
                    "peer_device": peer,
                    "reason": reason,
                    "fence": fence.map(|text| serde_json::from_str::<Value>(&text)).transpose()?,
                    "entries": serde_json::from_str::<Value>(&entries)?,
                    "up_to_journal_id": up_to,
                    "created_at": created_at,
                }))
            })
            .collect()
    }

    /// List conflicts newest-first, including unresolved ones.
    pub fn sync_list_conflicts(&self, limit: usize) -> Result<Vec<SyncConflictRecord>> {
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT conflict_id, object_kind, object_id, local_revision, remote_revision,
                    local_origin, remote_origin, resolution, remote_tombstone, created_at, resolved_at
             FROM sync_conflicts ORDER BY conflict_id DESC LIMIT ?1",
        )?;
        let conflicts = statement
            .query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                Ok(SyncConflictRecord {
                    conflict_id: row.get(0)?,
                    object_kind: row.get(1)?,
                    object_id: row.get(2)?,
                    local_revision: row.get(3)?,
                    remote_revision: row.get(4)?,
                    local_origin: row.get(5)?,
                    remote_origin: row.get(6)?,
                    resolution: row.get(7)?,
                    remote_tombstone: row.get::<_, i64>(8)? != 0,
                    created_at: row.get(9)?,
                    resolved_at: row.get(10)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(conflicts)
    }

    /// Resolve a conflict: accept the preserved remote payload or keep local.
    pub fn sync_resolve_conflict(&self, conflict_id: i64, accept_remote: bool) -> Result<()> {
        let mut connection = self.writer();
        let transaction = connection.transaction()?;
        let PendingSyncConflict {
            local_revision,
            kind,
            object_id,
            resolution,
            remote_origin,
            payload_json,
            remote_tombstone,
            local_payload_json,
            remote_peer_device,
            remote_journal_id,
            remote_fingerprint,
            remote_changed_at,
        } = transaction
            .query_row(
                "SELECT object_kind, object_id, resolution, remote_origin, payload_json, remote_tombstone,
                        local_payload_json, remote_peer_device, remote_journal_id,
                        remote_fingerprint, remote_changed_at, local_revision FROM sync_conflicts
                 WHERE conflict_id=?1 AND resolved_at IS NULL",
                params![conflict_id],
                |row| {
                    Ok(PendingSyncConflict {
                        kind: row.get(0)?,
                        object_id: row.get(1)?,
                        resolution: row.get(2)?,
                        remote_origin: row.get(3)?,
                        payload_json: row.get(4)?,
                        remote_tombstone: row.get(5)?,
                        local_payload_json: row.get(6)?,
                        remote_peer_device: row.get(7)?,
                        remote_journal_id: row.get(8)?,
                        remote_fingerprint: row.get(9)?,
                        remote_changed_at: row.get(10)?,
                        local_revision: row.get(11)?,
                    })
                },
            )
            .context("unknown or already-resolved conflict")?;
        let mut fts_deletes = PendingChunkFtsDeletes::default();
        if accept_remote {
            columns_for_kind(&kind)?;
            if remote_tombstone != 0 {
                delete_synced_object(&transaction, &kind, &object_id, &mut fts_deletes)?;
            } else {
                let payload: Value = serde_json::from_str(&payload_json)?;
                validate_payload_identity(&kind, &object_id, &payload)?;
                apply_payload(&transaction, &kind, &payload, &mut fts_deletes)?;
            }
            journal_in_transaction(&transaction, &kind, &object_id)?;
        } else {
            let remote_won = resolution == "remote-wins-by-recency";
            let current_payload = object_payload(&transaction, &kind, &object_id)?;
            if remote_won {
                let Some(local_payload_json) = local_payload_json else {
                    bail!("conflict {conflict_id} has no preserved local version");
                };
                let local_payload: Value = serde_json::from_str(&local_payload_json)?;
                validate_payload_identity(&kind, &object_id, &local_payload)?;
                let remote_state_matches_payload = if remote_tombstone != 0 {
                    current_payload.is_none()
                } else {
                    let remote_payload: Value = serde_json::from_str(&payload_json)?;
                    validate_payload_identity(&kind, &object_id, &remote_payload)?;
                    current_payload.as_ref() == Some(&remote_payload)
                };
                // The import itself may have adjusted the winning version
                // (`keep_restricted`, `settle_memory_key`) as the revision
                // right after it. That is no later change by the owner.
                let remote_state_was_settled = remote_tombstone == 0
                    && current_payload.as_ref().is_some_and(|current| {
                        serde_json::from_str(&payload_json)
                            .is_ok_and(|remote| settled_by_import(&remote, &local_payload, current))
                    })
                    && transaction.query_row(
                        "SELECT COALESCE(MAX(revision),0)=?3+2 FROM sync_journal
                         WHERE object_kind=?1 AND object_id=?2",
                        params![kind, object_id, local_revision],
                        |row| row.get::<_, bool>(0),
                    )?;
                let latest_local_event: Option<(String, String, String, i64)> = transaction
                    .query_row(
                        "SELECT origin_device, fingerprint, changed_at, tombstone FROM sync_journal
                         WHERE object_kind=?1 AND object_id=?2
                         ORDER BY revision DESC LIMIT 1",
                        params![kind, object_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?;
                let latest_peer_event: Option<i64> =
                    match (remote_peer_device.as_deref(), remote_journal_id) {
                        (Some(peer), Some(_journal_id)) => transaction
                            .query_row(
                                "SELECT remote_journal_id FROM sync_peer_objects
                             WHERE peer_device=?1 AND object_kind=?2 AND object_id=?3",
                                params![peer, kind, object_id],
                                |row| row.get(0),
                            )
                            .optional()?,
                        _ => None,
                    };
                let remote_state_is_current = remote_state_matches_payload
                    && matches!(
                        (
                            latest_local_event.as_ref(),
                            remote_fingerprint.as_deref(),
                            remote_changed_at.as_deref(),
                            remote_journal_id,
                            latest_peer_event,
                        ),
                        (
                            Some((latest_origin, latest_fingerprint, latest_changed_at, latest_tombstone)),
                            Some(expected_fingerprint),
                            Some(expected_changed_at),
                            Some(expected_remote_journal_id),
                            Some(latest_journal_id),
                        ) if latest_origin == &remote_origin
                            && latest_fingerprint == expected_fingerprint
                            && latest_changed_at == expected_changed_at
                            && *latest_tombstone == remote_tombstone
                            && expected_remote_journal_id == latest_journal_id
                    );
                if remote_state_is_current || remote_state_was_settled {
                    apply_payload(&transaction, &kind, &local_payload, &mut fts_deletes)?;
                }
            }
            journal_kept_local_in_transaction(&transaction, &kind, &object_id)?;
        }
        fts_deletes.flush(&transaction)?;
        transaction.execute(
            "UPDATE sync_conflicts SET resolved_at=?2,local_payload_json=NULL WHERE conflict_id=?1",
            params![conflict_id, chrono::Utc::now().to_rfc3339()],
        )?;
        transaction.commit()?;
        Ok(())
    }
}

/// Apply one incoming entry's full effect — payload upsert or tombstone —
/// and journal the resulting local revision.
fn apply_incoming(
    transaction: &Transaction<'_>,
    entry: &SyncEntry,
    local_revision: i64,
    fts_deletes: &mut PendingChunkFtsDeletes,
) -> Result<()> {
    if entry.tombstone {
        delete_synced_object(
            transaction,
            &entry.object_kind,
            &entry.object_id,
            fts_deletes,
        )?;
        transaction.execute(
            "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
             VALUES(?1,?2,?3,?4,'deleted',1,?5)",
            params![
                entry.object_kind,
                entry.object_id,
                local_revision + 1,
                entry.origin_device,
                entry.changed_at
            ],
        )?;
        return Ok(());
    }
    let payload = require_payload(entry)?;
    let replaces_forgotten = entry.object_kind == "memory"
        && replaces_forgotten(
            entry,
            object_payload(transaction, &entry.object_kind, &entry.object_id)?.as_ref(),
        );
    apply_payload(transaction, &entry.object_kind, payload, fts_deletes)?;
    transaction.execute(
        "INSERT INTO sync_journal(object_kind,object_id,revision,origin_device,fingerprint,tombstone,changed_at)
         VALUES(?1,?2,?3,?4,?5,0,?6)",
        params![
            entry.object_kind,
            entry.object_id,
            local_revision + 1,
            entry.origin_device,
            entry.fingerprint,
            entry.changed_at
        ],
    )?;
    if replaces_forgotten {
        // A change of its own, so the device that replaced it forgets it too.
        // `updated_at` stays, so every device that does this has the same row.
        transaction.execute(
            "UPDATE memories SET status='retracted',content='',provenance_json='{}' WHERE id=?1",
            [&entry.object_id],
        )?;
        crate::store::delete_memory_fts(transaction, &entry.object_id)?;
        journal_in_transaction(transaction, "memory", &entry.object_id)?;
    }
    journal_if_settled(transaction, entry)?;
    Ok(())
}

/// Whether two versions of a document give the same chunks and code symbols.
/// The hash covers the metadata, but not the file time or the scan time.
fn same_indexed_text(left: &Value, right: &Value) -> bool {
    ["content_hash", "title", "content"]
        .iter()
        .all(|column| left[*column].is_string() && left[*column] == right[*column])
}

/// Whether `entry` is the document held here with only another file time, as
/// when two devices index their own copy of one folder.
fn same_document(entry: &SyncEntry, local: Option<&Value>) -> bool {
    entry.object_kind == "document"
        && entry
            .payload
            .as_ref()
            .zip(local)
            .is_some_and(|(remote, local)| {
                same_indexed_text(remote, local) && remote["acl_json"] == local["acl_json"]
            })
}

/// The status of a memory payload. Documents have none.
fn memory_status(payload: Option<&Value>) -> Option<&str> {
    payload?.get("status")?.as_str()
}

/// Whether `entry` only replaced (superseded) a memory that was forgotten
/// here meanwhile. Replacing says nothing about keeping the old text, so
/// forgetting stands whichever came later. An edit is different: the newer of
/// the two wins and the other is kept for review.
fn replaces_forgotten(entry: &SyncEntry, local: Option<&Value>) -> bool {
    memory_status(entry.payload.as_ref()) == Some("superseded")
        && memory_status(local) == Some("retracted")
}

/// Whether the sender had imported this store's latest version of the object
/// before it sent the bundle, by the acknowledgement in its `fence`.
fn peer_received_latest(
    transaction: &Transaction<'_>,
    entry: &SyncEntry,
    fence: Option<&SyncFence>,
) -> Result<bool> {
    let Some(fence) = fence else {
        return Ok(false);
    };
    Ok(transaction.query_row(
        "SELECT COALESCE(MAX(journal_id)<=?3,0) FROM sync_journal
         WHERE object_kind=?1 AND object_id=?2",
        params![entry.object_kind, entry.object_id, fence.ack_for_peer],
        |row| row.get(0),
    )?)
}

/// The access labels of a payload, unless it is open to everyone.
fn access_labels(payload: Option<&Value>) -> Option<String> {
    payload?
        .get("acl_json")
        .and_then(Value::as_str)
        .filter(|labels| *labels != "[]")
        .map(str::to_string)
}

/// Two devices changed an object apart from each other and one version is
/// open to everyone while the other is not. Whichever content won, keep the
/// labels: the device with the winning version may never have known them.
/// The result is a change of its own, so peers of any version receive it.
fn keep_restricted(
    transaction: &Transaction<'_>,
    entry: &SyncEntry,
    labels: Option<String>,
) -> Result<()> {
    let Some(labels) = labels else {
        return Ok(());
    };
    let (_, table) = columns_for_kind(&entry.object_kind)?;
    let restricted = transaction.execute(
        &format!("UPDATE {table} SET acl_json=?2 WHERE id=?1 AND acl_json='[]'"),
        params![entry.object_id, labels],
    )?;
    if restricted > 0 {
        journal_in_transaction(transaction, &entry.object_kind, &entry.object_id)?;
    }
    Ok(())
}

/// Whether `current` is `remote` as an import stores it when it has to adjust
/// it: with the labels of the `local` version it replaced
/// ([`keep_restricted`]) or without a key another memory holds
/// ([`settle_memory_key`]).
fn settled_by_import(remote: &Value, local: &Value, current: &Value) -> bool {
    let mut settled = remote.clone();
    if access_labels(Some(remote)).is_none() {
        settled["acl_json"] = local["acl_json"].clone();
    }
    if remote["dedupe_key"].is_string() && current["dedupe_key"].is_null() {
        settled["dedupe_key"] = Value::Null;
        if remote["status"] == "active" {
            settled["status"] = json!("superseded");
            settled["valid_until"] = current["valid_until"].clone();
        }
    }
    settled == *current && settled != *remote
}

/// Journal the stored memory when it differs from the entry that delivered it
/// (see [`settle_memory_key`]), so peers receive the settled state.
fn journal_if_settled(transaction: &Transaction<'_>, entry: &SyncEntry) -> Result<()> {
    let sent_key = entry
        .payload
        .as_ref()
        .is_some_and(|payload| payload.get("dedupe_key").is_some_and(Value::is_string));
    if entry.object_kind == "memory" && sent_key {
        let kept_key: bool = transaction.query_row(
            "SELECT dedupe_key IS NOT NULL FROM memories WHERE id=?1",
            params![entry.object_id],
            |row| row.get(0),
        )?;
        if !kept_key {
            journal_in_transaction(transaction, "memory", &entry.object_id)?;
        }
    }
    Ok(())
}

/// Delete one canonical sync object and invalidate its derived indexes.
/// How a bundle's entries relate to the receipts already recorded for the
/// peer's current incarnation.
struct ReceiptCoverage {
    /// Every entry has a receipt for its object at the same or a later
    /// journal ID, and its own content is provably received (receipt digest
    /// for its journal ID, or a version the local journal holds), or it sits
    /// below the pre-receipt legacy watermark.
    all_verified: bool,
    /// An entry reuses a received journal ID for different content.
    reused_journal_id: Option<i64>,
}

fn receipt_coverage(
    transaction: &Transaction<'_>,
    peer_device: &str,
    entries: &[SyncEntry],
    legacy_imported_watermark: i64,
) -> Result<ReceiptCoverage> {
    let mut coverage = ReceiptCoverage {
        all_verified: true,
        reused_journal_id: None,
    };
    for entry in entries {
        if entry.journal_id <= legacy_imported_watermark {
            continue;
        }
        let receipt: Option<(i64, String)> = transaction
            .query_row(
                "SELECT remote_journal_id, entry_digest FROM sync_peer_objects
                 WHERE peer_device=?1 AND object_kind=?2 AND object_id=?3",
                params![peer_device, entry.object_kind, entry.object_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let entry_digest = sync_entry_digest(entry)?;
        let received_digest: Option<String> = transaction
            .query_row(
                "SELECT entry_digest FROM sync_peer_receipts
                 WHERE peer_device=?1 AND remote_journal_id=?2",
                params![peer_device, entry.journal_id],
                |row| row.get(0),
            )
            .optional()?;
        if received_digest
            .as_ref()
            .is_some_and(|digest| *digest != entry_digest)
        {
            coverage.reused_journal_id.get_or_insert(entry.journal_id);
            coverage.all_verified = false;
            continue;
        }
        match receipt {
            Some((received, _)) if received > entry.journal_id => {
                if !entry_verified(transaction, peer_device, entry, &entry_digest)? {
                    coverage.all_verified = false;
                }
            }
            Some((received, digest)) if received == entry.journal_id => {
                if digest != entry_digest {
                    coverage.reused_journal_id.get_or_insert(entry.journal_id);
                    coverage.all_verified = false;
                }
            }
            _ => coverage.all_verified = false,
        }
    }
    Ok(coverage)
}

/// Whether this device provably received this entry before: the same
/// journal ID with the same digest, or the same version of the object is in
/// the local journal.
fn entry_verified(
    transaction: &Transaction<'_>,
    peer_device: &str,
    entry: &SyncEntry,
    entry_digest: &str,
) -> Result<bool> {
    let received: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_peer_receipts
           WHERE peer_device=?1 AND remote_journal_id=?2 AND entry_digest=?3)",
        params![peer_device, entry.journal_id, entry_digest],
        |row| row.get(0),
    )?;
    Ok(received || journal_held_fingerprint(transaction, entry)?)
}

/// Remember the digest of every entry received from a peer's current
/// incarnation, so a later replay of it can be told apart from different
/// content reusing its journal ID.
fn record_receipt(
    transaction: &Transaction<'_>,
    peer_device: &str,
    journal_id: i64,
    entry_digest: &str,
) -> Result<()> {
    transaction.execute(
        "INSERT OR IGNORE INTO sync_peer_receipts(peer_device,remote_journal_id,entry_digest)
         VALUES(?1,?2,?3)",
        params![peer_device, journal_id, entry_digest],
    )?;
    Ok(())
}

/// Whether this exact version of the object is still in the local journal.
fn journal_held_fingerprint(transaction: &Transaction<'_>, entry: &SyncEntry) -> Result<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_journal
           WHERE object_kind=?1 AND object_id=?2 AND fingerprint=?3 AND tombstone=?4)",
        params![
            entry.object_kind,
            entry.object_id,
            entry.fingerprint,
            i64::from(entry.tombstone)
        ],
        |row| row.get(0),
    )?)
}

/// Whether the local journal holds this very change, the caller having seen
/// that it is not the latest one: same author, time and content.
fn journal_moved_past(transaction: &Transaction<'_>, entry: &SyncEntry) -> Result<bool> {
    Ok(transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_journal
           WHERE object_kind=?1 AND object_id=?2 AND fingerprint=?3 AND tombstone=?4
             AND origin_device=?5 AND changed_at=?6)",
        params![
            entry.object_kind,
            entry.object_id,
            entry.fingerprint,
            i64::from(entry.tombstone),
            entry.origin_device,
            entry.changed_at
        ],
        |row| row.get(0),
    )?)
}

/// Keep a bundle that cannot be applied safely, byte for byte as decoded, so
/// nothing it carries is lost while the owner decides.
fn quarantine_bundle(
    transaction: &Transaction<'_>,
    peer_device: &str,
    reason: &str,
    fence: Option<&SyncFence>,
    entries: &[SyncEntry],
    up_to: i64,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO sync_quarantine(peer_device,reason,fence_json,entries_json,
           up_to_journal_id,created_at)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            peer_device,
            reason,
            fence.map(serde_json::to_string).transpose()?,
            serde_json::to_string(entries)?,
            up_to,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

fn delete_synced_object(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
    fts_deletes: &mut PendingChunkFtsDeletes,
) -> Result<()> {
    match kind {
        "document" => {
            fts_deletes.collect(transaction, object_id)?;
            transaction.execute(
                "DELETE FROM chunks WHERE document_id=?1",
                params![object_id],
            )?;
            Store::release_tenant_bytes(transaction, object_id)?;
            let deleted =
                transaction.execute("DELETE FROM documents WHERE id=?1", params![object_id])?;
            if deleted > 0 {
                bump_corpus_revision(transaction)?;
            }
        }
        "memory" => {
            crate::store::delete_memory_fts(transaction, object_id)?;
            let deleted =
                transaction.execute("DELETE FROM memories WHERE id=?1", params![object_id])?;
            if deleted > 0 {
                bump_memory_revision(transaction)?;
            }
        }
        other => bail!("unsupported sync object kind {other}"),
    }
    Ok(())
}

fn validate_payload_identity(kind: &str, object_id: &str, payload: &Value) -> Result<()> {
    ensure!(
        payload.get("id").and_then(Value::as_str) == Some(object_id),
        "sync {kind} payload identity does not match its journal object"
    );
    Ok(())
}

fn require_payload(entry: &SyncEntry) -> Result<&Value> {
    entry.payload.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "bundle entry {}:{} is missing its payload",
            entry.object_kind,
            entry.object_id
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn object_payload(
    transaction: &Transaction<'_>,
    kind: &str,
    object_id: &str,
) -> Result<Option<Value>> {
    let (columns, table) = columns_for_kind(kind)?;
    let sql = format!("SELECT {} FROM {table} WHERE id=?1", columns.join(", "));
    let mut statement = transaction.prepare_cached(&sql)?;
    let mut rows = statement.query(params![object_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut payload = serde_json::Map::new();
    for (index, column) in columns.iter().enumerate() {
        payload.insert((*column).to_string(), json_value_from_column(row, index)?);
    }
    Ok(Some(Value::Object(payload)))
}

fn record_conflict(
    transaction: &Transaction<'_>,
    peer_device: &str,
    entry: &SyncEntry,
    local_revision: i64,
    local_origin: &str,
    resolution: &str,
) -> Result<()> {
    let local_payload_json = object_payload(transaction, &entry.object_kind, &entry.object_id)?
        .map(|payload| payload.to_string());
    transaction.execute(
        "INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,
           local_origin,remote_origin,resolution,payload_json,remote_tombstone,
           local_payload_json,remote_peer_device,remote_journal_id,remote_fingerprint,
           remote_changed_at,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            entry.object_kind,
            entry.object_id,
            local_revision,
            entry.revision,
            local_origin,
            entry.origin_device,
            resolution,
            entry.payload.as_ref().unwrap_or(&Value::Null).to_string(),
            i64::from(entry.tombstone),
            local_payload_json,
            peer_device,
            entry.journal_id,
            entry.fingerprint,
            entry.changed_at,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_identity;
    use crate::memory::MemoryInput;
    use crate::model::Document;
    use crate::store::Store;
    use chrono::Utc;
    use rusqlite::OptionalExtension;
    use tempfile::tempdir;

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

    fn memory_input(title: &str, content: &str) -> MemoryInput {
        MemoryInput {
            kind: "semantic".into(),
            project: "demo".into(),
            title: title.into(),
            content: content.into(),
            source: "test".into(),
            source_id: String::new(),
            dedupe_key: None,
            confidence: 0.9,
            importance: 0.8,
            acl: Vec::new(),
            provenance: serde_json::json!({}),
            supersedes_id: None,
            valid_until: None,
        }
    }

    struct PeerStores {
        _guard_a: tempfile::TempDir,
        _guard_b: tempfile::TempDir,
        store_a: Store,
        store_b: Store,
        device_a: String,
        device_b: String,
        recovery: String,
    }

    /// Two paired stores: A holds the account root, B adopts an exported
    /// credential for its enrolled device.
    fn paired_stores() -> PeerStores {
        let guard_a = tempdir().expect("temp a");
        let guard_b = tempdir().expect("temp b");
        let store_a = Store::open(&guard_a.path().join("a.sqlite3")).expect("open a");
        let store_b = Store::open(&guard_b.path().join("b.sqlite3")).expect("open b");
        let initialized = device_identity::initialize(&store_a, "laptop", 100).expect("initialize");
        let recovery = initialized.recovery_key.expose().to_string();
        let device_a = initialized.local_device.device_id.clone();
        let mut registry = device_identity::load(&store_a)
            .expect("load")
            .expect("registry");
        let enrolled = device_identity::enroll(&store_a, &mut registry, &recovery, "desktop", 100)
            .expect("enroll");
        let device_b = enrolled.device_id.clone();
        let export = device_identity::export_device(&registry, &device_b).expect("export");
        device_identity::adopt(&store_b, &export, &recovery, 100).expect("adopt");
        PeerStores {
            _guard_a: guard_a,
            _guard_b: guard_b,
            store_a,
            store_b,
            device_a,
            device_b,
            recovery,
        }
    }

    /// Unfenced A -> B exchange without sealing, for tests about conflict
    /// semantics that craft their own follow-up bundles.
    fn legacy_exchange(
        sender: &Store,
        sender_device: &str,
        target_device: &str,
        target: &Store,
    ) -> ApplyReport {
        let (entries, up_to) = sender
            .sync_export_entries(target_device, 500)
            .expect("export");
        let report = target
            .sync_import_entries(sender_device, entries, up_to)
            .expect("apply");
        let ack = target.sync_imported_watermark(sender_device).expect("ack");
        sender
            .sync_acknowledge_peer(target_device, ack)
            .expect("ack");
        report
    }

    /// Export A -> sealed bundle for B, open and apply on B.
    fn exchange(
        sender: &Store,
        target_device: &str,
        recovery: &str,
        target: &Store,
    ) -> ApplyReport {
        exchange_limit(sender, target_device, recovery, target, 500)
    }

    fn exchange_limit(
        sender: &Store,
        target_device: &str,
        recovery: &str,
        target: &Store,
        limit: usize,
    ) -> ApplyReport {
        let registry = device_identity::load(sender)
            .expect("load")
            .expect("registry");
        let export = sender
            .sync_export_bundle(target_device, limit)
            .expect("export");
        let payload = export.payload(None);
        let bundle = device_identity::seal_sync_bundle(
            sender,
            &registry,
            recovery,
            target_device,
            payload.to_string().as_bytes(),
        )
        .expect("seal bundle");
        let target_registry = device_identity::load(target)
            .expect("load")
            .expect("registry");
        let (header, payload_bytes) =
            device_identity::open_sync_bundle(target, &target_registry, recovery, &bundle)
                .expect("open bundle");
        let sender_device = header
            .get("sender_device")
            .and_then(Value::as_str)
            .expect("sender")
            .to_string();
        let payload: Value = serde_json::from_slice(&payload_bytes).expect("payload json");
        let (entries, up_to, fence) = parse_sync_payload(&payload).expect("payload");
        target
            .sync_import_bundle(&sender_device, fence.as_ref(), entries, up_to)
            .expect("apply")
    }

    fn document_content(store: &Store, source_id: &str) -> Option<String> {
        let connection = store.sync_write_connection().lock().expect("lock");
        let id = crate::store::stable_id("test", source_id);
        connection
            .query_row(
                "SELECT content FROM documents WHERE id=?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .expect("query")
    }

    fn journal_count(store: &Store) -> i64 {
        store
            .sync_status()
            .expect("status")
            .get("journal_entries")
            .and_then(Value::as_i64)
            .expect("journal_entries")
    }

    fn acked_watermark(store: &Store, peer_device: &str) -> i64 {
        store
            .sync_status()
            .expect("status")
            .get("peers")
            .and_then(Value::as_array)
            .and_then(|peers| {
                peers
                    .iter()
                    .find(|peer| peer["peer_device"] == peer_device)
                    .and_then(|peer| peer["acked_watermark"].as_i64())
            })
            .expect("peer acked watermark")
    }

    fn local_high_water(store: &Store) -> i64 {
        let mut connection = store.sync_write_connection().lock().expect("lock");
        let transaction = connection.transaction().expect("transaction");
        journal_high_water(&transaction).expect("high water")
    }

    #[test]
    fn direct_peer_acknowledgements_are_clamped_to_issued_journal_ids() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("one", "first"), &[])
            .unwrap();
        let high_water = local_high_water(&peers.store_a);
        assert!(high_water > 0);
        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, 1_000_000)
            .unwrap();
        assert_eq!(acked_watermark(&peers.store_a, &peers.device_b), high_water);
        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, -5)
            .unwrap();
        assert_eq!(
            acked_watermark(&peers.store_a, &peers.device_b),
            high_water,
            "acks only advance"
        );
    }

    #[test]
    fn bundle_acknowledgements_are_clamped_to_issued_journal_ids() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("one", "first"), &[])
            .unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        peers
            .store_b
            .upsert(&document("two", "second"), &[])
            .unwrap();
        let mut export = peers
            .store_b
            .sync_export_bundle(&peers.device_a, 500)
            .expect("export");
        assert!(export.fence.ack_peer_incarnation.is_some());
        export.fence.ack_for_peer = 1_000_000;
        let issued_before_import = local_high_water(&peers.store_a);
        peers
            .store_a
            .sync_import_bundle(
                &peers.device_b,
                Some(&export.fence),
                export.entries,
                export.up_to,
            )
            .expect("import");
        assert_eq!(
            acked_watermark(&peers.store_a, &peers.device_b),
            issued_before_import,
            "a peer cannot acknowledge journal IDs this store never issued"
        );
    }

    #[test]
    fn bundles_with_invalid_changed_at_are_rejected_before_applying() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("remote", "remote content"), &[])
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .expect("export");
        for bogus in [
            "yesterday",
            "",
            "2026-13-01T00:00:00Z",
            "2026-01-01 00:00:00",
        ] {
            entries[0].changed_at = bogus.into();
            let error = peers
                .store_b
                .sync_import_entries(&peers.device_a, entries.clone(), up_to)
                .expect_err("bogus changed_at must fail the bundle");
            assert!(error.to_string().contains("changed_at"), "{bogus:?}");
        }
        assert_eq!(document_content(&peers.store_b, "remote"), None);
    }

    #[test]
    fn changed_at_ordering_compares_instants_not_text() {
        use std::cmp::Ordering;
        assert_eq!(
            changed_at_order("2026-01-01T01:00:00+01:00", "2026-01-01T00:00:00Z"),
            Ordering::Equal
        );
        assert_eq!(
            changed_at_order("2026-01-01T00:00:00Z", "2026-01-01T00:00:00+00:00"),
            Ordering::Equal
        );
        // Textually '.' sorts before 'Z', which would call the later
        // instant older.
        assert_eq!(
            changed_at_order("2026-01-01T00:00:00.500Z", "2026-01-01T00:00:00Z"),
            Ordering::Greater
        );
        assert_eq!(
            changed_at_order("2025-12-31T23:00:00-02:00", "2026-01-01T00:00:00Z"),
            Ordering::Greater
        );
    }

    #[test]
    fn import_compaction_only_rescans_when_the_minimum_ack_advances() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("one", "first"), &[])
            .unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        exchange(
            &peers.store_b,
            &peers.device_a,
            &peers.recovery,
            &peers.store_a,
        );
        let compacted_through = |store: &Store| {
            let mut connection = store.sync_write_connection().lock().expect("lock");
            let transaction = connection.transaction().expect("transaction");
            sync_meta_i64(&transaction, SYNC_COMPACTED_THROUGH_META).expect("meta")
        };
        let through = compacted_through(&peers.store_a).expect("compaction recorded");
        assert_eq!(through, acked_watermark(&peers.store_a, &peers.device_b));
        assert_eq!(
            peers.store_a.sync_compact_if_acks_advanced().unwrap(),
            0,
            "an unchanged minimum ack skips the journal scan"
        );
        assert_eq!(compacted_through(&peers.store_a), Some(through));
    }

    #[test]
    fn mismatched_payload_identity_rolls_back_the_bundle_before_overwrite_or_ack() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("first", "first remote"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("incoming", "remote content"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("victim", "keep local"), &[])
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        assert_eq!(entries.len(), 2);
        let target = crate::store::stable_id("test", "victim");
        entries[1]
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".into(), serde_json::json!(target));

        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "victim").as_deref(),
            Some("keep local")
        );
        assert!(document_content(&peers.store_b, "first").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
    }

    #[test]
    fn mismatched_identity_is_rejected_before_matching_fingerprint_acknowledgement() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("same", "remote"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("same", "local"), &[])
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let local_fingerprint: String = peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .query_row(
                "SELECT fingerprint FROM sync_journal WHERE object_kind='document' AND object_id=?1 ORDER BY revision DESC LIMIT 1",
                [&entries[0].object_id],
                |row| row.get(0),
            )
            .unwrap();
        entries[0].fingerprint = local_fingerprint;
        entries[0]
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".into(), serde_json::json!("wrong"));

        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "same").as_deref(),
            Some("local")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
    }

    #[test]
    fn invalid_saved_remote_conflict_cannot_overwrite_another_document() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("incoming", "remote"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("victim", "keep local"), &[])
            .unwrap();
        let (mut entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let mut entry = entries.remove(0);
        let target = crate::store::stable_id("test", "victim");
        entry
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".into(), serde_json::json!(target));
        {
            let connection = peers.store_b.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,
                     local_origin,remote_origin,resolution,payload_json,created_at)
                     VALUES('document',?1,1,1,'local','remote','pending',?2,'2026-01-01T00:00:00Z')",
                    params![entry.object_id, entry.payload.unwrap().to_string()],
                )
                .unwrap();
        }
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);

        assert!(
            peers
                .store_b
                .sync_resolve_conflict(conflict.conflict_id, true)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "victim").as_deref(),
            Some("keep local")
        );
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_none()
        );
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .unwrap();
    }

    #[test]
    fn invalid_saved_local_conflict_cannot_overwrite_another_document() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("shared", "remote wins"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("shared", "local loses"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("victim", "keep victim"), &[])
            .unwrap();
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_journal SET changed_at='2000-01-01T00:00:00Z'
                 WHERE object_kind='document' AND object_id=?1",
                [crate::store::stable_id("test", "shared")],
            )
            .unwrap();
        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, entries, up_to)
            .unwrap();
        assert_eq!(report.conflicts_resolved_remote, 1);
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        let victim_id = crate::store::stable_id("test", "victim");
        let malformed_local = serde_json::json!({
            "id": victim_id,
            "content": "must not overwrite victim"
        });
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_conflicts SET local_payload_json=?2 WHERE conflict_id=?1",
                params![conflict.conflict_id, malformed_local.to_string()],
            )
            .unwrap();

        assert!(
            peers
                .store_b
                .sync_resolve_conflict(conflict.conflict_id, false)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "victim").as_deref(),
            Some("keep victim")
        );
        assert_eq!(
            document_content(&peers.store_b, "shared").as_deref(),
            Some("remote wins")
        );
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_none()
        );
    }

    #[test]
    fn payloadless_legacy_entries_are_acknowledged_without_mutation() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("legacy", "source content"), &[])
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        entries[0].payload = None;

        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, entries, up_to)
            .expect("legacy payloadless entry is acknowledged");
        assert_eq!(report.acknowledged, 1);
        assert!(document_content(&peers.store_b, "legacy").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            up_to
        );
    }

    /// Fenced A -> B delivery without sealing: export one page and import it
    /// the way the CLI does, so the fence travels with the entries.
    fn deliver(
        sender: &Store,
        sender_device: &str,
        target: &Store,
        target_device: &str,
        limit: usize,
    ) -> ApplyReport {
        let export = sender
            .sync_export_bundle(target_device, limit)
            .expect("export");
        target
            .sync_import_bundle(
                sender_device,
                Some(&export.fence),
                export.entries,
                export.up_to,
            )
            .expect("import")
    }

    fn restore_into(guard: &tempfile::TempDir, name: &str, backup: &std::path::Path) -> Store {
        let path = guard.path().join(name);
        Store::restore(&path, backup, None).expect("restore");
        Store::open(&path).expect("open restored")
    }

    fn open_conflict_count(store: &Store) -> usize {
        store
            .sync_list_conflicts(50)
            .unwrap()
            .into_iter()
            .filter(|conflict| conflict.resolved_at.is_none())
            .count()
    }

    #[test]
    fn restored_sender_reusing_a_lower_journal_id_must_deliver_new_state() {
        let peers = paired_stores();
        let backup = peers._guard_a.path().join("sender-before.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        peers
            .store_a
            .upsert(&document("restored-sender", "version one"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        peers
            .store_a
            .upsert(&document("restored-sender", "version two"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        let cursor_before: i64 = peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .query_row(
                "SELECT remote_journal_id FROM sync_peer_objects WHERE peer_device=?1",
                params![peers.device_a],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cursor_before, 2);

        let restored = restore_into(&peers._guard_a, "restored-sender.sqlite3", &backup);
        restored
            .upsert(&document("restored-sender", "new after restore"), &[])
            .unwrap();
        let export = restored.sync_export_bundle(&peers.device_b, 10).unwrap();
        assert_eq!(
            export.entries[0].journal_id, 1,
            "the backup reset SQLite's sequence, so the ID is reused"
        );
        assert_eq!(export.fence.generation, 1);
        let report = peers
            .store_b
            .sync_import_bundle(
                &peers.device_a,
                Some(&export.fence),
                export.entries,
                export.up_to,
            )
            .unwrap();
        assert!(report.peer_restored);
        assert_eq!(report.applied, 1);
        assert_eq!(
            document_content(&peers.store_b, "restored-sender").as_deref(),
            Some("new after restore"),
            "a restored sender's new state must not be mistaken for a stale event"
        );
        // The version the restore lost is preserved for review, not silently replaced.
        let conflicts = peers.store_b.sync_list_conflicts(10).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].resolution, "remote-wins-by-recency");
    }

    #[test]
    fn restored_sender_cannot_use_the_unfenced_export_or_replay_unfenced() {
        let peers = paired_stores();
        let backup = peers._guard_a.path().join("before.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        peers
            .store_a
            .upsert(&document("first", "one"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            500,
        );

        let restored = restore_into(&peers._guard_a, "restored.sqlite3", &backup);
        restored.upsert(&document("second", "two"), &[]).unwrap();
        // The unfenced export would reuse journal 1 with nothing to tell B.
        assert!(restored.sync_export_entries(&peers.device_b, 500).is_err());
        // And an unfenced bundle from a peer that identified itself is refused.
        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );

        deliver(
            &restored,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            500,
        );
        assert_eq!(
            document_content(&peers.store_b, "second").as_deref(),
            Some("two")
        );
        assert_eq!(
            document_content(&peers.store_b, "first").as_deref(),
            Some("one"),
            "the restored sender backed up before `first`: B keeps what it already held"
        );
    }

    #[test]
    fn restored_receiver_must_recover_an_already_acknowledged_page() {
        let peers = paired_stores();
        let receiver_backup = peers._guard_b.path().join("receiver-before-import.sqlite3");
        peers.store_b.backup(&receiver_backup).unwrap();

        peers
            .store_a
            .upsert(&document("restored-receiver-first", "first page"), &[])
            .unwrap();
        let first = peers
            .store_a
            .sync_export_bundle(&peers.device_b, 1)
            .unwrap();
        peers
            .store_b
            .sync_import_bundle(
                &peers.device_a,
                Some(&first.fence),
                first.entries,
                first.up_to,
            )
            .unwrap();
        // B tells A it holds the first page, and A records that acknowledgement.
        deliver(
            &peers.store_b,
            &peers.device_b,
            &peers.store_a,
            &peers.device_a,
            10,
        );
        assert!(
            peers
                .store_a
                .sync_export_bundle(&peers.device_b, 10)
                .unwrap()
                .entries
                .iter()
                .all(|entry| entry.object_id
                    != crate::store::stable_id("test", "restored-receiver-first")),
            "A believes B holds the first page"
        );

        let restored = restore_into(
            &peers._guard_b,
            "restored-receiver.sqlite3",
            &receiver_backup,
        );
        assert_eq!(
            restored.sync_imported_watermark(&peers.device_a).unwrap(),
            0
        );
        peers
            .store_a
            .upsert(&document("restored-receiver-second", "second page"), &[])
            .unwrap();

        // A still believes B holds the first page, so it sends only the second. The
        // restored receiver notices the gap and applies nothing past it.
        let report = deliver(
            &peers.store_a,
            &peers.device_a,
            &restored,
            &peers.device_b,
            10,
        );
        assert!(report.needs_resync);
        assert_eq!(report.applied, 0);
        assert!(document_content(&restored, "restored-receiver-second").is_none());
        assert_eq!(
            restored.sync_imported_watermark(&peers.device_a).unwrap(),
            0
        );

        // Its next bundle carries its new incarnation and real watermark, which
        // resets A's record of what B holds.
        let back = deliver(
            &restored,
            &peers.device_b,
            &peers.store_a,
            &peers.device_a,
            10,
        );
        assert!(back.peer_restored);
        deliver(
            &peers.store_a,
            &peers.device_a,
            &restored,
            &peers.device_b,
            10,
        );
        assert_eq!(
            document_content(&restored, "restored-receiver-first").as_deref(),
            Some("first page"),
            "sender must recover a page its receiver lost during restore"
        );
        assert_eq!(
            document_content(&restored, "restored-receiver-second").as_deref(),
            Some("second page")
        );
        assert_eq!(open_conflict_count(&restored), 0);
        assert_eq!(open_conflict_count(&peers.store_a), 0);
    }

    #[test]
    fn restored_sender_stale_state_does_not_roll_back_the_receiver_and_converges() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("shared", "version one"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        let backup = peers._guard_a.path().join("sender-at-v1.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        peers
            .store_a
            .upsert(&document("shared", "version two"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );

        let restored = restore_into(&peers._guard_a, "restored.sqlite3", &backup);
        assert_eq!(
            document_content(&restored, "shared").as_deref(),
            Some("version one")
        );
        // The restored sender replays version one. B already holds a later version
        // from the same author, so it keeps it without raising a conflict.
        let report = deliver(
            &restored,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        assert!(report.peer_restored);
        assert_eq!(
            document_content(&peers.store_b, "shared").as_deref(),
            Some("version two")
        );
        assert_eq!(open_conflict_count(&peers.store_b), 0);

        // B returns the version the sender lost; it is the sender's own history,
        // so it catches up cleanly instead of conflicting with itself.
        deliver(
            &peers.store_b,
            &peers.device_b,
            &restored,
            &peers.device_a,
            10,
        );
        assert_eq!(
            document_content(&restored, "shared").as_deref(),
            Some("version two")
        );
        assert_eq!(open_conflict_count(&restored), 0);
    }

    #[test]
    fn acknowledgement_for_a_previous_incarnation_is_ignored() {
        let peers = paired_stores();
        let backup = peers._guard_a.path().join("before.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        peers.store_a.upsert(&document("one", "one"), &[]).unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        // B's ack names A's old incarnation and is already in flight.
        let stale = peers
            .store_b
            .sync_export_bundle(&peers.device_a, 10)
            .unwrap();
        assert_eq!(stale.fence.ack_for_peer, 1);

        let restored = restore_into(&peers._guard_a, "restored.sqlite3", &backup);
        restored.upsert(&document("two", "two"), &[]).unwrap();
        restored
            .sync_import_bundle(
                &peers.device_b,
                Some(&stale.fence),
                stale.entries.clone(),
                stale.up_to,
            )
            .unwrap();
        let export = restored.sync_export_bundle(&peers.device_b, 10).unwrap();
        assert_eq!(
            export.fence.base_watermark, 0,
            "an ack for journal IDs of the old incarnation must not count"
        );
        assert!(export.entries.iter().any(|entry| entry.journal_id == 1));
    }

    #[test]
    fn sender_rolled_back_without_a_new_incarnation_fails_closed() {
        let peers = paired_stores();
        for name in ["a", "b", "c"] {
            peers.store_a.upsert(&document(name, name), &[]).unwrap();
        }
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            3
        );
        // A copied database file would keep the incarnation but lose later IDs.
        // With nothing new in it, the page cannot be told apart from a replayed
        // older page and changes nothing.
        let mut export = peers
            .store_a
            .sync_export_bundle(&peers.device_b, 10)
            .unwrap();
        export.fence.journal_high_water = 1;
        let report = peers
            .store_b
            .sync_import_bundle(&peers.device_a, Some(&export.fence), Vec::new(), 0)
            .unwrap();
        assert!(report.stale_replay && !report.quarantined);
        // Once the copy writes, it reuses journal ID 2 for an object this device
        // never received from it. That is kept, not applied and not dropped.
        let mut reused = export.clone();
        reused.fence.journal_high_water = 2;
        let mut entry = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap()
            .0
            .remove(1);
        entry.object_id = crate::store::stable_id("test", "after-copy");
        entry.payload = None;
        entry.fingerprint = "after-copy".into();
        let report = peers
            .store_b
            .sync_import_bundle(
                &peers.device_a,
                Some(&reused.fence),
                vec![entry.clone()],
                entry.journal_id,
            )
            .unwrap();
        assert!(report.quarantined);
        assert_eq!(report.applied, 0);
        assert!(document_content(&peers.store_b, "after-copy").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            3
        );
        assert_eq!(
            peers.store_b.sync_status().unwrap()["quarantined_bundles"],
            1
        );
        let kept = peers.store_b.sync_list_quarantine(10).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["entries"][0]["fingerprint"], "after-copy");
        // A page claiming entries beyond its own high water is malformed too.
        let mut export = peers
            .store_a
            .sync_export_bundle(&peers.device_b, 10)
            .unwrap();
        export.fence.journal_high_water = 0;
        assert!(
            peers
                .store_b
                .sync_import_bundle(&peers.device_a, Some(&export.fence), export.entries, 3)
                .is_err()
        );
    }

    #[test]
    fn tombstones_only_delete_their_own_kind_when_ids_collide() {
        for deleted_kind in ["memory", "document"] {
            for remote_wins in [false, true] {
                let peers = paired_stores();
                let mut doc = document("shared.rs", "pub fn kept_symbol() {}\n");
                doc.source = "code".into();
                doc.metadata =
                    serde_json::json!({"code":{"repository_id":"repo"}, "links":["target"]});
                let id = crate::store::stable_id(&doc.source, &doc.source_id);
                peers
                    .store_b
                    .upsert(&doc, &[(doc.content.clone(), vec![1.0])])
                    .unwrap();
                let memory = peers
                    .store_b
                    .remember(&memory_input("shared memory", "keep memory"))
                    .unwrap();
                // The wire protocol allows IDs in separate kind namespaces. A
                // legacy/imported memory can share a document ID even though new
                // local IDs happen to use different formats.
                {
                    let conn = peers.store_b.sync_write_connection().lock().unwrap();
                    conn.execute(
                        "UPDATE memories SET id=?1 WHERE id=?2",
                        params![id, memory.id],
                    )
                    .unwrap();
                    conn.execute(
                        "UPDATE memories_fts SET memory_id=?1 WHERE memory_id=?2",
                        params![id, memory.id],
                    )
                    .unwrap();
                    conn.execute("UPDATE sync_journal SET object_id=?1 WHERE object_kind='memory' AND object_id=?2", params![id, memory.id]).unwrap();
                    if !remote_wins {
                        conn.execute("UPDATE sync_journal SET origin_device=?1 WHERE object_kind=?2 AND object_id=?3", params![peers.device_a, deleted_kind, id]).unwrap();
                    }
                    let count = |sql: &str| -> i64 {
                        conn.query_row(sql, [&id], |row| row.get(0)).unwrap()
                    };
                    assert_eq!(
                        count("SELECT count(*) FROM document_links WHERE document_id=?1"),
                        1
                    );
                    assert_eq!(
                        count("SELECT count(*) FROM code_indexes WHERE document_id=?1"),
                        1
                    );
                }
                let entry = SyncEntry {
                    journal_id: 1,
                    object_kind: deleted_kind.into(),
                    object_id: id.clone(),
                    revision: 2,
                    origin_device: peers.device_a.clone(),
                    fingerprint: "deleted".into(),
                    tombstone: true,
                    changed_at: "9999-01-01T00:00:00Z".into(),
                    payload: None,
                };
                let report = peers
                    .store_b
                    .sync_import_entries(&peers.device_a, vec![entry], 1);
                if remote_wins {
                    let report = report.expect("record and apply remote-winning tombstone");
                    assert_eq!(report.conflicts_resolved_remote, 1);
                    assert_eq!(report.tombstones_applied, 1);
                    assert_eq!(report.conflicts_recorded_local, 0);
                } else {
                    let report = report.expect("apply uncontested tombstone");
                    assert_eq!(report.tombstones_applied, 1);
                    assert_eq!(report.conflicts_resolved_remote, 0);
                }
                let conn = peers.store_b.sync_write_connection().lock().unwrap();
                let count =
                    |sql: &str| -> i64 { conn.query_row(sql, [&id], |row| row.get(0)).unwrap() };
                let expected_docs = i64::from(deleted_kind != "document");
                let expected_memory = i64::from(deleted_kind != "memory");
                assert_eq!(
                    count("SELECT count(*) FROM documents WHERE id=?1"),
                    expected_docs,
                    "{deleted_kind}: document"
                );
                assert_eq!(
                    count("SELECT count(*) FROM chunks WHERE document_id=?1"),
                    expected_docs,
                    "{deleted_kind}: chunks"
                );
                assert_eq!(
                    count("SELECT count(*) FROM chunks_fts WHERE chunk_id LIKE ?1 || ':%'"),
                    expected_docs,
                    "{deleted_kind}: chunk FTS"
                );
                assert_eq!(
                    count("SELECT count(*) FROM document_links WHERE document_id=?1"),
                    expected_docs,
                    "{deleted_kind}: document links"
                );
                assert_eq!(
                    count("SELECT count(*) FROM code_indexes WHERE document_id=?1"),
                    expected_docs,
                    "{deleted_kind}: code index"
                );
                assert_eq!(
                    count("SELECT count(*) FROM memories WHERE id=?1"),
                    expected_memory,
                    "{deleted_kind}: memory"
                );
                assert_eq!(
                    count("SELECT count(*) FROM memories_fts WHERE memory_id=?1"),
                    expected_memory,
                    "{deleted_kind}: memory FTS"
                );
                if remote_wins {
                    let conflict: (i64, String) = conn
                        .query_row(
                            "SELECT remote_tombstone, payload_json FROM sync_conflicts",
                            [],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .unwrap();
                    assert_eq!(conflict, (1, "null".into()));
                    let watermark: i64 = conn
                        .query_row(
                            "SELECT imported_watermark FROM sync_watermarks WHERE peer_device=?1",
                            [&peers.device_a],
                            |row| row.get(0),
                        )
                        .unwrap();
                    assert_eq!(watermark, 1);
                } else {
                    let conflicts: i64 = conn
                        .query_row("SELECT count(*) FROM sync_conflicts", [], |row| row.get(0))
                        .unwrap();
                    assert_eq!(conflicts, 0);
                }
            }
        }
    }

    #[test]
    fn tombstone_conflict_can_keep_local_and_replay_without_duplicate_conflicts() {
        let peers = paired_stores();
        peers
            .store_b
            .upsert(&document("keep-local", "local edit"), &[])
            .expect("local edit");
        peers
            .store_b
            .sync_acknowledge_peer(&peers.device_a, 1)
            .expect("peer acknowledged the local edit");
        let id = crate::store::stable_id("test", "keep-local");
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id,
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: None,
        };

        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry.clone()], 1)
            .expect("record local-winning tombstone conflict");
        assert_eq!(report.conflicts_recorded_local, 1);
        assert_eq!(report.tombstones_applied, 0);
        assert_eq!(
            document_content(&peers.store_b, "keep-local").as_deref(),
            Some("local edit")
        );
        let conflict = peers
            .store_b
            .sync_list_conflicts(10)
            .expect("list conflicts")
            .remove(0);
        assert!(conflict.remote_tombstone);
        assert!(conflict.resolved_at.is_none());

        let replay = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry.clone()], 1)
            .expect("replay acknowledged tombstone");
        assert_eq!(replay.acknowledged, 1);
        assert_eq!(peers.store_b.sync_list_conflicts(10).unwrap().len(), 1);
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            1
        );

        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep local");
        let (outgoing, _) = peers
            .store_b
            .sync_export_entries(&peers.device_a, 10)
            .expect("export local resolution");
        assert_eq!(
            outgoing.len(),
            1,
            "keeping local republishes the acknowledged edit"
        );
        assert!(!outgoing[0].tombstone);
        assert_eq!(
            outgoing[0].payload.as_ref().unwrap()["content"],
            "local edit"
        );

        let replay = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry], 1)
            .expect("replay after resolution");
        assert_eq!(replay.acknowledged, 1);
        assert_eq!(peers.store_b.sync_list_conflicts(10).unwrap().len(), 1);
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_some()
        );
    }

    #[test]
    fn accepting_remote_tombstone_deletes_rows_and_releases_tenant_bytes() {
        let peers = paired_stores();
        peers
            .store_b
            .meta_set("tenant.max_documents", "10")
            .unwrap();
        peers
            .store_b
            .meta_set("tenant.storage_quota_bytes", "10000")
            .unwrap();
        let mut doc = document("accept-remote", "delete this local edit");
        doc.metadata = serde_json::json!({"links":["local-target"]});
        peers
            .store_b
            .upsert(&doc, &[(doc.content.clone(), vec![1.0])])
            .expect("local document");
        let id = crate::store::stable_id("test", "accept-remote");
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_journal SET changed_at='9999-01-01T00:00:00Z' WHERE object_kind='document' AND object_id=?1",
                params![id],
            )
            .unwrap();
        let expected_bytes_used = doc.content.len().to_string();
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some(expected_bytes_used.as_str())
        );
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.documents")
                .unwrap()
                .as_deref(),
            Some("1")
        );
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id.clone(),
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: None,
        };
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry.clone()], 1)
            .expect("record conflict");
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        let corpus_revision = peers.store_b.corpus_revision().unwrap();
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, true)
            .expect("accept remote tombstone");

        assert!(document_content(&peers.store_b, "accept-remote").is_none());
        assert!(peers.store_b.corpus_revision().unwrap() > corpus_revision);
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some("0")
        );
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.documents")
                .unwrap()
                .as_deref(),
            Some("0")
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let retained_local_payload: Option<String> = connection
            .query_row(
                "SELECT local_payload_json FROM sync_conflicts WHERE conflict_id=?1",
                params![conflict.conflict_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            retained_local_payload.is_none(),
            "resolved tombstone conflicts must not retain deleted document contents"
        );
        for (sql, label) in [
            ("SELECT count(*) FROM chunks WHERE document_id=?1", "chunks"),
            (
                "SELECT count(*) FROM chunks_fts WHERE chunk_id LIKE ?1 || ':%'",
                "chunks FTS",
            ),
            (
                "SELECT count(*) FROM document_links WHERE document_id=?1",
                "links",
            ),
            (
                "SELECT count(*) FROM code_indexes WHERE document_id=?1",
                "code index",
            ),
        ] {
            let count: i64 = connection.query_row(sql, [&id], |row| row.get(0)).unwrap();
            assert_eq!(count, 0, "accepted tombstone removes {label}");
        }
        let (tombstone, origin): (i64, String) = connection
            .query_row(
                "SELECT tombstone, origin_device FROM sync_journal
                 WHERE object_kind='document' AND object_id=?1 ORDER BY revision DESC LIMIT 1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(tombstone, 1);
        assert_eq!(
            origin, peers.device_b,
            "accepted deletion is journaled locally"
        );
        drop(connection);

        let replay = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry], 1)
            .expect("replayed source tombstone");
        assert_eq!(replay.acknowledged, 1);
        assert!(document_content(&peers.store_b, "accept-remote").is_none());
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_some()
        );
    }

    #[test]
    fn remote_winning_tombstone_can_restore_preserved_local_edit() {
        let peers = paired_stores();
        peers
            .store_b
            .meta_set("tenant.max_documents", "10")
            .unwrap();
        peers
            .store_b
            .meta_set("tenant.storage_quota_bytes", "10000")
            .unwrap();
        let mut doc = document("remote-winner", "local version to preserve");
        doc.metadata = serde_json::json!({"links":["local-target"]});
        peers
            .store_b
            .upsert(&doc, &[(doc.content.clone(), vec![1.0])])
            .expect("local document");
        let id = crate::store::stable_id("test", "remote-winner");
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_journal SET changed_at='2000-01-01T00:00:00Z' WHERE object_kind='document' AND object_id=?1",
                params![id],
            )
            .unwrap();
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id.clone(),
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "9999-01-01T00:00:00Z".into(),
            payload: None,
        };
        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry], 1)
            .expect("remote-winning tombstone");
        assert_eq!(report.conflicts_resolved_remote, 1);
        assert_eq!(report.tombstones_applied, 1);
        assert!(document_content(&peers.store_b, "remote-winner").is_none());
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some("0")
        );
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        assert!(conflict.remote_tombstone);

        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep the preserved local edit");
        assert_eq!(
            document_content(&peers.store_b, "remote-winner").as_deref(),
            Some("local version to preserve")
        );
        let expected_bytes = doc.content.len().to_string();
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some(expected_bytes.as_str()),
            "restoring the kept local version restores tenant byte accounting"
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let target: String = connection
            .query_row(
                "SELECT target FROM document_links WHERE document_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(target, "local-target");
        let (tombstone, origin): (i64, String) = connection
            .query_row(
                "SELECT tombstone, origin_device FROM sync_journal
                 WHERE object_kind='document' AND object_id=?1 ORDER BY revision DESC LIMIT 1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(tombstone, 0);
        assert_eq!(origin, peers.device_b);
        drop(connection);
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_some()
        );
    }

    #[test]
    fn keep_local_preserves_edit_made_after_remote_tombstone_conflict() {
        let peers = paired_stores();
        peers
            .store_b
            .upsert(&document("intervening-edit", "conflict-time edit"), &[])
            .unwrap();
        let id = crate::store::stable_id("test", "intervening-edit");
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id,
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "9999-01-01T00:00:00Z".into(),
            payload: None,
        };
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry], 1)
            .expect("remote-winning tombstone");
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        assert!(document_content(&peers.store_b, "intervening-edit").is_none());

        peers
            .store_b
            .upsert(&document("intervening-edit", "newer local edit"), &[])
            .expect("edit after conflict");
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep current local state");
        assert_eq!(
            document_content(&peers.store_b, "intervening-edit").as_deref(),
            Some("newer local edit"),
            "resolution must not restore the stale conflict-time snapshot"
        );
    }

    #[test]
    fn keep_local_does_not_resurrect_after_local_recreate_and_delete() {
        let peers = paired_stores();
        peers
            .store_b
            .upsert(&document("recreate-delete", "conflict-time edit"), &[])
            .unwrap();
        let id = crate::store::stable_id("test", "recreate-delete");
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id.clone(),
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "9999-01-01T00:00:00Z".into(),
            payload: None,
        };
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![entry], 1)
            .expect("remote-winning tombstone");
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        assert!(document_content(&peers.store_b, "recreate-delete").is_none());

        peers
            .store_b
            .upsert(&document("recreate-delete", "newer local version"), &[])
            .expect("re-create locally after conflict");
        assert_eq!(
            peers
                .store_b
                .reconcile("test", "demo", &[])
                .expect("delete the re-created local document"),
            1
        );
        assert!(document_content(&peers.store_b, "recreate-delete").is_none());

        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep the latest local tombstone");
        assert!(
            document_content(&peers.store_b, "recreate-delete").is_none(),
            "an older remote tombstone conflict must not restore content deleted later locally"
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let (tombstone, origin): (i64, String) = connection
            .query_row(
                "SELECT tombstone, origin_device FROM sync_journal
                 WHERE object_kind='document' AND object_id=?1 ORDER BY revision DESC LIMIT 1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(tombstone, 1);
        assert_eq!(origin, peers.device_b);
    }

    #[test]
    fn keep_local_after_acknowledged_edit_republishes_state_for_tombstone_peer() {
        let peers = paired_stores();
        let base = document("converge", "shared base");
        peers.store_a.upsert(&base, &[]).unwrap();
        legacy_exchange(
            &peers.store_a,
            &peers.device_a,
            &peers.device_b,
            &peers.store_b,
        );

        let mut local_edit = base.clone();
        local_edit.content = "kept local edit".into();
        peers.store_b.upsert(&local_edit, &[]).unwrap();
        let id = crate::store::stable_id("test", "converge");
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_journal SET changed_at='9999-01-01T00:00:00Z'
                 WHERE object_kind='document' AND object_id=?1",
                params![id],
            )
            .unwrap();
        let (b_to_a, b_up_to) = peers
            .store_b
            .sync_export_entries(&peers.device_a, 10)
            .unwrap();
        peers
            .store_a
            .sync_import_entries(&peers.device_b, b_to_a, b_up_to)
            .expect("peer receives the local edit");
        assert_eq!(
            document_content(&peers.store_a, "converge").as_deref(),
            Some("kept local edit")
        );
        peers
            .store_b
            .sync_acknowledge_peer(&peers.device_a, b_up_to)
            .expect("local edit acknowledged by peer");

        let (a_to_b, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let echoed_edit = a_to_b
            .into_iter()
            .filter(|entry| entry.object_id == id && entry.fingerprint != "deleted")
            .max_by_key(|entry| entry.journal_id)
            .expect("peer journaled the received edit");
        peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![echoed_edit.clone()],
                echoed_edit.journal_id,
            )
            .expect("receive peer's echo of local state");
        peers
            .store_b
            .sync_acknowledge_peer(&peers.device_a, echoed_edit.journal_id)
            .expect("peer echo acknowledged");
        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, b_up_to)
            .expect("peer acknowledges local edit");

        let tombstone = SyncEntry {
            journal_id: 3,
            object_kind: "document".into(),
            object_id: id.clone(),
            revision: 3,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: None,
        };
        {
            let mut connection = peers.store_a.sync_write_connection().lock().unwrap();
            let transaction = connection.transaction().unwrap();
            let mut fts_deletes = PendingChunkFtsDeletes::default();
            apply_incoming(&transaction, &tombstone, 2, &mut fts_deletes).unwrap();
            fts_deletes.flush(&transaction).unwrap();
            transaction.commit().unwrap();
        }
        let (a_tombstone, a_up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        assert_eq!(a_tombstone.len(), 1);
        assert!(a_tombstone[0].tombstone);
        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, a_tombstone, a_up_to)
            .expect("local edit wins over peer tombstone");
        assert_eq!(report.conflicts_recorded_local, 1);
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep local and republish it");

        let (reassertion, reassertion_up_to) = peers
            .store_b
            .sync_export_entries(&peers.device_a, 10)
            .unwrap();
        assert_eq!(reassertion.len(), 1);
        assert!(!reassertion[0].tombstone);
        peers
            .store_a
            .sync_import_entries(&peers.device_b, reassertion, reassertion_up_to)
            .expect("peer applies kept local edit");
        assert_eq!(
            document_content(&peers.store_a, "converge").as_deref(),
            Some("kept local edit")
        );
        assert_eq!(
            document_content(&peers.store_b, "converge").as_deref(),
            Some("kept local edit")
        );
    }

    #[test]
    fn out_of_order_bundles_apply_unseen_objects_and_keep_unproven_older_versions() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("first", "old first"), &[])
            .unwrap();
        let (old_entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let old_first = old_entries[0].clone();
        peers
            .store_a
            .upsert(&document("second", "second object"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("first", "new first"), &[])
            .unwrap();
        let (entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let second_object = entries
            .iter()
            .find(|entry| entry.object_id == crate::store::stable_id("test", "second"))
            .unwrap()
            .clone();
        let newest_first = entries
            .iter()
            .find(|entry| {
                entry.object_id == crate::store::stable_id("test", "first")
                    && entry.journal_id > old_first.journal_id
            })
            .unwrap()
            .clone();

        peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![newest_first.clone()],
                newest_first.journal_id,
            )
            .expect("later page arrives first");
        assert_eq!(
            document_content(&peers.store_b, "first").as_deref(),
            Some("new first")
        );
        peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![second_object.clone()],
                second_object.journal_id,
            )
            .expect("older page for unseen object still applies");
        assert_eq!(
            document_content(&peers.store_b, "second").as_deref(),
            Some("second object")
        );
        let replay = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![old_first], old_entries[0].journal_id)
            .expect("older same-object event is handled");
        // This device never received "old first", so it cannot tell a stale
        // event from a different value written at that ID: keep it aside.
        assert_eq!(replay.acknowledged, 0);
        assert_eq!(replay.quarantined_entries, 1);
        assert_eq!(peers.store_b.sync_list_quarantine(10).unwrap().len(), 1);
        assert_eq!(
            document_content(&peers.store_b, "first").as_deref(),
            Some("new first")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            newest_first.journal_id.max(second_object.journal_id)
        );
    }

    #[test]
    fn delayed_ack_retry_accepts_refreshed_payload_for_old_journal_id() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("delayed-ack", "version one"), &[])
            .unwrap();
        let (initial, initial_up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, initial.clone(), initial_up_to)
            .expect("first delivery");

        peers
            .store_a
            .upsert(&document("delayed-ack", "version two"), &[])
            .unwrap();
        let (current, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        assert!(current[0].journal_id > initial[0].journal_id);
        assert_eq!(
            current[0].payload.as_ref().unwrap()["content"],
            "version two"
        );
        let mut legacy_retry = initial[0].clone();
        legacy_retry.payload.clone_from(&current[0].payload);
        let replay = peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![legacy_retry], initial_up_to)
            .expect("same immutable journal ID with refreshed current payload");
        assert_eq!(replay.acknowledged, 1);
        assert_eq!(
            document_content(&peers.store_b, "delayed-ack").as_deref(),
            Some("version one")
        );

        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, initial_up_to)
            .expect("receive the delayed acknowledgement");
        let (next, next_up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        assert_eq!(next.len(), 1);
        assert!(next[0].journal_id > initial[0].journal_id);
        peers
            .store_b
            .sync_import_entries(&peers.device_a, next, next_up_to)
            .expect("apply the newer journal revision");
        assert_eq!(
            document_content(&peers.store_b, "delayed-ack").as_deref(),
            Some("version two")
        );
    }

    #[test]
    fn legacy_imported_watermark_fences_replays_before_cursor_migration() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("legacy-replay", "version one"), &[])
            .unwrap();
        let (initial, initial_up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let old_entry = initial[0].clone();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, initial, initial_up_to)
            .unwrap();
        peers
            .store_a
            .upsert(&document("legacy-replay", "version two"), &[])
            .unwrap();
        let (updates, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let latest = updates.last().unwrap().clone();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![latest.clone()], latest.journal_id)
            .unwrap();
        assert_eq!(
            document_content(&peers.store_b, "legacy-replay").as_deref(),
            Some("version two")
        );

        // Simulate an upgraded legacy store: its committed watermark remains,
        // while the new per-object receipt table has no prior rows.
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        connection
            .execute(
                "DELETE FROM sync_peer_objects WHERE peer_device=?1",
                [&peers.device_a],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE sync_watermarks SET imported_watermark=?2,legacy_imported_watermark=?2 WHERE peer_device=?1",
                params![peers.device_a, latest.journal_id],
            )
            .unwrap();
        drop(connection);

        let replay = peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![old_entry.clone()],
                old_entry.journal_id,
            )
            .expect("legacy replay is fenced by migrated watermark");
        assert_eq!(replay.acknowledged, 1);
        assert_eq!(
            document_content(&peers.store_b, "legacy-replay").as_deref(),
            Some("version two")
        );
    }

    #[test]
    fn tombstone_conflict_and_watermark_roll_back_with_failed_bundle() {
        let peers = paired_stores();
        peers
            .store_b
            .meta_set("tenant.max_documents", "10")
            .unwrap();
        peers
            .store_b
            .meta_set("tenant.storage_quota_bytes", "10000")
            .unwrap();
        peers
            .store_b
            .upsert(&document("transactional", "keep through rollback"), &[])
            .unwrap();
        let expected_bytes = "keep through rollback".len().to_string();
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some(expected_bytes.as_str())
        );
        peers
            .store_a
            .upsert(&document("remote-before-failure", "remote payload"), &[])
            .unwrap();
        let (remote_entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let remote_payload = remote_entries[0].clone();
        let id = crate::store::stable_id("test", "transactional");
        let tombstone = SyncEntry {
            journal_id: 2,
            object_kind: "document".into(),
            object_id: id,
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: None,
        };
        let invalid = SyncEntry {
            journal_id: 3,
            object_kind: "unsupported".into(),
            object_id: "bad".into(),
            revision: 1,
            origin_device: peers.device_a.clone(),
            fingerprint: "bad".into(),
            tombstone: false,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: Some(serde_json::json!({"id":"bad"})),
        };
        let revision_before = peers.store_b.corpus_revision().unwrap();
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, vec![tombstone, invalid, remote_payload], 3)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "transactional").as_deref(),
            Some("keep through rollback")
        );
        assert!(document_content(&peers.store_b, "remote-before-failure").is_none());
        assert_eq!(
            peers
                .store_b
                .meta_get("tenant.bytes_used")
                .unwrap()
                .as_deref(),
            Some(expected_bytes.as_str())
        );
        assert_eq!(peers.store_b.corpus_revision().unwrap(), revision_before);
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
        assert!(peers.store_b.sync_list_conflicts(10).unwrap().is_empty());
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let receipts: i64 = connection
            .query_row("SELECT count(*) FROM sync_peer_objects", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(receipts, 0, "failed bundle rolls back replay cursors too");
    }

    #[test]
    fn failed_accept_remote_tombstone_keeps_conflict_and_quota_accounting() {
        let peers = paired_stores();
        peers
            .store_b
            .meta_set("tenant.max_documents", "10")
            .unwrap();
        peers
            .store_b
            .meta_set("tenant.storage_quota_bytes", "10000")
            .unwrap();
        let doc = document("blocked-delete", "preserve on delete failure");
        peers
            .store_b
            .upsert(&doc, &[(doc.content.clone(), vec![1.0])])
            .unwrap();
        let id = crate::store::stable_id("test", "blocked-delete");
        let tombstone = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: id.clone(),
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2000-01-01T00:00:00Z".into(),
            payload: None,
        };
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![tombstone], 1)
            .expect("record local-winning conflict");
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        let bytes_before = peers.store_b.meta_get("tenant.bytes_used").unwrap();
        let corpus_before = peers.store_b.corpus_revision().unwrap();
        let journal_before = journal_count(&peers.store_b);
        peers
            .store_b
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_document_delete BEFORE DELETE ON documents
                 BEGIN SELECT RAISE(ABORT, 'delete blocked'); END;",
            )
            .unwrap();

        assert!(
            peers
                .store_b
                .sync_resolve_conflict(conflict.conflict_id, true)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "blocked-delete").as_deref(),
            Some("preserve on delete failure")
        );
        assert_eq!(
            peers.store_b.meta_get("tenant.bytes_used").unwrap(),
            bytes_before
        );
        assert_eq!(peers.store_b.corpus_revision().unwrap(), corpus_before);
        assert_eq!(journal_count(&peers.store_b), journal_before);
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_none()
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let chunks: i64 = connection
            .query_row(
                "SELECT count(*) FROM chunks WHERE document_id=?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(chunks, 1, "derived chunks roll back with the failed delete");
    }

    #[test]
    fn local_only_store_never_journals() {
        let directory = tempdir().expect("temp");
        let store = Store::open(&directory.path().join("s.sqlite3")).expect("open");
        assert!(
            store
                .upsert(&document("plain", "plain content"), &[])
                .expect("upsert")
        );
        assert_eq!(journal_count(&store), 0);
        assert!(store.sync_self_device().expect("self").is_none());
        let (entries, up_to) = store.sync_export_entries("any-peer", 10).expect("export");
        assert!(entries.is_empty());
        assert_eq!(up_to, 0);
    }

    #[test]
    fn imported_document_advances_corpus_revision() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("remote", "remote content"), &[])
            .unwrap();
        let before = peers.store_b.corpus_revision().unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert_eq!(
            document_content(&peers.store_b, "remote").as_deref(),
            Some("remote content")
        );
        assert!(
            peers.store_b.corpus_revision().unwrap() > before,
            "document import must invalidate cached corpus views"
        );
    }

    #[test]
    fn imported_memory_advances_memory_revision() {
        let peers = paired_stores();
        let memory = peers
            .store_a
            .remember(&memory_input("remote", "remote memory"))
            .unwrap();
        let before = peers.store_b.memory_revision().unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert_eq!(
            peers.store_b.memory(&memory.id).unwrap().unwrap().content,
            "remote memory"
        );
        assert!(
            peers.store_b.memory_revision().unwrap() > before,
            "memory import must invalidate cached memory views"
        );
    }

    #[test]
    fn imported_tombstones_advance_only_the_changed_revisions() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("remote", "remote document"), &[])
            .unwrap();
        let memory = peers
            .store_a
            .remember(&memory_input("remote memory", "remembered"))
            .unwrap();
        legacy_exchange(
            &peers.store_a,
            &peers.device_a,
            &peers.device_b,
            &peers.store_b,
        );
        let doc_id = crate::store::stable_id("test", "remote");
        let corpus_before = peers.store_b.corpus_revision().unwrap();
        let memory_before = peers.store_b.memory_revision().unwrap();
        let tombstone = |kind: &str, id: String, journal_id: i64| SyncEntry {
            journal_id,
            object_kind: kind.into(),
            object_id: id,
            revision: 2,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2026-01-01T00:00:00Z".into(),
            payload: None,
        };
        peers
            .store_b
            .sync_import_entries(&peers.device_a, vec![tombstone("document", doc_id, 3)], 3)
            .unwrap();
        assert!(document_content(&peers.store_b, "remote").is_none());
        assert!(peers.store_b.corpus_revision().unwrap() > corpus_before);
        assert_eq!(peers.store_b.memory_revision().unwrap(), memory_before);
        let corpus_after = peers.store_b.corpus_revision().unwrap();
        peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![tombstone("memory", memory.id.clone(), 4)],
                4,
            )
            .unwrap();
        assert!(peers.store_b.memory(&memory.id).unwrap().is_none());
        assert!(peers.store_b.memory_revision().unwrap() > memory_before);
        assert_eq!(peers.store_b.corpus_revision().unwrap(), corpus_after);
    }

    #[test]
    fn lagging_peer_receives_tombstone_without_payloadless_historical_create() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("created-then-deleted", "transient"), &[])
            .unwrap();
        assert_eq!(
            peers
                .store_a
                .reconcile("test", "demo", &[])
                .expect("delete source document"),
            1
        );

        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .expect("export a single latest state");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].tombstone);
        assert_eq!(entries[0].journal_id, up_to);
        assert!(entries[0].payload.is_none());
        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, entries, up_to)
            .expect("lagging peer imports deletion");
        assert_eq!(report.acknowledged, 1);
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            up_to
        );
        assert!(document_content(&peers.store_b, "created-then-deleted").is_none());
    }

    #[test]
    fn legacy_payloadless_create_does_not_block_later_tombstone_bundle() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("legacy-delete", "transient v1 content"), &[])
            .unwrap();
        let (initial, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        let mut legacy_create = initial[0].clone();
        legacy_create.payload = None;
        peers
            .store_a
            .reconcile("test", "demo", &[])
            .expect("delete source document");
        let (latest, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap();
        assert_eq!(latest.len(), 1);
        assert!(latest[0].tombstone);

        let old_report = peers
            .store_b
            .sync_import_entries(
                &peers.device_a,
                vec![legacy_create.clone()],
                legacy_create.journal_id,
            )
            .expect("legacy superseded create is safely acknowledged");
        assert_eq!(old_report.acknowledged, 1);
        assert!(document_content(&peers.store_b, "legacy-delete").is_none());
        let delete_report = peers
            .store_b
            .sync_import_entries(&peers.device_a, latest.clone(), up_to)
            .expect("later tombstone still imports");
        assert_eq!(delete_report.acknowledged, 1);
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            up_to
        );
        assert!(document_content(&peers.store_b, "legacy-delete").is_none());
    }

    #[test]
    fn export_selection_and_payload_use_one_read_snapshot() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("snapshot", "selected version"), &[])
            .unwrap();
        let id = crate::store::stable_id("test", "snapshot");
        let database = peers._guard_a.path().join("a.sqlite3");
        let mut connection = peers.store_a.sync_write_connection().lock().unwrap();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .unwrap();
        let (mut entries, up_to) =
            export_pending_entries(&transaction, &peers.device_b, 10).unwrap();
        assert_eq!(entries.len(), 1);

        // Simulate another Store/process deleting the row after journal
        // selection but before payload hydration.
        let external = rusqlite::Connection::open(database).unwrap();
        external
            .execute("DELETE FROM documents WHERE id=?1", params![id])
            .unwrap();
        hydrate_exported_payloads(&transaction, &mut entries).unwrap();
        transaction.commit().unwrap();

        assert_eq!(entries[0].journal_id, up_to);
        assert!(!entries[0].tombstone);
        assert_eq!(
            entries[0].payload.as_ref().unwrap()["content"],
            "selected version",
            "selection and hydration must observe the same SQLite snapshot"
        );
    }

    #[test]
    fn repeated_sync_acknowledgement_does_not_change_revisions() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("remote", "remote document"), &[])
            .unwrap();
        peers
            .store_a
            .remember(&memory_input("remote memory", "remembered"))
            .unwrap();
        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, entries.clone(), up_to)
            .unwrap();
        let revisions = (
            peers.store_b.corpus_revision().unwrap(),
            peers.store_b.memory_revision().unwrap(),
        );
        let report = peers
            .store_b
            .sync_import_entries(&peers.device_a, entries, up_to)
            .unwrap();
        assert_eq!(report.acknowledged, 2);
        assert_eq!(
            (
                peers.store_b.corpus_revision().unwrap(),
                peers.store_b.memory_revision().unwrap()
            ),
            revisions
        );
    }

    #[test]
    fn failed_bundle_rolls_back_revision_increments() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("first", "valid"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("second", "invalid"), &[])
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        entries[1]
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("content".into(), serde_json::Value::Null);
        let before = peers.store_b.corpus_revision().unwrap();
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );
        assert_eq!(peers.store_b.corpus_revision().unwrap(), before);
        assert!(document_content(&peers.store_b, "first").is_none());
    }

    #[test]
    fn accepting_saved_memory_conflict_advances_memory_revision() {
        let peers = paired_stores();
        let memory = peers
            .store_a
            .remember(&memory_input("remote", "remote memory"))
            .unwrap();
        let (mut entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let entry = entries.remove(0);
        {
            let connection = peers.store_b.sync_write_connection().lock().unwrap();
            connection.execute("INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,local_origin,remote_origin,resolution,payload_json,created_at) VALUES('memory',?1,1,1,'local','remote','pending',?2,'2026-01-01T00:00:00Z')", params![entry.object_id, entry.payload.unwrap().to_string()]).unwrap();
        }
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        let before = peers.store_b.memory_revision().unwrap();
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, true)
            .unwrap();
        assert_eq!(
            peers.store_b.memory(&memory.id).unwrap().unwrap().content,
            "remote memory"
        );
        assert!(peers.store_b.memory_revision().unwrap() > before);
    }

    #[test]
    fn accepting_saved_document_conflict_advances_corpus_revision() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("remote", "remote document"), &[])
            .unwrap();
        let (mut entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let entry = entries.remove(0);
        {
            let connection = peers.store_b.sync_write_connection().lock().unwrap();
            connection.execute("INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,local_origin,remote_origin,resolution,payload_json,created_at) VALUES('document',?1,1,1,'local','remote','pending',?2,'2026-01-01T00:00:00Z')", params![entry.object_id, entry.payload.unwrap().to_string()]).unwrap();
        }
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        let before = (
            peers.store_b.corpus_revision().unwrap(),
            peers.store_b.memory_revision().unwrap(),
        );
        peers
            .store_b
            .sync_resolve_conflict(conflict.conflict_id, true)
            .unwrap();
        assert_eq!(
            document_content(&peers.store_b, "remote").as_deref(),
            Some("remote document")
        );
        assert!(peers.store_b.corpus_revision().unwrap() > before.0);
        assert_eq!(peers.store_b.memory_revision().unwrap(), before.1);
    }

    #[test]
    fn absent_tombstone_does_not_advance_content_revisions() {
        let peers = paired_stores();
        let before = (
            peers.store_b.corpus_revision().unwrap(),
            peers.store_b.memory_revision().unwrap(),
        );
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: "absent".into(),
            revision: 1,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2026-01-01T00:00:00Z".into(),
            payload: None,
        };
        {
            let mut connection = peers.store_b.sync_write_connection().lock().unwrap();
            let transaction = connection.transaction().unwrap();
            let mut fts_deletes = PendingChunkFtsDeletes::default();
            apply_incoming(&transaction, &entry, 0, &mut fts_deletes).unwrap();
            fts_deletes.flush(&transaction).unwrap();
            transaction.commit().unwrap();
        }
        assert_eq!(
            (
                peers.store_b.corpus_revision().unwrap(),
                peers.store_b.memory_revision().unwrap(),
            ),
            before
        );
    }

    #[test]
    fn tombstone_with_non_deleted_fingerprint_is_rejected_before_import() {
        let peers = paired_stores();
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "document".into(),
            object_id: "invalid-tombstone".into(),
            revision: 1,
            origin_device: peers.device_a.clone(),
            fingerprint: "tampered".into(),
            tombstone: true,
            changed_at: "2026-01-01T00:00:00Z".into(),
            payload: None,
        };
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, vec![entry], 1)
                .is_err()
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let journal_rows: i64 = connection
            .query_row(
                "SELECT count(*) FROM sync_journal WHERE object_id='invalid-tombstone'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let peer_receipts: i64 = connection
            .query_row(
                "SELECT count(*) FROM sync_peer_objects WHERE peer_device=?1",
                params![peers.device_a],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(journal_rows, 0);
        assert_eq!(peer_receipts, 0);
    }

    #[test]
    fn colliding_kind_tombstone_invalidates_only_deleted_kind() {
        for kind in ["document", "memory"] {
            let peers = paired_stores();
            peers
                .store_b
                .upsert(&document("shared", "doc"), &[])
                .unwrap();
            let memory = peers
                .store_b
                .remember(&memory_input("memory", "body"))
                .unwrap();
            let id = crate::store::stable_id("test", "shared");
            {
                let connection = peers.store_b.sync_write_connection().lock().unwrap();
                connection
                    .execute(
                        "UPDATE memories SET id=?1 WHERE id=?2",
                        params![id, memory.id],
                    )
                    .unwrap();
            }
            let before = (
                peers.store_b.corpus_revision().unwrap(),
                peers.store_b.memory_revision().unwrap(),
            );
            let entry = SyncEntry {
                journal_id: 1,
                object_kind: kind.into(),
                object_id: id.clone(),
                revision: 1,
                origin_device: peers.device_a.clone(),
                fingerprint: "deleted".into(),
                tombstone: true,
                changed_at: "2026-01-01T00:00:00Z".into(),
                payload: None,
            };
            {
                let mut connection = peers.store_b.sync_write_connection().lock().unwrap();
                let transaction = connection.transaction().unwrap();
                let mut fts_deletes = PendingChunkFtsDeletes::default();
                apply_incoming(&transaction, &entry, 100, &mut fts_deletes).unwrap();
                fts_deletes.flush(&transaction).unwrap();
                transaction.commit().unwrap();
            }
            if kind == "document" {
                assert!(document_content(&peers.store_b, "shared").is_none());
                assert!(peers.store_b.memory(&id).unwrap().is_some());
                assert!(peers.store_b.corpus_revision().unwrap() > before.0);
                assert_eq!(peers.store_b.memory_revision().unwrap(), before.1);
            } else {
                assert!(document_content(&peers.store_b, "shared").is_some());
                assert!(peers.store_b.memory(&id).unwrap().is_none());
                assert_eq!(peers.store_b.corpus_revision().unwrap(), before.0);
                assert!(peers.store_b.memory_revision().unwrap() > before.1);
            }
        }
    }

    #[test]
    fn paired_stores_exchange_documents_and_memories_bidirectionally() {
        let peers = paired_stores();
        let device_a = peers.device_a.clone();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "shared evidence content"), &[])
                .expect("upsert")
        );
        let report = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(report.applied, 1);
        assert_eq!(
            document_content(&store_b, "doc-1").as_deref(),
            Some("shared evidence content")
        );

        // Reverse direction: a memory created on B flows back to A.
        store_b
            .remember(&memory_input("fact-1", "remembered fact"))
            .expect("remember on B");
        let report = exchange(&store_b, &device_a, &recovery, &store_a);
        assert_eq!(report.applied, 1);
        let connection = store_a.sync_write_connection().lock().expect("lock");
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM memories WHERE title='fact-1'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn repeat_exchange_is_idempotent() {
        let peers = paired_stores();
        let device_a = peers.device_a.clone();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "content"), &[])
                .expect("upsert")
        );
        let first = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(first.applied, 1);
        // The ack for A's journal rides the next bundle from B back to A.
        let back = exchange(&store_b, &device_a, &recovery, &store_a);
        assert_eq!(back.entries, 1, "B's own journal state travels to A");
        let second = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(second.applied, 0);
        assert_eq!(second.acknowledged, 0);
        assert_eq!(
            second.entries, 0,
            "watermark must suppress already-acked entries"
        );
    }

    #[test]
    fn restored_sender_ack_does_not_skip_undelivered_changes() {
        let peers = paired_stores();
        let backup = peers._guard_a.path().join("before.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        for name in ["old1", "old2", "old3"] {
            peers.store_a.upsert(&document(name, name), &[]).unwrap();
        }
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            3
        );

        let restored_path = peers._guard_a.path().join("restored.sqlite3");
        Store::restore(&restored_path, &backup, None).unwrap();
        let restored = Store::open(&restored_path).unwrap();
        for name in ["new1", "new2", "new3"] {
            restored.upsert(&document(name, name), &[]).unwrap();
        }
        exchange_limit(
            &restored,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
            1,
        );
        assert_eq!(
            document_content(&peers.store_b, "new1").as_deref(),
            Some("new1")
        );
        exchange(&peers.store_b, &peers.device_a, &peers.recovery, &restored);
        exchange(&restored, &peers.device_b, &peers.recovery, &peers.store_b);
        assert_eq!(
            document_content(&peers.store_b, "new2").as_deref(),
            Some("new2")
        );
        assert_eq!(
            document_content(&peers.store_b, "new3").as_deref(),
            Some("new3")
        );
    }

    #[test]
    fn restored_receiver_can_recover_a_previously_acknowledged_page() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("first", "one"), &[])
            .unwrap();
        let (first, first_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        // Sender retained an acknowledgement while the receiver was restored to before import.
        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, first_watermark)
            .unwrap();
        peers
            .store_a
            .upsert(&document("second", "two"), &[])
            .unwrap();
        let (second, next_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, second, next_watermark)
            .unwrap();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, first, first_watermark)
            .unwrap();
        assert_eq!(
            document_content(&peers.store_b, "first").as_deref(),
            Some("one")
        );
    }

    #[test]
    fn overlapping_bundle_applies_newer_entries() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("same", "first"), &[])
            .unwrap();
        let (first, first_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        peers
            .store_b
            .sync_import_entries(&peers.device_a, first, first_watermark)
            .unwrap();
        peers
            .store_a
            .upsert(&document("same", "second"), &[])
            .unwrap();
        let (overlapping, next_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        // Only the latest entry per object is exported, so the bundle holds
        // the newer entry alone and still advances past the first watermark.
        assert_eq!(overlapping.len(), 1);
        assert!(overlapping[0].journal_id > first_watermark);
        peers
            .store_b
            .sync_import_entries(&peers.device_a, overlapping, next_watermark)
            .unwrap();
        assert_eq!(
            document_content(&peers.store_b, "same").as_deref(),
            Some("second")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            next_watermark
        );
    }

    #[test]
    fn create_then_delete_before_first_export_is_deliverable() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("short-lived", "original"), &[])
            .unwrap();
        peers.store_a.reconcile("test", "demo", &[]).unwrap();
        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        assert!(
            entries
                .iter()
                .all(|entry| entry.tombstone || entry.payload.is_some())
        );
        assert_eq!(entries.len(), 1);
        assert!(entries[0].tombstone);
        peers
            .store_b
            .sync_import_entries(&peers.device_a, entries, up_to)
            .unwrap();
        assert!(document_content(&peers.store_b, "short-lived").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            up_to
        );
    }

    #[test]
    fn deleted_object_exports_only_its_tombstone_across_one_entry_pages() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("short-lived", "original"), &[])
            .unwrap();
        peers.store_a.reconcile("test", "demo", &[]).unwrap();
        // The superseded create is not exported: the lagging peer receives
        // only the latest state, here the tombstone.
        let (first, first_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].tombstone);
        assert!(first_watermark > 0);
        peers
            .store_b
            .sync_import_entries(&peers.device_a, first, first_watermark)
            .unwrap();
        peers
            .store_a
            .sync_acknowledge_peer(&peers.device_b, first_watermark)
            .unwrap();
        let (second, next_watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 1)
            .unwrap();
        assert!(second.is_empty());
        assert_eq!(next_watermark, first_watermark);
        assert!(document_content(&peers.store_b, "short-lived").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            first_watermark
        );
    }

    #[test]
    fn latest_live_entry_without_payload_fails_export() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("missing", "content"), &[])
            .unwrap();
        {
            let connection = peers.store_a.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "DELETE FROM documents WHERE id=?1",
                    [crate::store::stable_id("test", "missing")],
                )
                .unwrap();
        }
        assert!(
            peers
                .store_a
                .sync_export_entries(&peers.device_b, 500)
                .is_err()
        );
    }

    #[test]
    fn concurrent_edits_resolve_deterministically_and_preserve_the_loser() {
        let peers = paired_stores();
        let device_a = peers.device_a.clone();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "base content"), &[])
                .expect("upsert")
        );
        exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(
            document_content(&store_b, "doc-1").as_deref(),
            Some("base content")
        );

        // Both devices edit concurrently; B edits strictly later.
        assert!(
            store_a
                .upsert(&document("doc-1", "edit from A"), &[])
                .expect("upsert")
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            store_b
                .upsert(&document("doc-1", "edit from B"), &[])
                .expect("upsert")
        );

        // A imports B's edit: B is later, so remote wins on A.
        let report_a = exchange(&store_b, &device_a, &recovery, &store_a);
        assert_eq!(report_a.conflicts_resolved_remote, 1);
        assert_eq!(
            document_content(&store_a, "doc-1").as_deref(),
            Some("edit from B")
        );

        // B receives A's journal echo. Since A already applied B's winning
        // edit, the latest-state export is an exact fingerprint match rather
        // than a second conflict.
        let report_b = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(report_b.acknowledged, 1);
        assert_eq!(
            document_content(&store_b, "doc-1").as_deref(),
            Some("edit from B")
        );

        // Both stores converge on B's content, with the conflict reviewable.
        assert_eq!(
            document_content(&store_a, "doc-1"),
            document_content(&store_b, "doc-1")
        );
        let conflicts = store_b.sync_list_conflicts(10).expect("conflicts");
        assert!(conflicts.is_empty());
        let conflicts_a = store_a
            .sync_list_conflicts(10)
            .expect("remote winner conflict");
        assert_eq!(conflicts_a.len(), 1);
        assert_eq!(conflicts_a[0].resolution, "remote-wins-by-recency");
        assert!(conflicts_a[0].resolved_at.is_none());
        let local_snapshot: String = store_a
            .sync_write_connection()
            .lock()
            .unwrap()
            .query_row(
                "SELECT local_payload_json FROM sync_conflicts WHERE conflict_id=?1",
                params![conflicts_a[0].conflict_id],
                |row| row.get(0),
            )
            .expect("preserved losing local edit");
        let local_snapshot: Value = serde_json::from_str(&local_snapshot).unwrap();
        assert_eq!(local_snapshot["content"], "edit from A");
    }

    #[test]
    fn a_bundle_removes_the_fts_rows_of_every_document_it_replaces_or_deletes() {
        let peers = paired_stores();
        let count = 24;
        for index in 0..count {
            peers
                .store_a
                .upsert(
                    &document(&format!("d{index}"), &format!("body {index}")),
                    &[],
                )
                .expect("upsert");
        }
        legacy_exchange(
            &peers.store_a,
            &peers.device_a,
            &peers.device_b,
            &peers.store_b,
        );
        // B chunks the documents itself, in an order unrelated to A's
        // journal, so the bundle meets their chunk rowids out of order.
        for index in (0..count).map(|index| (index * 7) % count) {
            let doc = document(&format!("d{index}"), &format!("body {index}"));
            let chunks = (0..3)
                .map(|chunk| (format!("needle {index} {chunk}"), vec![1.0, 0.0]))
                .collect::<Vec<_>>();
            peers
                .store_b
                .upsert_preserving_project(&doc, &chunks)
                .expect("local chunks");
        }
        // A extra document whose chunks the bundle must keep.
        let kept = document("kept", "kept body");
        peers
            .store_b
            .upsert(&kept, &[("needle kept".into(), vec![1.0, 0.0])])
            .expect("kept");
        for index in 0..count {
            if index % 3 == 0 {
                continue;
            }
            peers
                .store_a
                .upsert(
                    &document(&format!("d{index}"), &format!("body {index} v2")),
                    &[],
                )
                .expect("update");
        }
        peers
            .store_a
            .reconcile(
                "test",
                "demo",
                &(0..count)
                    .filter(|index| index % 3 != 0 || *index == 0)
                    .map(|index| format!("d{index}"))
                    .collect::<Vec<_>>(),
            )
            .expect("delete some");
        let report = legacy_exchange(
            &peers.store_a,
            &peers.device_a,
            &peers.device_b,
            &peers.store_b,
        );
        assert_eq!(report.applied + report.tombstones_applied, 23);
        let connection = peers
            .store_b
            .sync_write_connection()
            .lock()
            .expect("writer");
        let (chunks, fts, aligned): (i64, i64, i64) = connection
            .query_row(
                "SELECT (SELECT count(*) FROM chunks),(SELECT count(*) FROM chunks_fts),
                        (SELECT count(*) FROM chunks_fts f JOIN chunks c
                           ON c.rowid=f.rowid AND c.id=f.chunk_id)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("counts");
        // d0 is untouched (3 chunks) and so is the extra document.
        assert_eq!((chunks, fts, aligned), (4, 4, 4));
    }

    #[test]
    fn tombstones_propagate_and_delete_canonical_rows() {
        let peers = paired_stores();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "to be deleted"), &[])
                .expect("upsert")
        );
        assert!(
            store_a
                .upsert(&document("doc-keep", "stays"), &[])
                .expect("upsert")
        );
        exchange(&store_a, &device_b, &recovery, &store_b);
        assert!(document_content(&store_b, "doc-1").is_some());

        // Reconciliation sees only doc-keep, so doc-1 is deleted as stale.
        store_a
            .reconcile("test", "demo", &["doc-keep".to_string()])
            .expect("reconcile");
        let report = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(report.tombstones_applied, 1);
        assert!(document_content(&store_b, "doc-1").is_none());
        assert!(document_content(&store_b, "doc-keep").is_some());
    }

    #[test]
    fn the_same_file_indexed_on_two_devices_stays_searchable_without_a_conflict() {
        let peers = paired_stores();
        // Both devices index their own copy of one folder. Only the file time
        // and the time of the scan differ.
        let copy = |date: &str| {
            let mut copy = document("notes.py", "def shared_evidence(): pass");
            copy.updated_at = date.parse().expect("date");
            copy.metadata = serde_json::json!({"code": {"observed_at": date}});
            copy
        };
        let chunks = vec![("shared evidence".to_string(), vec![1.0, 0.0])];
        for (store, date) in [
            (&peers.store_b, "2026-01-01T00:00:00Z"),
            (&peers.store_a, "2026-02-01T00:00:00Z"),
        ] {
            store.upsert(&copy(date), &chunks).expect("index");
        }

        for _ in 0..2 {
            exchange(
                &peers.store_a,
                &peers.device_b,
                &peers.recovery,
                &peers.store_b,
            );
            exchange(
                &peers.store_b,
                &peers.device_a,
                &peers.recovery,
                &peers.store_a,
            );
        }

        for store in [&peers.store_a, &peers.store_b] {
            let found = store
                .lexical_ids("evidence", Some("demo"), Some("test"), 10)
                .expect("search");
            assert_eq!(found.len(), 1, "the document stays searchable");
            assert_eq!(
                open_conflict_count(store),
                0,
                "there is nothing to choose between"
            );
            store.integrity_check().expect("index");
        }
        let updated_at = |store: &Store| -> String {
            let connection = store.sync_write_connection().lock().expect("lock");
            connection
                .query_row("SELECT updated_at FROM documents", [], |row| row.get(0))
                .expect("date")
        };
        assert_eq!(updated_at(&peers.store_a), updated_at(&peers.store_b));
    }

    #[test]
    fn a_source_sync_keeps_documents_only_the_paired_device_has() {
        let peers = paired_stores();
        // Both devices call a source "test", but read different folders.
        let chunks = vec![("needle".to_string(), vec![1.0, 0.0])];
        for (store, name) in [(&peers.store_a, "on-a"), (&peers.store_b, "on-b")] {
            store.upsert(&document(name, name), &chunks).expect("index");
        }
        let both_ways = || {
            exchange(
                &peers.store_b,
                &peers.device_a,
                &peers.recovery,
                &peers.store_a,
            );
            exchange(
                &peers.store_a,
                &peers.device_b,
                &peers.recovery,
                &peers.store_b,
            );
        };
        both_ways();

        let outcome = peers
            .store_a
            .reconcile_snapshot("test", "demo", &["on-a".into()], false)
            .expect("source sync on A");
        assert_eq!(outcome.deleted, 0);
        both_ways();
        assert_eq!(
            document_content(&peers.store_b, "on-b").as_deref(),
            Some("on-b"),
            "B still has the file, so its index must too"
        );
        assert_eq!(peers.store_b.stats().unwrap().chunks, 1);

        // A file this device indexed itself is still removed everywhere.
        let outcome = peers
            .store_a
            .reconcile_snapshot("test", "demo", &["other".into()], false)
            .expect("source sync on A");
        assert_eq!(outcome.deleted, 1);
        both_ways();
        assert_eq!(document_content(&peers.store_b, "on-a"), None);

        // Only what this device indexed can make its source look emptied.
        let outcome = peers
            .store_a
            .reconcile_snapshot("test", "demo", &[], false)
            .expect("empty source on A");
        assert_eq!((outcome.deleted, outcome.kept), (0, 0));
        // B deleting its own file removes the copy here.
        peers
            .store_b
            .reconcile_snapshot("test", "demo", &["other".into()], false)
            .expect("source sync on B");
        both_ways();
        assert_eq!(document_content(&peers.store_a, "on-b"), None);
    }

    #[test]
    fn preembedded_import_rebuilds_chunks_after_peer_sync() {
        let peers = paired_stores();
        let document = document("shared", "shared evidence");
        let chunks = vec![(document.content.clone(), vec![1.0, 0.0])];
        peers.store_a.upsert(&document, &chunks).unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert_eq!(peers.store_b.stats().unwrap().chunks, 0);
        assert!(
            peers
                .store_b
                .lexical_ids("evidence", Some("demo"), Some("test"), 10)
                .unwrap()
                .is_empty()
        );
        assert!(!peers.store_b.upsert(&document, &[]).unwrap());
        let mut other_project = document.clone();
        other_project.project = "other".into();
        assert!(
            peers
                .store_b
                .upsert_preserving_project(&other_project, &chunks)
                .is_err()
        );
        assert_eq!(peers.store_b.stats().unwrap().chunks, 0);
        assert!(
            peers
                .store_b
                .upsert_preserving_project(&document, &chunks)
                .unwrap()
        );
        let found = peers
            .store_b
            .all_chunks(Some("demo"), Some("test"))
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content, "shared evidence");
        assert_eq!(
            peers
                .store_b
                .lexical_ids("evidence", Some("demo"), Some("test"), 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            !peers
                .store_b
                .upsert_preserving_project(&document, &chunks)
                .unwrap()
        );
    }

    #[test]
    fn tampered_bundle_is_rejected() {
        let peers = paired_stores();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "content"), &[])
                .expect("upsert")
        );
        let registry = device_identity::load(&store_a)
            .expect("load")
            .expect("registry");
        let (entries, up_to) = store_a
            .sync_export_entries(&peers.device_b, 500)
            .expect("export");
        let payload = serde_json::json!({ "entries": entries, "up_to_journal_id": up_to });
        let bundle_bytes = device_identity::seal_sync_bundle(
            &store_a,
            &registry,
            &recovery,
            &peers.device_b,
            payload.to_string().as_bytes(),
        )
        .expect("seal");
        let mut value: Value = serde_json::from_slice(&bundle_bytes).expect("json");
        value
            .as_object_mut()
            .expect("object")
            .insert("signature".into(), Value::String("QUFB".into()));
        let tampered = serde_json::to_vec(&value).expect("reserialize");
        let target_registry = device_identity::load(&store_b)
            .expect("load")
            .expect("registry");
        assert!(
            device_identity::open_sync_bundle(&store_b, &target_registry, &recovery, &tampered)
                .is_err(),
            "tampered bundle must not open"
        );
    }

    #[test]
    fn remote_document_update_refreshes_derived_projections() {
        let peers = paired_stores();
        let mut old = document("repo:src/demo.rs", "pub fn old_symbol() {}\n");
        old.source = "code".into();
        old.metadata = serde_json::json!({"code":{"repository_id":"repo","revision":"old"},"links":["old-target"]});
        peers
            .store_b
            .upsert(&old, &[(old.content.clone(), vec![1.0])])
            .unwrap();
        let filters = crate::code_intelligence::CodeSymbolFilters::default();
        assert_eq!(
            peers
                .store_b
                .search_code_symbols("old_symbol", Some("demo"), Some("code"), &filters, &[], 10)
                .unwrap()
                .len(),
            1
        );
        let mut updated = old.clone();
        updated.content = "pub fn new_symbol() {}\n".into();
        updated.metadata = serde_json::json!({"code":{"repository_id":"repo","revision":"new"},"links":["new-target"]});
        peers
            .store_a
            .upsert(&updated, &[(updated.content.clone(), vec![1.0])])
            .unwrap();
        peers
            .store_a
            .sync_write_connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE sync_journal SET changed_at='9999-01-01T00:00:00+00:00'",
                [],
            )
            .unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert!(
            peers
                .store_b
                .search_code_symbols("old_symbol", Some("demo"), Some("code"), &filters, &[], 10)
                .unwrap()
                .is_empty()
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let targets = connection
            .prepare("SELECT target FROM document_links ORDER BY target")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        drop(connection);
        assert_eq!(targets, vec!["new-target"]);
        assert!(
            peers
                .store_b
                .upsert(&updated, &[(updated.content.clone(), vec![1.0])])
                .unwrap()
        );
        assert_eq!(
            peers
                .store_b
                .search_code_symbols("new_symbol", Some("demo"), Some("code"), &filters, &[], 10)
                .unwrap()
                .len(),
            1
        );
    }

    fn check_invalid_metadata_rejected(matching_fingerprint: bool) {
        for invalid in [
            None,
            Some(serde_json::json!(null)),
            Some(serde_json::json!("{")),
        ] {
            let peers = paired_stores();
            peers
                .store_a
                .upsert(&document("prefix", "prefix"), &[])
                .unwrap();
            peers
                .store_a
                .upsert(&document("same", "remote"), &[])
                .unwrap();
            peers
                .store_b
                .upsert(&document("same", "local"), &[])
                .unwrap();
            let (mut entries, watermark) = peers
                .store_a
                .sync_export_entries(&peers.device_b, 500)
                .unwrap();
            let entry = &mut entries[1];
            if matching_fingerprint {
                let conn = peers.store_b.sync_write_connection().lock().unwrap();
                entry.fingerprint = conn.query_row(
                        "SELECT fingerprint FROM sync_journal WHERE object_id=?1 ORDER BY revision DESC LIMIT 1",
                        [&entry.object_id], |row| row.get(0)
                    ).unwrap();
            } else {
                entry.changed_at = "0001-01-01T00:00:00+00:00".into();
            }
            let payload = entry.payload.as_mut().unwrap().as_object_mut().unwrap();
            match invalid {
                Some(value) => {
                    payload.insert("metadata_json".into(), value);
                }
                None => {
                    payload.remove("metadata_json");
                }
            }
            let revisions = (
                peers.store_b.corpus_revision().unwrap(),
                peers.store_b.memory_revision().unwrap(),
            );
            assert!(
                peers
                    .store_b
                    .sync_import_entries(&peers.device_a, entries, watermark)
                    .is_err(),
                "invalid metadata must reject both matching-fingerprint and local-wins paths"
            );
            assert_eq!(
                (
                    peers.store_b.corpus_revision().unwrap(),
                    peers.store_b.memory_revision().unwrap()
                ),
                revisions,
                "invalid metadata must prevent the earlier document and its revision from applying"
            );
            assert_eq!(
                peers
                    .store_b
                    .sync_imported_watermark(&peers.device_a)
                    .unwrap(),
                0
            );
            assert!(peers.store_b.sync_list_conflicts(10).unwrap().is_empty());
            assert!(document_content(&peers.store_b, "prefix").is_none());
            assert_eq!(
                document_content(&peers.store_b, "same").as_deref(),
                Some("local")
            );
        }
    }

    #[test]
    fn invalid_metadata_rejected_before_matching_fingerprint_ack() {
        check_invalid_metadata_rejected(true);
    }

    #[test]
    fn invalid_metadata_rejected_before_local_wins_conflict() {
        check_invalid_metadata_rejected(false);
    }

    #[test]
    fn malformed_saved_document_conflict_cannot_be_accepted() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("same", "remote"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("same", "local"), &[])
            .unwrap();
        let (mut entries, _) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        let entry = entries.remove(0);
        let mut payload = entry.payload.unwrap();
        payload["metadata_json"] = serde_json::json!("{");
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        connection.execute(
            "INSERT INTO sync_conflicts(object_kind,object_id,local_revision,remote_revision,local_origin,remote_origin,resolution,payload_json,created_at) VALUES('document',?1,1,1,'local','remote','pending',?2,'2026-01-01T00:00:00Z')",
            params![entry.object_id, payload.to_string()],
        ).unwrap();
        drop(connection);
        let conflict = peers.store_b.sync_list_conflicts(10).unwrap().remove(0);
        assert!(
            peers
                .store_b
                .sync_resolve_conflict(conflict.conflict_id, true)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "same").as_deref(),
            Some("local")
        );
        assert!(
            peers.store_b.sync_list_conflicts(10).unwrap()[0]
                .resolved_at
                .is_none()
        );
    }

    #[test]
    fn invalid_remote_metadata_preserves_document_and_projections() {
        let peers = paired_stores();
        let mut old = document("repo:src/demo.rs", "pub fn old_symbol() {}\n");
        old.source = "code".into();
        old.metadata = serde_json::json!({"code":{"repository_id":"repo","revision":"old"},"links":["old-target"]});
        peers
            .store_b
            .upsert(&old, &[(old.content.clone(), vec![1.0])])
            .unwrap();
        let mut updated = old.clone();
        updated.content = "pub fn new_symbol() {}\n".into();
        peers
            .store_a
            .upsert(&updated, &[(updated.content.clone(), vec![1.0])])
            .unwrap();
        let (mut entries, watermark) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        entries[0].changed_at = "9999-01-01T00:00:00+00:00".into();
        entries[0].payload.as_mut().unwrap()["metadata_json"] = serde_json::json!("{");
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, watermark)
                .is_err()
        );
        let connection = peers.store_b.sync_write_connection().lock().unwrap();
        let content: String = connection
            .query_row("SELECT content FROM documents", [], |row| row.get(0))
            .unwrap();
        let link: String = connection
            .query_row("SELECT target FROM document_links", [], |row| row.get(0))
            .unwrap();
        drop(connection);
        assert_eq!(content, old.content);
        assert_eq!(link, "old-target");
        let filters = crate::code_intelligence::CodeSymbolFilters::default();
        assert_eq!(
            peers
                .store_b
                .search_code_symbols("old_symbol", Some("demo"), Some("code"), &filters, &[], 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn bundle_for_another_device_is_rejected() {
        let peers = paired_stores();
        let PeerStores {
            store_a, recovery, ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "content"), &[])
                .expect("upsert")
        );
        let registry = device_identity::load(&store_a)
            .expect("load")
            .expect("registry");
        let (entries, up_to) = store_a
            .sync_export_entries(&peers.device_b, 500)
            .expect("export");
        let payload = serde_json::json!({ "entries": entries, "up_to_journal_id": up_to });
        let bundle_bytes = device_identity::seal_sync_bundle(
            &store_a,
            &registry,
            &recovery,
            &peers.device_b,
            payload.to_string().as_bytes(),
        )
        .expect("seal");
        // Opening B's bundle on A (the sender) must fail: A is not the target.
        assert!(
            device_identity::open_sync_bundle(&store_a, &registry, &recovery, &bundle_bytes)
                .is_err(),
            "bundle must stay sealed to its target device"
        );
    }

    fn high_water(store: &Store) -> i64 {
        let mut connection = store.sync_write_connection().lock().expect("lock");
        let transaction = connection.transaction().expect("transaction");
        journal_high_water(&transaction).expect("high water")
    }

    #[test]
    fn a_header_only_ack_compacts_without_waiting_for_an_import() {
        let peers = paired_stores();
        let store = &peers.store_a;
        assert!(
            store
                .upsert(&document("doc-1", "one"), &[])
                .expect("upsert")
        );
        assert!(
            store
                .upsert(&document("doc-1", "two"), &[])
                .expect("upsert")
        );
        assert_eq!(journal_count(store), 2);
        store
            .sync_acknowledge_peer(&peers.device_b, high_water(store))
            .expect("ack");
        assert_eq!(
            journal_count(store),
            1,
            "the acknowledged, superseded entry goes as soon as the ack lands"
        );
    }

    #[test]
    fn incremental_compaction_removes_everything_a_full_rescan_would() {
        let peers = paired_stores();
        let store = &peers.store_a;
        let write = |id: &str, content: &str| {
            assert!(store.upsert(&document(id, content), &[]).expect("upsert"));
        };
        let ack = |through: i64| {
            store
                .sync_acknowledge_peer(&peers.device_b, through)
                .expect("ack");
        };
        for round in 0..2 {
            for id in ["a", "b", "c"] {
                write(id, &format!("{id} {round}"));
            }
        }
        // First pass: no previous compaction, so a full scan.
        ack(high_water(store));
        assert_eq!(journal_count(store), 3);
        // Superseding writes to compacted objects and to new ones, acked in
        // two steps so one pass starts below entries the next must handle.
        write("a", "a 2");
        write("d", "d 0");
        write("a", "a 3");
        let middle = high_water(store);
        write("b", "b 2");
        write("d", "d 1");
        ack(middle);
        // Gone: a's two older entries, b's first (superseded above the ack)
        // and d's first. Left: c, a's latest, b's and d's unacked latest.
        assert_eq!(journal_count(store), 4);
        write("c", "c 2");
        write("a", "a 4");
        ack(high_water(store));
        assert_eq!(journal_count(store), 4, "one entry per object remains");
        assert_eq!(
            store.sync_compact().expect("full rescan"),
            0,
            "the incremental passes left nothing a full rescan removes"
        );
    }

    #[test]
    fn compaction_keeps_latest_and_unacked_entries() {
        let peers = paired_stores();
        let device_a = peers.device_a.clone();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "version one"), &[])
                .expect("upsert")
        );
        assert!(
            store_a
                .upsert(&document("doc-1", "version two"), &[])
                .expect("upsert")
        );
        assert!(
            store_a
                .upsert(&document("doc-2", "other document"), &[])
                .expect("upsert")
        );
        assert_eq!(journal_count(&store_a), 3);

        // Before any ack nothing is removable.
        assert_eq!(store_a.sync_compact().expect("compact"), 0);

        // Deliver to B; the return trip carries B's ack for A's journal.
        exchange(&store_a, &device_b, &recovery, &store_b);
        exchange(&store_b, &device_a, &recovery, &store_a);
        // The ack rides the import transaction, so import-time compaction has
        // already dropped the superseded, fully-acked entry.
        assert_eq!(journal_count(&store_a), 2);
        let removed = store_a.sync_compact().expect("compact");
        assert_eq!(removed, 0, "compaction is idempotent once the ack landed");
        assert_eq!(
            journal_count(&store_a),
            2,
            "latest revision per object stays"
        );

        // The surviving state still syncs correctly: B is already current.
        let report = exchange(&store_a, &device_b, &recovery, &store_b);
        assert_eq!(report.entries, 0);
        assert_eq!(
            document_content(&store_b, "doc-1").as_deref(),
            Some("version two")
        );
    }

    /// Backdate every journal entry of `source_id` by `days`.
    fn backdate_journal(store: &Store, source_id: &str, days: i64) {
        let connection = store.sync_write_connection().lock().expect("lock");
        connection
            .execute(
                "UPDATE sync_journal SET changed_at=?2 WHERE object_id=?1",
                params![
                    crate::store::stable_id("test", source_id),
                    (Utc::now() - chrono::Duration::days(days)).to_rfc3339()
                ],
            )
            .expect("backdate");
    }

    /// Make the next journaled write run the retention check.
    fn retention_check_due(store: &Store) {
        let connection = store.sync_write_connection().lock().expect("lock");
        connection
            .execute(
                "DELETE FROM meta WHERE key=?1",
                params![SYNC_RETENTION_CHECKED_META],
            )
            .expect("clear retention check");
    }

    fn journal_revisions(store: &Store, source_id: &str) -> Vec<i64> {
        let connection = store.sync_write_connection().lock().expect("lock");
        let mut statement = connection
            .prepare("SELECT revision FROM sync_journal WHERE object_id=?1 ORDER BY revision")
            .expect("prepare");
        statement
            .query_map(params![crate::store::stable_id("test", source_id)], |row| {
                row.get(0)
            })
            .expect("query")
            .collect::<rusqlite::Result<Vec<i64>>>()
            .expect("revisions")
    }

    fn compaction_point(store: &Store) -> Option<i64> {
        let mut connection = store.sync_write_connection().lock().expect("lock");
        let transaction = connection.transaction().expect("transaction");
        sync_meta_i64(&transaction, SYNC_COMPACTED_THROUGH_META).expect("meta")
    }

    #[test]
    fn journal_without_peers_keeps_thirty_days_of_history() {
        let peers = paired_stores();
        let store = &peers.store_a;
        for content in ["one", "two", "three"] {
            store.upsert(&document("old", content), &[]).unwrap();
        }
        store.upsert(&document("recent", "one"), &[]).unwrap();
        store.upsert(&document("recent", "two"), &[]).unwrap();
        store.upsert(&document("deleted", "gone"), &[]).unwrap();
        backdate_journal(store, "old", 45);
        backdate_journal(store, "deleted", 45);
        // Inside the window, if only just.
        backdate_journal(store, "recent", SYNC_JOURNAL_RETENTION_DAYS - 1);
        assert_eq!(journal_count(store), 6);
        assert!(
            store.sync_status().unwrap()["peers"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // The check runs from a journaled write once it is due.
        retention_check_due(store);
        store.upsert(&document("fresh", "one"), &[]).unwrap();
        assert_eq!(
            journal_revisions(store, "old"),
            vec![3],
            "latest entry stays"
        );
        assert_eq!(journal_revisions(store, "recent"), vec![1, 2]);
        assert_eq!(journal_revisions(store, "deleted"), vec![1]);
        assert_eq!(journal_count(store), 5);
        let point = compaction_point(store).expect("compaction point recorded");
        assert_eq!(
            point,
            local_high_water(store) - 4,
            "the boundary is the last entry before the first inside the window"
        );

        // Within the check interval later writes do not rescan.
        backdate_journal(store, "recent", 45);
        store.upsert(&document("fresh", "two"), &[]).unwrap();
        assert_eq!(journal_revisions(store, "recent"), vec![1, 2]);
        // The explicit command applies the same window.
        assert_eq!(store.sync_compact().unwrap(), 1);
        assert_eq!(journal_revisions(store, "recent"), vec![2]);
        assert_eq!(journal_revisions(store, "fresh"), vec![1, 2]);
        // A deleted object keeps its tombstone so a later peer learns of it.
        store
            .reconcile(
                "test",
                "demo",
                &["old".into(), "recent".into(), "fresh".into()],
            )
            .unwrap();
        backdate_journal(store, "deleted", 45);
        assert_eq!(store.sync_compact_at(Utc::now()).unwrap(), 1);
        assert_eq!(journal_revisions(store, "deleted"), vec![2]);
    }

    #[test]
    fn peer_paired_after_retention_compaction_receives_a_snapshot() {
        let peers = paired_stores();
        let PeerStores {
            store_a,
            store_b,
            device_a,
            device_b,
            recovery,
            ..
        } = &peers;
        for content in ["one", "two", "three"] {
            store_a.upsert(&document("doc", content), &[]).unwrap();
        }
        store_a.upsert(&document("other", "kept"), &[]).unwrap();
        store_a
            .upsert(&document("gone", "deleted later"), &[])
            .unwrap();
        store_a
            .reconcile("test", "demo", &["doc".into(), "other".into()])
            .unwrap();
        store_a
            .remember(&memory_input("note", "remembered"))
            .unwrap();
        for source_id in ["doc", "other", "gone"] {
            backdate_journal(store_a, source_id, 60);
        }
        {
            let connection = store_a.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "UPDATE sync_journal SET changed_at=?1 WHERE object_kind='memory'",
                    params![(Utc::now() - chrono::Duration::days(60)).to_rfc3339()],
                )
                .unwrap();
        }
        assert!(store_a.sync_compact().unwrap() >= 3);
        assert_eq!(journal_revisions(store_a, "doc"), vec![3]);
        assert_eq!(journal_revisions(store_a, "gone"), vec![2]);
        let point = compaction_point(store_a).expect("compaction point");
        assert_eq!(point, local_high_water(store_a));

        // B has no cursor, far below the compaction point: it gets every
        // object's current state and the tombstone, not the history.
        let export = store_a.sync_export_bundle(device_b, 500).unwrap();
        assert_eq!(export.entries.len(), 4);
        assert!(export.entries.iter().all(|entry| entry.journal_id <= point));
        let report = exchange(store_a, device_b, recovery, store_b);
        assert_eq!(report.entries, 4);
        assert!(!report.needs_resync && !report.quarantined);
        assert_eq!(document_content(store_b, "doc").as_deref(), Some("three"));
        assert_eq!(document_content(store_b, "other").as_deref(), Some("kept"));
        assert_eq!(document_content(store_b, "gone"), None);
        assert_eq!(
            store_b.memory_stats().unwrap().active,
            1,
            "memories travel in the snapshot too"
        );

        // Paired, both directions converge as usual from here.
        exchange(store_b, device_a, recovery, store_a);
        assert_eq!(
            acked_watermark(store_a, device_b),
            local_high_water(store_a)
        );
        store_b.upsert(&document("doc", "from b"), &[]).unwrap();
        exchange(store_b, device_a, recovery, store_a);
        assert_eq!(document_content(store_a, "doc").as_deref(), Some("from b"));
        store_a.upsert(&document("other", "from a"), &[]).unwrap();
        let report = exchange(store_a, device_b, recovery, store_b);
        assert_eq!(report.applied, 1);
        assert_eq!(
            document_content(store_b, "other").as_deref(),
            Some("from a")
        );
        assert_eq!(document_content(store_b, "doc").as_deref(), Some("from b"));
    }

    #[test]
    fn retention_never_drops_entries_a_registered_peer_has_not_acknowledged() {
        let peers = paired_stores();
        let PeerStores {
            store_a,
            store_b,
            device_a,
            device_b,
            recovery,
            ..
        } = &peers;
        store_a.upsert(&document("doc", "one"), &[]).unwrap();
        exchange(store_a, device_b, recovery, store_b);
        exchange(store_b, device_a, recovery, store_a);
        let acked = acked_watermark(store_a, device_b);
        // Unacknowledged history, all of it far outside the window.
        store_a.upsert(&document("doc", "two"), &[]).unwrap();
        store_a.upsert(&document("doc", "three"), &[]).unwrap();
        backdate_journal(store_a, "doc", 90);
        retention_check_due(store_a);
        store_a.upsert(&document("other", "one"), &[]).unwrap();
        // Only the acknowledged revision superseded since the ack goes.
        assert_eq!(store_a.sync_compact().unwrap(), 1);
        assert_eq!(
            journal_revisions(store_a, "doc"),
            vec![2, 3],
            "only the acknowledged, superseded revision went"
        );
        assert_eq!(compaction_point(store_a), Some(acked));
        let report = exchange(store_a, device_b, recovery, store_b);
        assert_eq!(report.entries, 2);
        assert_eq!(document_content(store_b, "doc").as_deref(), Some("three"));
    }

    #[test]
    fn partial_bundle_application_is_atomic() {
        let peers = paired_stores();
        let device_b = peers.device_b.clone();
        let PeerStores {
            store_a,
            store_b,
            recovery,
            ..
        } = peers;
        assert!(
            store_a
                .upsert(&document("doc-1", "first"), &[])
                .expect("upsert")
        );
        assert!(
            store_a
                .upsert(&document("doc-2", "second"), &[])
                .expect("upsert")
        );
        let registry = device_identity::load(&store_a)
            .expect("load")
            .expect("registry");
        let (mut entries, up_to) = store_a.sync_export_entries(&device_b, 500).expect("export");
        // Corrupt the second entry's kind so application fails after the first
        // entry has begun applying inside the transaction.
        entries[1].object_kind = "unsupported".into();
        let payload = serde_json::json!({ "entries": entries, "up_to_journal_id": up_to });
        let bundle = device_identity::seal_sync_bundle(
            &store_a,
            &registry,
            &recovery,
            &device_b,
            payload.to_string().as_bytes(),
        )
        .expect("seal");
        let target_registry = device_identity::load(&store_b)
            .expect("load")
            .expect("registry");
        let (header, payload_bytes) =
            device_identity::open_sync_bundle(&store_b, &target_registry, &recovery, &bundle)
                .expect("open");
        let sender = header
            .get("sender_device")
            .and_then(Value::as_str)
            .expect("sender")
            .to_string();
        let payload: Value = serde_json::from_slice(&payload_bytes).expect("payload");
        let entries: Vec<SyncEntry> =
            serde_json::from_value(payload.get("entries").cloned().expect("entries"))
                .expect("entries");
        let up_to = payload
            .get("up_to_journal_id")
            .and_then(Value::as_i64)
            .expect("wm");
        assert!(
            store_b
                .sync_import_entries(&sender, entries, up_to)
                .is_err()
        );
        // Nothing applied, nothing acknowledged: a partial transfer never
        // becomes a revision authority.
        assert!(document_content(&store_b, "doc-1").is_none());
        assert!(document_content(&store_b, "doc-2").is_none());
        assert_eq!(journal_count(&store_b), 0);
        let status = store_b.sync_status().expect("status");
        assert_eq!(
            status.get("peers").and_then(Value::as_array).map(Vec::len),
            Some(0)
        );
    }

    #[test]
    fn corrupt_journal_row_cannot_be_treated_as_absent_during_import() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("new", "first remote"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("same", "remote"), &[])
            .unwrap();
        peers
            .store_b
            .upsert(&document("same", "local"), &[])
            .unwrap();
        let (entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        {
            let connection = peers.store_b.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "UPDATE sync_journal SET revision='invalid' WHERE object_id=?1",
                    [crate::store::stable_id("test", "same")],
                )
                .unwrap();
        }
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_b, "same").as_deref(),
            Some("local")
        );
        assert!(document_content(&peers.store_b, "new").is_none());
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
    }

    #[test]
    fn corrupt_latest_revision_blocks_local_update() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("same", "original"), &[])
            .unwrap();
        {
            let connection = peers.store_a.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "UPDATE sync_journal SET revision='invalid' WHERE object_id=?1",
                    [crate::store::stable_id("test", "same")],
                )
                .unwrap();
        }
        assert!(
            peers
                .store_a
                .upsert(&document("same", "updated"), &[])
                .is_err()
        );
        assert_eq!(
            document_content(&peers.store_a, "same").as_deref(),
            Some("original")
        );
    }

    #[test]
    fn corrupt_self_identity_does_not_disable_journaling() {
        let peers = paired_stores();
        {
            let connection = peers.store_a.sync_write_connection().lock().unwrap();
            connection
                .execute(
                    "UPDATE meta SET value=x'ff' WHERE key=?1",
                    [SYNC_SELF_DEVICE_META],
                )
                .unwrap();
        }
        assert!(
            peers
                .store_a
                .upsert(&document("new", "new content"), &[])
                .is_err()
        );
        assert!(document_content(&peers.store_a, "new").is_none());
    }

    #[test]
    fn corrupt_watermark_does_not_default_to_zero() {
        let directory = tempdir().unwrap();
        let store = Store::open(&directory.path().join("s.sqlite3")).unwrap();
        {
            let connection = store.sync_write_connection().lock().unwrap();
            connection.execute("INSERT INTO sync_watermarks(peer_device,acked_watermark,imported_watermark,updated_at) VALUES('peer','invalid','invalid','now')", []).unwrap();
        }
        assert!(store.sync_export_entries("peer", 10).is_err());
        assert!(store.sync_imported_watermark("peer").is_err());
        assert!(store.sync_import_entries("peer", Vec::new(), 0).is_err());
    }

    #[test]
    fn mismatched_memory_payload_cannot_overwrite_another_memory() {
        let peers = paired_stores();
        peers
            .store_a
            .remember(&memory_input("incoming", "remote memory"))
            .unwrap();
        let victim = peers
            .store_b
            .remember(&memory_input("victim", "keep memory"))
            .unwrap();
        let (mut entries, up_to) = peers
            .store_a
            .sync_export_entries(&peers.device_b, 500)
            .unwrap();
        entries[0]
            .payload
            .as_mut()
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("id".into(), serde_json::json!(victim.id));
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, entries, up_to)
                .is_err()
        );
        assert_eq!(
            peers.store_b.memory(&victim.id).unwrap().unwrap().content,
            "keep memory"
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
    }

    #[test]
    fn sync_rejects_missing_null_or_nonstring_payload_ids() {
        for replacement in [None, Some(Value::Null), Some(serde_json::json!(42))] {
            let peers = paired_stores();
            peers
                .store_a
                .upsert(&document("incoming", "remote"), &[])
                .unwrap();
            let (mut entries, up_to) = peers
                .store_a
                .sync_export_entries(&peers.device_b, 500)
                .unwrap();
            let object = entries[0]
                .payload
                .as_mut()
                .unwrap()
                .as_object_mut()
                .unwrap();
            if let Some(value) = replacement {
                object.insert("id".into(), value);
            } else {
                object.remove("id");
            }
            assert!(
                peers
                    .store_b
                    .sync_import_entries(&peers.device_a, entries, up_to)
                    .is_err()
            );
            assert!(document_content(&peers.store_b, "incoming").is_none());
            assert_eq!(
                peers
                    .store_b
                    .sync_imported_watermark(&peers.device_a)
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn sync_does_not_acknowledge_unknown_tombstone_kinds() {
        let peers = paired_stores();
        let entry = SyncEntry {
            journal_id: 1,
            object_kind: "unknown".into(),
            object_id: "object".into(),
            revision: 1,
            origin_device: peers.device_a.clone(),
            fingerprint: "deleted".into(),
            tombstone: true,
            changed_at: "2026-01-01T00:00:00Z".into(),
            payload: None,
        };
        assert!(
            peers
                .store_b
                .sync_import_entries(&peers.device_a, vec![entry], 1)
                .is_err()
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            0
        );
    }

    /// Seal the next A -> B bundle without applying it, so a test can deliver
    /// it later (out of order or more than once).
    fn seal_next(sender: &Store, target_device: &str, recovery: &str) -> Vec<u8> {
        let registry = device_identity::load(sender)
            .expect("load")
            .expect("registry");
        let export = sender
            .sync_export_bundle(target_device, 500)
            .expect("export");
        device_identity::seal_sync_bundle(
            sender,
            &registry,
            recovery,
            target_device,
            export.payload(None).to_string().as_bytes(),
        )
        .expect("seal bundle")
    }

    fn deliver_sealed(target: &Store, recovery: &str, bundle: &[u8]) -> ApplyReport {
        let target_registry = device_identity::load(target)
            .expect("load")
            .expect("registry");
        let (header, payload_bytes) =
            device_identity::open_sync_bundle(target, &target_registry, recovery, bundle)
                .expect("open bundle");
        let sender_device = header
            .get("sender_device")
            .and_then(Value::as_str)
            .expect("sender")
            .to_string();
        let payload: Value = serde_json::from_slice(&payload_bytes).expect("payload json");
        let (entries, up_to, fence) = parse_sync_payload(&payload).expect("payload");
        target
            .sync_import_bundle(&sender_device, fence.as_ref(), entries, up_to)
            .expect("apply")
    }

    #[test]
    fn replayed_signed_bundle_does_not_overwrite_newer_same_peer_state() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("replayed", "older content"), &[])
            .unwrap();
        let older = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);
        peers
            .store_a
            .upsert(&document("replayed", "newer content"), &[])
            .unwrap();
        let newer = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);

        deliver_sealed(&peers.store_b, &peers.recovery, &newer);
        let watermark = peers
            .store_b
            .sync_imported_watermark(&peers.device_a)
            .unwrap();
        let report = deliver_sealed(&peers.store_b, &peers.recovery, &older);
        // B never received "older content": kept aside, never applied.
        assert!(report.quarantined && !report.stale_replay, "{report:?}");
        assert_eq!(
            document_content(&peers.store_b, "replayed").as_deref(),
            Some("newer content")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            watermark,
            "a replay never moves the imported watermark back"
        );
        assert!(peers.store_b.sync_list_conflicts(10).unwrap().is_empty());

        // Equal/duplicate delivery of the newest bundle is idempotent too.
        deliver_sealed(&peers.store_b, &peers.recovery, &newer);
        assert_eq!(
            document_content(&peers.store_b, "replayed").as_deref(),
            Some("newer content")
        );
        assert!(peers.store_b.sync_list_conflicts(10).unwrap().is_empty());
    }

    #[test]
    fn replayed_signed_bundle_does_not_resurrect_a_newer_tombstone() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("deleted-later", "live"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("kept", "kept"), &[])
            .unwrap();
        let live = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);
        peers
            .store_a
            .reconcile("test", "demo", &["kept".to_string()])
            .unwrap();
        let tombstone = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);

        deliver_sealed(&peers.store_b, &peers.recovery, &tombstone);
        assert!(document_content(&peers.store_b, "deleted-later").is_none());
        deliver_sealed(&peers.store_b, &peers.recovery, &live);
        assert!(
            document_content(&peers.store_b, "deleted-later").is_none(),
            "an older live bundle cannot undo a newer tombstone"
        );
        assert_eq!(
            document_content(&peers.store_b, "kept").as_deref(),
            Some("kept")
        );
    }

    #[test]
    fn replayed_signed_tombstone_does_not_delete_newer_content() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("recreated", "first life"), &[])
            .unwrap();
        peers
            .store_a
            .upsert(&document("kept", "kept"), &[])
            .unwrap();
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        peers
            .store_a
            .reconcile("test", "demo", &["kept".to_string()])
            .unwrap();
        let tombstone = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);
        peers
            .store_a
            .upsert(&document("recreated", "second life"), &[])
            .unwrap();
        let recreated = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);

        deliver_sealed(&peers.store_b, &peers.recovery, &recreated);
        assert_eq!(
            document_content(&peers.store_b, "recreated").as_deref(),
            Some("second life")
        );
        deliver_sealed(&peers.store_b, &peers.recovery, &tombstone);
        assert_eq!(
            document_content(&peers.store_b, "recreated").as_deref(),
            Some("second life"),
            "an older tombstone cannot delete newer content"
        );
    }

    #[test]
    fn delayed_bundle_from_a_retired_incarnation_does_not_reopen_it() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("kept", "before backup"), &[])
            .unwrap();
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        let backup = peers._guard_a.path().join("retired-before.sqlite3");
        peers.store_a.backup(&backup).unwrap();
        peers
            .store_a
            .upsert(&document("retired", "lost by the restore"), &[])
            .unwrap();
        // Queued at a relay, delivered only after the sender is restored.
        let delayed = peers
            .store_a
            .sync_export_bundle(&peers.device_b, 10)
            .unwrap();

        let restored = restore_into(&peers._guard_a, "retired-restored.sqlite3", &backup);
        restored
            .upsert(&document("retired", "written after restore"), &[])
            .unwrap();
        let current = restored.sync_export_bundle(&peers.device_b, 10).unwrap();
        assert!(current.fence.generation > delayed.fence.generation);
        let report = peers
            .store_b
            .sync_import_bundle(
                &peers.device_a,
                Some(&current.fence),
                current.entries,
                current.up_to,
            )
            .unwrap();
        assert!(report.peer_restored);
        let watermark = peers
            .store_b
            .sync_imported_watermark(&peers.device_a)
            .unwrap();

        let report = peers
            .store_b
            .sync_import_bundle(
                &peers.device_a,
                Some(&delayed.fence),
                delayed.entries,
                delayed.up_to,
            )
            .expect("a retired incarnation's bundle is handled, not an error");
        assert!(report.stale_incarnation);
        assert!(
            !report.peer_restored,
            "it must not reopen the retired incarnation"
        );
        assert_eq!(
            document_content(&peers.store_b, "retired").as_deref(),
            Some("written after restore")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            watermark
        );
        // The version the restore lost is kept for review rather than dropped.
        assert!(
            peers
                .store_b
                .sync_list_conflicts(10)
                .unwrap()
                .iter()
                .any(|conflict| conflict.object_id == crate::store::stable_id("test", "retired"))
        );

        // The current incarnation keeps flowing without another recovery.
        restored.upsert(&document("retired", "third"), &[]).unwrap();
        let next = restored.sync_export_bundle(&peers.device_b, 10).unwrap();
        let report = peers
            .store_b
            .sync_import_bundle(&peers.device_a, Some(&next.fence), next.entries, next.up_to)
            .unwrap();
        assert!(!report.peer_restored);
        assert_eq!(
            document_content(&peers.store_b, "retired").as_deref(),
            Some("third")
        );
    }

    #[test]
    fn divergent_earlier_journal_id_for_a_received_object_is_quarantined() {
        let peers = paired_stores();
        peers.store_a.upsert(&document("x", "first"), &[]).unwrap();
        peers
            .store_a
            .upsert(&document("x", "received"), &[])
            .unwrap();
        // B only ever receives the latest version, at journal ID 2.
        deliver(
            &peers.store_a,
            &peers.device_a,
            &peers.store_b,
            &peers.device_b,
            10,
        );
        let received = peers
            .store_b
            .sync_imported_watermark(&peers.device_a)
            .unwrap();
        assert_eq!(received, 2);

        // A sender rolled back outside the fence writes different content for
        // the same object at the earlier ID 1 and sends high water 1.
        let mut export = peers
            .store_a
            .sync_export_bundle(&peers.device_b, 10)
            .unwrap();
        let mut entry = peers
            .store_a
            .sync_export_entries(&peers.device_b, 10)
            .unwrap()
            .0
            .remove(0);
        entry.journal_id = 1;
        entry.fingerprint = "divergent".into();
        entry.payload = None;
        export.fence.journal_high_water = 1;
        export.fence.base_watermark = 0;
        let report = peers
            .store_b
            .sync_import_bundle(&peers.device_a, Some(&export.fence), vec![entry], 1)
            .unwrap();
        assert!(report.quarantined, "{report:?}");
        assert!(!report.stale_replay);
        assert_eq!(
            document_content(&peers.store_b, "x").as_deref(),
            Some("received")
        );
        assert_eq!(
            peers
                .store_b
                .sync_imported_watermark(&peers.device_a)
                .unwrap(),
            received
        );
        let kept = peers.store_b.sync_list_quarantine(10).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["entries"][0]["fingerprint"], "divergent");
    }

    #[test]
    fn replaying_a_bundle_this_device_received_is_an_idempotent_no_op() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(&document("replayed", "older content"), &[])
            .unwrap();
        let older = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);
        deliver_sealed(&peers.store_b, &peers.recovery, &older);
        peers
            .store_a
            .upsert(&document("replayed", "newer content"), &[])
            .unwrap();
        let newer = seal_next(&peers.store_a, &peers.device_b, &peers.recovery);
        deliver_sealed(&peers.store_b, &peers.recovery, &newer);

        let report = deliver_sealed(&peers.store_b, &peers.recovery, &older);
        assert!(report.stale_replay && !report.quarantined, "{report:?}");
        assert_eq!(report.quarantined_entries, 0);
        assert_eq!(
            document_content(&peers.store_b, "replayed").as_deref(),
            Some("newer content")
        );
        assert!(peers.store_b.sync_list_quarantine(10).unwrap().is_empty());
        assert!(peers.store_b.sync_list_conflicts(10).unwrap().is_empty());
    }

    /// A store that journals as `device`, for exchanges among several peers.
    fn device_store(device: &str) -> (tempfile::TempDir, Store) {
        let guard = tempdir().expect("temp dir");
        let store = Store::open(&guard.path().join("store.sqlite3")).expect("open");
        store
            .meta_set(SYNC_SELF_DEVICE_META, device)
            .expect("self device");
        (guard, store)
    }

    /// Export everything `sender` has pending for `target` and apply it there.
    fn send(sender: &Store, target: &Store) -> ApplyReport {
        let from = sender.sync_self_device().expect("sender").expect("sender");
        let to = target.sync_self_device().expect("target").expect("target");
        let export = sender.sync_export_bundle(&to, 500).expect("export");
        target
            .sync_import_bundle(&from, Some(&export.fence), export.entries, export.up_to)
            .expect("import")
    }

    fn delete_all_documents(store: &Store) {
        store.reconcile("test", "demo", &[]).expect("delete");
    }

    fn write_document(store: &Store, content: &str) {
        store
            .upsert(&document("doc", content), &[])
            .expect("write document");
    }

    #[test]
    fn a_peer_echoing_a_deleted_version_does_not_bring_it_back() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "secret");
        send(&a, &b);
        delete_all_documents(&a);

        // B has not seen the deletion yet; its bundle still names the version
        // it received from A.
        let report = send(&b, &a);

        assert_eq!(document_content(&a, "doc"), None, "{report:?}");
        assert_eq!(open_conflict_count(&a), 0);
        send(&a, &b);
        assert_eq!(document_content(&b, "doc"), None);
    }

    #[test]
    fn a_peer_echoing_an_earlier_version_is_not_a_conflict() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "first");
        send(&a, &b);
        write_document(&a, "second");

        send(&b, &a);

        assert_eq!(document_content(&a, "doc").as_deref(), Some("second"));
        assert_eq!(
            open_conflict_count(&a),
            0,
            "this device's own earlier version is not a rival edit"
        );
    }

    #[test]
    fn a_lagging_peer_does_not_roll_a_relayed_document_back() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        let (_guard_c, c) = device_store("device-c");
        write_document(&c, "first");
        send(&c, &b);
        write_document(&c, "second");
        send(&c, &a);

        // B still holds the first version.
        send(&b, &a);
        assert_eq!(document_content(&a, "doc").as_deref(), Some("second"));

        send(&a, &b);
        assert_eq!(document_content(&b, "doc").as_deref(), Some("second"));
        assert_eq!(open_conflict_count(&a) + open_conflict_count(&b), 0);
    }

    #[test]
    fn crossing_edit_and_later_deletion_converge_and_keep_the_edit_for_review() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "original");
        send(&a, &b);
        write_document(&b, "edited on b");
        delete_all_documents(&a);

        // Both bundles are sealed before either side imports.
        let from_a = a.sync_export_bundle("device-b", 500).expect("export a");
        let from_b = b.sync_export_bundle("device-a", 500).expect("export b");
        a.sync_import_bundle(
            "device-b",
            Some(&from_b.fence),
            from_b.entries,
            from_b.up_to,
        )
        .expect("import a");
        b.sync_import_bundle(
            "device-a",
            Some(&from_a.fence),
            from_a.entries,
            from_a.up_to,
        )
        .expect("import b");

        assert_eq!(document_content(&a, "doc"), None);
        assert_eq!(document_content(&b, "doc"), None);
        let conflict = a
            .sync_list_conflicts(10)
            .expect("conflicts")
            .pop()
            .expect("the losing edit stays reviewable");
        a.sync_resolve_conflict(conflict.conflict_id, true)
            .expect("restore the edit");
        assert_eq!(document_content(&a, "doc").as_deref(), Some("edited on b"));
    }

    #[test]
    fn an_edit_made_after_receiving_a_fast_clock_version_still_wins() {
        for delete in [false, true] {
            let (_guard_a, a) = device_store("device-a");
            let (_guard_b, b) = device_store("device-b");
            write_document(&a, "first");
            // Device A's clock runs an hour fast.
            a.sync_write_connection()
                .lock()
                .expect("lock")
                .execute(
                    "UPDATE sync_journal SET changed_at=?1",
                    params![(Utc::now() + chrono::Duration::hours(1)).to_rfc3339()],
                )
                .expect("skew");
            send(&a, &b);

            let expected = if delete {
                delete_all_documents(&b);
                None
            } else {
                write_document(&b, "second");
                Some("second")
            };
            send(&b, &a);

            assert_eq!(document_content(&a, "doc").as_deref(), expected);
            assert_eq!(document_content(&b, "doc").as_deref(), expected);
        }
    }

    #[test]
    fn a_deletion_is_remembered_even_when_the_object_was_never_held() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        let (_guard_c, c) = device_store("device-c");
        write_document(&a, "secret");
        send(&a, &c);
        delete_all_documents(&a);
        send(&a, &b);

        // C was offline when A deleted the document.
        send(&c, &b);

        assert_eq!(document_content(&b, "doc"), None);
    }

    fn memory_row(store: &Store, id: &str) -> Option<(String, Option<String>, String)> {
        let connection = store.sync_write_connection().lock().expect("lock");
        connection
            .query_row(
                "SELECT status, dedupe_key, content FROM memories WHERE id=?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .expect("memory row")
    }

    #[test]
    fn a_superseded_memory_stops_being_active_on_peers() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        let old = a.remember(&memory_input("Editor", "vim")).expect("old");
        send(&a, &b);
        // B's bundle back acknowledges what it received.
        send(&b, &a);
        let mut replacement = memory_input("Editor", "helix");
        replacement.supersedes_id = Some(old.id.clone());
        a.remember(&replacement).expect("new");
        send(&a, &b);

        assert_eq!(memory_row(&b, &old.id).expect("old memory").0, "superseded");
    }

    #[test]
    fn backfilled_document_acls_reach_peers() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "team only");
        send(&a, &b);
        send(&b, &a);
        a.backfill_project_acls(&[("demo".into(), vec!["team".into()])])
            .expect("backfill");
        send(&a, &b);

        let acl: String = b
            .sync_write_connection()
            .lock()
            .expect("lock")
            .query_row("SELECT acl_json FROM documents", [], |row| row.get(0))
            .expect("acl");
        assert_eq!(acl, r#"["team"]"#);
    }

    #[test]
    fn the_same_dedupe_key_written_on_two_devices_converges_instead_of_blocking_sync() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        let mut input = memory_input("Editor", "vim");
        input.dedupe_key = Some("preferred-editor".into());
        let from_a = a.remember(&input).expect("a");
        std::thread::sleep(std::time::Duration::from_millis(5));
        input.content = "helix".into();
        let from_b = b.remember(&input).expect("b");
        write_document(&a, "unrelated");

        send(&a, &b);
        send(&b, &a);
        send(&a, &b);
        send(&b, &a);

        for store in [&a, &b] {
            assert!(document_content(store, "doc").is_some());
            let (status, key, content) = memory_row(store, &from_b.id).expect("newer memory");
            assert_eq!(
                (status.as_str(), key.as_deref(), content.as_str()),
                ("active", Some("preferred-editor"), "helix")
            );
            let (status, key, content) = memory_row(store, &from_a.id).expect("older memory");
            assert_eq!(
                (status.as_str(), key.as_deref(), content.as_str()),
                ("superseded", None, "vim")
            );
            assert_eq!(open_conflict_count(store), 0);
        }
    }

    #[test]
    fn content_from_before_the_identity_was_created_syncs_too() {
        let guard = tempdir().expect("temp dir");
        let a = Store::open(&guard.path().join("a.sqlite3")).expect("open");
        write_document(&a, "years of notes");
        let memory = a.remember(&memory_input("Editor", "vim")).expect("memory");
        a.meta_set(SYNC_SELF_DEVICE_META, "device-a").expect("self");
        let (_guard_b, b) = device_store("device-b");

        send(&a, &b);

        assert_eq!(
            document_content(&b, "doc").as_deref(),
            Some("years of notes")
        );
        assert_eq!(memory_row(&b, &memory.id).expect("memory").2, "vim");
        assert_eq!(send(&a, &b).applied, 0, "the backfill runs once");
    }

    #[test]
    fn an_import_does_not_silently_replace_content_from_before_the_identity() {
        let guard = tempdir().expect("temp dir");
        let b = Store::open(&guard.path().join("b.sqlite3")).expect("open");
        write_document(&b, "only on b");
        b.meta_set(SYNC_SELF_DEVICE_META, "device-b").expect("self");
        let (_guard_a, a) = device_store("device-a");
        write_document(&a, "only on a");

        send(&a, &b);

        assert_eq!(document_content(&b, "doc").as_deref(), Some("only on a"));
        assert_eq!(open_conflict_count(&b), 1, "the replaced copy is kept");
    }

    #[test]
    fn revoking_a_device_releases_the_journal_history_kept_for_it() {
        let peers = paired_stores();
        exchange(
            &peers.store_b,
            &peers.device_a,
            &peers.recovery,
            &peers.store_a,
        );
        assert_eq!(acked_watermark(&peers.store_a, &peers.device_b), 0);
        let mut registry = device_identity::load(&peers.store_a)
            .expect("load")
            .expect("registry");
        device_identity::revoke_device(&peers.store_a, &mut registry, &peers.device_b, 100)
            .expect("revoke");

        assert_eq!(
            peers.store_a.sync_status().expect("status")["peers"],
            serde_json::json!([]),
            "a revoked device can never acknowledge, so it must not hold history"
        );
    }

    #[test]
    fn a_rotated_device_can_keep_syncing_after_its_peer_adopts_the_new_export() {
        let peers = paired_stores();
        let mut registry = device_identity::load(&peers.store_a)
            .expect("load")
            .expect("registry");
        let mut stale_export =
            device_identity::export_device(&registry, &peers.device_b).expect("export");
        device_identity::prove_export(&mut stale_export, &peers.recovery).expect("prove");
        device_identity::rotate_device(
            &peers.store_a,
            &mut registry,
            &peers.recovery,
            &peers.device_a,
            100,
        )
        .expect("rotate");
        let third = device_identity::enroll(
            &peers.store_a,
            &mut registry,
            &peers.recovery,
            "tablet",
            100,
        )
        .expect("enroll");
        device_identity::revoke_device(&peers.store_a, &mut registry, &third.device_id, 100)
            .expect("revoke");
        let mut export =
            device_identity::export_device(&registry, &peers.device_b).expect("export");
        let unproven = device_identity::adopt(&peers.store_b, &export, &peers.recovery, 100)
            .expect_err("nothing shows who wrote this list of devices");
        assert!(unproven.to_string().contains("recovery key"), "{unproven}");
        device_identity::prove_export(&mut export, &peers.recovery).expect("prove");
        let export: device_identity::DeviceExport =
            serde_json::from_value(serde_json::to_value(&export).expect("write")).expect("read");

        device_identity::adopt(&peers.store_b, &export, &peers.recovery, 100)
            .expect("refresh the trust view");

        write_document(&peers.store_a, "after rotation");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        assert_eq!(
            document_content(&peers.store_b, "doc").as_deref(),
            Some("after rotation")
        );
        let known = device_identity::load(&peers.store_b)
            .expect("load")
            .expect("registry");
        assert_eq!(known.devices.len(), 3, "the revoked device is known too");

        // An older export must not bring retired keys or revoked devices back.
        assert!(
            device_identity::adopt(&peers.store_b, &stale_export, &peers.recovery, 100).is_err()
        );
        // The device that holds the account root never adopts.
        assert!(device_identity::adopt(&peers.store_a, &export, &peers.recovery, 100).is_err());
    }

    #[test]
    fn superseding_a_memory_retires_the_old_fact_on_the_paired_device() {
        let peers = paired_stores();
        let old = peers
            .store_a
            .remember(&memory_input("Deploy day", "Deploys happen on Friday"))
            .expect("old fact");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        let mut replacement = memory_input("Deploy day", "Deploys happen on Monday");
        replacement.supersedes_id = Some(old.id.clone());
        peers.store_a.remember(&replacement).expect("new fact");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        let recalled = peers
            .store_b
            .recall_memories("deploys happen", None, None, 10, &["*".into()])
            .expect("recall on the paired device");
        assert_eq!(
            recalled
                .iter()
                .map(|result| result.memory.content.as_str())
                .collect::<Vec<_>>(),
            ["Deploys happen on Monday"]
        );
    }

    #[test]
    fn acl_backfill_reaches_the_paired_device() {
        let peers = paired_stores();
        peers
            .store_a
            .upsert(
                &document("unlabelled", "team plan"),
                &[("team plan".into(), vec![1.0])],
            )
            .expect("insert");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        peers
            .store_a
            .backfill_project_acls(&[("demo".into(), vec!["team".into()])])
            .expect("backfill");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        let visible = |store: &Store| {
            store
                .list_documents_scoped(None, None, None, None, 10, &["guest".into()])
                .expect("browse")
                .documents
                .len()
        };
        assert_eq!(visible(&peers.store_a), 0);
        assert_eq!(visible(&peers.store_b), 0);
    }

    /// Change a store's journal timestamps, as a wrong clock would have.
    fn stamp_journal(store: &Store, revision: i64, changed_at: &str) {
        store
            .sync_write_connection()
            .lock()
            .expect("lock")
            .execute(
                "UPDATE sync_journal SET changed_at=?2 WHERE revision=?1",
                params![revision, changed_at],
            )
            .expect("stamp");
    }

    #[test]
    fn an_echo_does_not_undo_a_change_stamped_by_a_clock_that_was_set_back() {
        for delete in [false, true] {
            let (_guard_a, a) = device_store("device-a");
            let (_guard_b, b) = device_store("device-b");
            write_document(&a, "first");
            stamp_journal(&a, 1, "2026-06-01T12:00:00+00:00");
            send(&a, &b);
            if delete {
                delete_all_documents(&a);
            } else {
                write_document(&a, "second");
            }
            // Written by a version that did not keep changes in order.
            stamp_journal(&a, 2, "2026-06-01T11:00:00+00:00");

            send(&b, &a);

            let expected = (!delete).then_some("second");
            assert_eq!(document_content(&a, "doc").as_deref(), expected);
            assert_eq!(open_conflict_count(&a), 0);
            send(&a, &b);
            assert_eq!(document_content(&b, "doc").as_deref(), expected);
        }
    }

    fn document_acl(store: &Store) -> String {
        store
            .sync_write_connection()
            .lock()
            .expect("lock")
            .query_row("SELECT acl_json FROM documents", [], |row| row.get(0))
            .expect("acl")
    }

    #[test]
    fn a_conflict_never_opens_a_restricted_document_to_everyone() {
        // Both devices indexed the same source before they were paired. Only
        // one restricted it; whichever version is newer, both stay restricted.
        for restricted_is_newer in [false, true] {
            for restricted_sends_first in [false, true] {
                let (_guard_a, a) = device_store("device-a");
                let (_guard_b, b) = device_store("device-b");
                let mut labelled = document("doc", "from a");
                labelled.acl = vec!["team".into()];
                if restricted_is_newer {
                    write_document(&b, "from b");
                    a.upsert(&labelled, &[]).expect("a");
                } else {
                    a.upsert(&labelled, &[]).expect("a");
                    write_document(&b, "from b");
                }
                let newer = if restricted_is_newer {
                    "from a"
                } else {
                    "from b"
                };
                for _ in 0..2 {
                    if restricted_sends_first {
                        send(&a, &b);
                        send(&b, &a);
                    } else {
                        send(&b, &a);
                        send(&a, &b);
                    }
                }
                for store in [&a, &b] {
                    assert_eq!(document_acl(store), r#"["team"]"#);
                    assert_eq!(document_content(store, "doc").as_deref(), Some(newer));
                }
            }
        }
    }

    #[test]
    fn keeping_the_local_version_works_after_its_labels_were_kept() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        let mut labelled = document("doc", "from a");
        labelled.acl = vec!["team".into()];
        a.upsert(&labelled, &[]).expect("a");
        write_document(&b, "from b");
        send(&b, &a);
        assert_eq!(document_content(&a, "doc").as_deref(), Some("from b"));
        let conflict = a.sync_list_conflicts(1).expect("conflicts").remove(0);

        a.sync_resolve_conflict(conflict.conflict_id, false)
            .expect("keep local");

        assert_eq!(document_content(&a, "doc").as_deref(), Some("from a"));
        assert_eq!(document_acl(&a), r#"["team"]"#);
        send(&a, &b);
        assert_eq!(document_content(&b, "doc").as_deref(), Some("from a"));
    }

    #[test]
    fn a_deleted_document_written_again_on_a_peer_returns_everywhere() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "secret");
        send(&a, &b);
        delete_all_documents(&a);
        send(&a, &b);
        send(&b, &a);
        // B's bundle still names the deletion; A's own copy of it is known.
        assert_eq!(document_content(&a, "doc"), None);
        assert_eq!(document_content(&b, "doc"), None);
        // Written again later, it is a new change and comes back on both.
        write_document(&b, "written again");
        send(&b, &a);
        assert_eq!(
            document_content(&a, "doc").as_deref(),
            Some("written again")
        );
        assert_eq!(open_conflict_count(&a), 0);
    }

    /// Not a check but a measurement:
    /// `cargo test --release -p cortana-core --lib first_exchange_of_a_large_store -- --ignored --nocapture`
    #[test]
    #[ignore = "measurement on 50,000 documents"]
    fn first_exchange_of_a_large_store() {
        let guard = tempdir().expect("temp dir");
        let path = guard.path().join("a.sqlite3");
        let a = Store::open(&path).expect("open");
        a.sync_write_connection()
            .lock()
            .expect("lock")
            .execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<50000)
                 INSERT INTO documents(id,source,source_id,title,content_hash,updated_at,project,acl_json,metadata_json,content)
                 SELECT printf('doc-%06d',i),'test',i,'note '||i,'hash',
                        strftime('%Y-%m-%dT%H:%M:%SZ','2026-01-01','+'||i||' seconds'),'demo','[]','{}',
                        replace(hex(zeroblob(2500)),'00','word ') FROM n;",
            )
            .expect("fill");
        a.meta_set(SYNC_SELF_DEVICE_META, "device-a").expect("self");
        let other = Store::open(&path).expect("second process");
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let mut longest = std::time::Duration::ZERO;
                let mut writes = 0;
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    let started = std::time::Instant::now();
                    other.meta_set("measure", "1").expect("write in time");
                    longest = longest.max(started.elapsed());
                    writes += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                (longest, writes)
            });
            let started = std::time::Instant::now();
            let export = a.sync_export_bundle("device-b", 500);
            let took = started.elapsed();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            let (longest, writes) = writer.join().expect("writer");
            eprintln!("first export {took:?}; {writes} writes elsewhere, longest wait {longest:?}");
            assert_eq!(export.expect("export").entries.len(), 500);
        });
        let started = std::time::Instant::now();
        a.sync_export_bundle("device-b", 500).expect("export");
        eprintln!("next export {:?}", started.elapsed());
    }

    #[test]
    fn a_forged_export_is_not_adopted() {
        let peers = paired_stores();
        let mut registry = device_identity::load(&peers.store_a)
            .expect("load")
            .expect("registry");
        let before =
            device_identity::export_device(&registry, &peers.device_b).expect("old export");
        device_identity::rotate_device(
            &peers.store_a,
            &mut registry,
            &peers.recovery,
            &peers.device_a,
            100,
        )
        .expect("rotate");
        let mut export =
            device_identity::export_device(&registry, &peers.device_b).expect("export");
        device_identity::prove_export(&mut export, &peers.recovery).expect("prove");
        // Whoever can change the file on its way, but not open it, puts their
        // own key in place of the other device's.
        let mut forged = export.clone();
        for device in &mut forged.devices {
            if device.device_id == peers.device_a {
                device.signing_public = before.devices[1].signing_public.clone();
                device.key_version += 1;
            }
        }
        assert!(device_identity::adopt(&peers.store_b, &forged, &peers.recovery, 100).is_err());
        // Nor on a device that has not adopted anything yet.
        let (_guard, fresh) = {
            let guard = tempdir().expect("temp dir");
            let store = Store::open(&guard.path().join("fresh.sqlite3")).expect("open");
            (guard, store)
        };
        assert!(device_identity::adopt(&fresh, &forged, &peers.recovery, 100).is_err());
        forged.proof = None;
        assert!(device_identity::adopt(&peers.store_b, &forged, &peers.recovery, 100).is_err());
        let known = device_identity::load(&peers.store_b)
            .expect("load")
            .expect("registry");
        assert_eq!(
            device_identity::trust_view(&known)[0].signing_public,
            before.devices[0].signing_public
        );

        // Another account's export, even for a device with the same id.
        let other = paired_stores();
        let other_registry = device_identity::load(&other.store_a)
            .expect("load")
            .expect("registry");
        let mut foreign =
            device_identity::export_device(&other_registry, &other.device_b).expect("export");
        device_identity::prove_export(&mut foreign, &other.recovery).expect("prove");
        assert!(device_identity::adopt(&peers.store_b, &foreign, &other.recovery, 100).is_err());
        foreign.account_id = export.account_id.clone();
        foreign.device_id = peers.device_b.clone();
        device_identity::prove_export(&mut foreign, &other.recovery).expect("prove");
        assert!(device_identity::adopt(&peers.store_b, &foreign, &other.recovery, 100).is_err());
    }

    #[test]
    fn changes_an_older_version_did_not_send_reach_peers_after_the_update() {
        let (_guard_a, a) = device_store("device-a");
        let (_guard_b, b) = device_store("device-b");
        write_document(&a, "team only");
        let old = a.remember(&memory_input("Editor", "vim")).expect("memory");
        send(&a, &b);
        send(&b, &a);
        // `acl apply` and superseding used to change the rows only.
        a.sync_write_connection()
            .lock()
            .expect("lock")
            .execute_batch(&format!(
                "UPDATE documents SET acl_json='[\"team\"]';
                 UPDATE memories SET status='superseded';
                 DELETE FROM meta WHERE key='{SYNC_EXISTING_JOURNALED_META}';"
            ))
            .expect("older version");

        send(&a, &b);

        assert_eq!(document_acl(&b), r#"["team"]"#);
        assert_eq!(memory_row(&b, &old.id).expect("memory").0, "superseded");
        assert_eq!(open_conflict_count(&b), 0);
        assert_eq!(send(&a, &b).applied, 0, "sent once");
    }

    fn memory_state(store: &Store, id: &str) -> (String, String) {
        let memory = store.memory(id).expect("read").expect("memory");
        (memory.status, memory.content)
    }

    fn rows_holding(store: &Store, text: &str) -> i64 {
        store
            .sync_write_connection()
            .lock()
            .expect("lock")
            .query_row(
                "SELECT (SELECT COUNT(*) FROM memories WHERE content LIKE ?1)
                      + (SELECT COUNT(*) FROM memories_fts WHERE title LIKE ?1 OR content LIKE ?1)
                      + (SELECT COUNT(*) FROM memory_candidates WHERE content LIKE ?1)
                      + (SELECT COUNT(*) FROM sync_conflicts
                         WHERE payload_json LIKE ?1 OR local_payload_json LIKE ?1)",
                [format!("%{text}%")],
                |row| row.get(0),
            )
            .expect("count")
    }

    #[test]
    fn a_memory_forgotten_on_another_device_leaves_no_text_where_it_was_written() {
        let peers = paired_stores();
        let send = |from: &Store, to_device: &str, to: &Store| {
            exchange(from, to_device, &peers.recovery, to);
        };
        let memory = peers
            .store_a
            .remember(&memory_input("Door", "opens with quokkaword"))
            .expect("remember");
        send(&peers.store_a, &peers.device_b, &peers.store_b);
        assert!(peers.store_b.forget_memory(&memory.id).expect("forget"));
        send(&peers.store_b, &peers.device_a, &peers.store_a);

        assert_eq!(
            memory_state(&peers.store_a, &memory.id),
            ("retracted".into(), String::new())
        );
        assert_eq!(rows_holding(&peers.store_a, "quokkaword"), 0);
        assert!(
            peers
                .store_a
                .sync_list_conflicts(10)
                .expect("list")
                .is_empty()
        );
        let indexed: i64 = peers
            .store_a
            .sync_write_connection()
            .lock()
            .expect("lock")
            .query_row("SELECT COUNT(*) FROM memories_fts", [], |row| row.get(0))
            .expect("count");
        assert_eq!(indexed, 0);
    }

    #[test]
    fn replacing_a_memory_elsewhere_does_not_bring_its_forgotten_text_back() {
        let peers = paired_stores();
        let both_ways = || {
            exchange(
                &peers.store_a,
                &peers.device_b,
                &peers.recovery,
                &peers.store_b,
            );
            exchange(
                &peers.store_b,
                &peers.device_a,
                &peers.recovery,
                &peers.store_a,
            );
        };
        let memory = peers
            .store_a
            .remember(&memory_input("Door", "opens with quokkaword"))
            .expect("remember");
        both_ways();
        assert!(peers.store_a.forget_memory(&memory.id).expect("forget"));
        // The other device does not know yet, and replaces the memory later.
        let mut replacement = memory_input("Door", "is closed");
        replacement.supersedes_id = Some(memory.id.clone());
        peers.store_b.remember(&replacement).expect("replace");
        for _ in 0..3 {
            both_ways();
        }
        for store in [&peers.store_a, &peers.store_b] {
            assert_eq!(
                memory_state(store, &memory.id),
                ("retracted".into(), String::new())
            );
            assert_eq!(rows_holding(store, "quokkaword"), 0);
        }
    }

    #[test]
    fn a_memory_from_a_device_with_a_fast_clock_is_recalled_at_once() {
        let peers = paired_stores();
        let memory = peers
            .store_a
            .remember(&memory_input("Deploy day", "Deploys happen on Friday"))
            .expect("remember");
        let ahead = (Utc::now() + chrono::Duration::hours(3)).to_rfc3339();
        peers
            .store_a
            .sync_write_connection()
            .lock()
            .expect("lock")
            .execute(
                "UPDATE memories SET observed_at=?1,valid_from=?1,created_at=?1,updated_at=?1",
                [ahead],
            )
            .expect("clock ahead");
        exchange(
            &peers.store_a,
            &peers.device_b,
            &peers.recovery,
            &peers.store_b,
        );
        let found = peers
            .store_b
            .recall_memories_as_owner("deploys friday", Some("demo"), None, 5)
            .expect("recall");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].memory.id, memory.id);
    }

    #[test]
    fn a_bundle_signed_with_a_rotated_key_says_how_to_continue() {
        let peers = paired_stores();
        let mut registry = device_identity::load(&peers.store_a)
            .expect("load")
            .expect("registry");
        device_identity::rotate_device(
            &peers.store_a,
            &mut registry,
            &peers.recovery,
            &peers.device_a,
            100,
        )
        .expect("rotate");
        let bundle = device_identity::seal_sync_bundle(
            &peers.store_a,
            &registry,
            &peers.recovery,
            &peers.device_b,
            b"{}",
        )
        .expect("seal");
        let known = device_identity::load(&peers.store_b)
            .expect("load")
            .expect("registry");
        let error =
            device_identity::open_sync_bundle(&peers.store_b, &known, &peers.recovery, &bundle)
                .expect_err("the new key is unknown here")
                .to_string();
        assert!(error.contains("identity export"), "{error}");
        assert!(error.contains("identity adopt"), "{error}");
        assert!(error.contains(&peers.device_b), "{error}");
    }
}
