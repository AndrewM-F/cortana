//! Buffered cache-hit bookkeeping.
//!
//! Every embedding-cache and answer-cache hit used to write
//! `hits=hits+1,last_used_at=now` straight away. Each write took the writer
//! lock on the read path, committed to the WAL, and bumped SQLite's
//! `data_version`, which invalidated the cached status statistics, so the
//! next status poll recomputed the full-corpus counts. Hits are now counted in
//! memory and written in one transaction at most every [`FLUSH_INTERVAL`], when
//! [`MAX_PENDING`] keys are waiting, before an LRU prune, and when the last
//! store handle is dropped. Hit counts and `last_used_at` are best-effort LRU
//! and telemetry data, so losing an unflushed interval on a crash is fine.
//! `stats()` adds the pending counts so this process reports exact totals.

use super::*;
use std::time::Instant;

const FLUSH_INTERVAL: Duration = Duration::from_secs(30);
const MAX_PENDING: usize = 512;

#[derive(Default)]
struct PendingHit {
    hits: i64,
    last_used_at: String,
}

struct Pending {
    embeddings: HashMap<(String, String), PendingHit>,
    queries: HashMap<String, PendingHit>,
    since: Instant,
}

impl Pending {
    fn new() -> Self {
        Self {
            embeddings: HashMap::new(),
            queries: HashMap::new(),
            since: Instant::now(),
        }
    }

    fn len(&self) -> usize {
        self.embeddings.len() + self.queries.len()
    }

    fn due(&self) -> bool {
        self.len() >= MAX_PENDING || self.since.elapsed() >= FLUSH_INTERVAL
    }
}

impl RecoverAfterPanic for Pending {
    fn recover_after_panic(&mut self, _name: &'static str) {
        // Counters only: a panic mid-update can at worst lose some hits.
    }
}

pub(super) struct HitLedger {
    pending: Mutex<Pending>,
    writer: Arc<Mutex<Connection>>,
    /// Set while a flush queued by a hit is pending or running.
    flushing: AtomicBool,
}

impl HitLedger {
    pub(super) fn new(writer: Arc<Mutex<Connection>>) -> Self {
        Self {
            pending: Mutex::new(Pending::new()),
            writer,
            flushing: AtomicBool::new(false),
        }
    }

    pub(super) fn record_embedding(self: &Arc<Self>, fingerprint: &str, content_hash: &str) {
        let due = {
            let mut pending = lock_recovering(&self.pending, "cache hit ledger");
            let entry = pending
                .embeddings
                .entry((fingerprint.to_string(), content_hash.to_string()))
                .or_default();
            entry.hits += 1;
            entry.last_used_at = Utc::now().to_rfc3339();
            pending.due()
        };
        if due {
            self.flush_if_idle();
        }
    }

    pub(super) fn record_query(self: &Arc<Self>, cache_key: &str) {
        let due = {
            let mut pending = lock_recovering(&self.pending, "cache hit ledger");
            let entry = pending.queries.entry(cache_key.to_string()).or_default();
            entry.hits += 1;
            entry.last_used_at = Utc::now().to_rfc3339();
            pending.due()
        };
        if due {
            self.flush_if_idle();
        }
    }

    /// Hits recorded here but not yet written: (embedding, query).
    pub(super) fn pending_hits(&self) -> (i64, i64) {
        let pending = lock_recovering(&self.pending, "cache hit ledger");
        (
            pending.embeddings.values().map(|hit| hit.hits).sum(),
            pending.queries.values().map(|hit| hit.hits).sum(),
        )
    }

    /// Forget a query key's pending hits once its row is deleted, so a later
    /// flush does not count hits against a replacement row.
    pub(super) fn forget_query(&self, cache_key: &str) {
        lock_recovering(&self.pending, "cache hit ledger")
            .queries
            .remove(cache_key);
    }

    /// Flush on the hit path without waiting: when the writer is busy, the
    /// hits stay pending for the next attempt. The write runs off the async
    /// worker that recorded the hit; one flush is in flight at a time.
    fn flush_if_idle(self: &Arc<Self>) {
        if self.flushing.swap(true, AtomicOrdering::AcqRel) {
            return;
        }
        let ledger = Arc::clone(self);
        super::locking::off_async_worker(move || {
            if let Ok(connection) = ledger.writer.try_lock() {
                let _ = ledger.flush_with(&connection);
            }
            ledger.flushing.store(false, AtomicOrdering::Release);
        });
    }

    /// Write pending hits through the caller's writer connection.
    pub(super) fn flush_with(&self, connection: &Connection) -> Result<()> {
        let taken = {
            let mut pending = lock_recovering(&self.pending, "cache hit ledger");
            if pending.len() == 0 {
                pending.since = Instant::now();
                return Ok(());
            }
            std::mem::replace(&mut *pending, Pending::new())
        };
        let written = optional_write(connection, || {
            let transaction = connection.unchecked_transaction()?;
            {
                let mut embedding = transaction.prepare_cached(
                    "UPDATE embedding_cache SET hits=hits+?3,
                       last_used_at=MAX(last_used_at,?4)
                     WHERE fingerprint=?1 AND content_hash=?2",
                )?;
                for ((fingerprint, hash), hit) in &taken.embeddings {
                    embedding.execute(params![fingerprint, hash, hit.hits, hit.last_used_at])?;
                }
                let mut query = transaction.prepare_cached(
                    "UPDATE query_cache SET hits=hits+?2,
                       last_used_at=MAX(last_used_at,?3)
                     WHERE cache_key=?1",
                )?;
                for (key, hit) in &taken.queries {
                    query.execute(params![key, hit.hits, hit.last_used_at])?;
                }
            }
            transaction.commit()
        })?;
        if written.is_none() {
            // The database was busy: keep the hits for the next flush.
            let mut pending = lock_recovering(&self.pending, "cache hit ledger");
            for (key, hit) in taken.embeddings {
                merge(pending.embeddings.entry(key).or_default(), hit);
            }
            for (key, hit) in taken.queries {
                merge(pending.queries.entry(key).or_default(), hit);
            }
        }
        Ok(())
    }
}

fn merge(into: &mut PendingHit, hit: PendingHit) {
    into.hits += hit.hits;
    if hit.last_used_at > into.last_used_at {
        into.last_used_at = hit.last_used_at;
    }
}

impl Drop for HitLedger {
    fn drop(&mut self) {
        let connection = lock_recovering(&self.writer, "store writer");
        let _ = self.flush_with(&connection);
    }
}
