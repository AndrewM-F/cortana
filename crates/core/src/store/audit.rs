use super::*;

impl Store {
    /// Queue one metadata-only audit row.
    ///
    /// Rows are buffered in memory and written in batches (see
    /// [`AuditLedger`]), so a request no longer takes the writer lock, commits
    /// to the WAL, and invalidates the cached status statistics. Returns
    /// whether the row was kept (`false` only when auditing is disabled).
    #[allow(clippy::too_many_arguments)]
    pub fn record_audit(
        &self,
        principal: &str,
        action: &str,
        project: Option<&str>,
        source: Option<&str>,
        outcome: &str,
        result_count: Option<usize>,
        latency_ms: u64,
        max_events: usize,
    ) -> Result<bool> {
        self.record_audit_as(
            principal,
            None,
            action,
            project,
            source,
            outcome,
            result_count,
            latency_ms,
            max_events,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_audit_as(
        &self,
        principal: &str,
        user: Option<&str>,
        action: &str,
        project: Option<&str>,
        source: Option<&str>,
        outcome: &str,
        result_count: Option<usize>,
        latency_ms: u64,
        max_events: usize,
    ) -> Result<bool> {
        self.configure_audit_limit(max_events);
        if max_events == 0 {
            return Ok(false);
        }
        self.audit.record(
            AuditRow {
                timestamp: Utc::now().to_rfc3339(),
                principal: principal.to_string(),
                user: user.map(str::to_string),
                action: action.to_string(),
                project: project.map(str::to_string),
                source: source.map(str::to_string),
                outcome: outcome.to_string(),
                result_count: result_count.map(|count| i64::try_from(count).unwrap_or(i64::MAX)),
                latency_ms: i64::try_from(latency_ms).unwrap_or(i64::MAX),
            },
            max_events,
        );
        Ok(true)
    }

    /// Record count-only secret-scan outcomes without persisting any matched
    /// content, source identity, or token text.
    pub fn record_secret_scan_audit(&self, redacted: usize, skipped: usize) -> Result<()> {
        let max_events = self.audit_max_events();
        for (outcome, count) in [("redacted", redacted), ("skipped", skipped)] {
            if count > 0 {
                self.record_audit(
                    "owner",
                    "ingestion.secret_scan",
                    None,
                    None,
                    outcome,
                    Some(count),
                    0,
                    max_events,
                )?;
            }
        }
        Ok(())
    }

    /// Set the audit retention cap the store applies to audit rows it writes
    /// on its own (memory consolidation and candidate lifecycle events).
    /// Every `record_audit` call also refreshes it with the caller's
    /// configured cap; until then the store uses
    /// [`DEFAULT_AUDIT_MAX_EVENTS`]. `0` disables those rows.
    pub fn configure_audit_limit(&self, max_events: usize) {
        self.audit
            .max_events
            .store(max_events, AtomicOrdering::Release);
    }

    pub(super) fn audit_max_events(&self) -> usize {
        self.audit.max_events.load(AtomicOrdering::Acquire)
    }

    /// Write every buffered audit row now, waiting for the writer only when
    /// rows are queued.
    pub fn flush_audit(&self) -> Result<()> {
        if !self.audit.has_pending() {
            return Ok(());
        }
        let connection = self.writer();
        self.audit.flush_with(&connection, true)
    }

    pub fn audit_events(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        self.flush_audit()?;
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT timestamp,principal,action,project,source,outcome,result_count,latency_ms,user
             FROM audit_events ORDER BY id DESC LIMIT ?1",
        )?;
        statement
            .query_map([i64::try_from(limit.min(500)).unwrap_or(500)], |row| {
                Ok(AuditEvent {
                    timestamp: row.get(0)?,
                    principal: row.get(1)?,
                    action: row.get(2)?,
                    project: row.get(3)?,
                    source: row.get(4)?,
                    outcome: row.get(5)?,
                    result_count: row.get(6)?,
                    latency_ms: row.get(7)?,
                    user: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Return the retained metadata-only audit trail for an operator export.
    ///
    /// The HTTP endpoint intentionally caps responses at 500 rows. Exports
    /// need to preserve the configured retention window instead, so the CLI
    /// applies its own explicit upper bound before calling this method.
    pub fn audit_events_for_export(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        self.flush_audit()?;
        let connection = self.reader();
        let mut statement = connection.prepare(
            "SELECT timestamp,principal,action,project,source,outcome,result_count,latency_ms,user
             FROM audit_events ORDER BY id DESC LIMIT ?1",
        )?;
        let mut events = statement
            .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
                Ok(AuditEvent {
                    timestamp: row.get(0)?,
                    principal: row.get(1)?,
                    action: row.get(2)?,
                    project: row.get(3)?,
                    source: row.get(4)?,
                    outcome: row.get(5)?,
                    result_count: row.get(6)?,
                    latency_ms: row.get(7)?,
                    user: row.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Select the newest retained events like the interactive endpoint,
        // then emit them oldest-first so exports replay chronologically.
        events.reverse();
        Ok(events)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_audit_in_transaction(
    transaction: &Transaction<'_>,
    principal: &str,
    action: &str,
    project: Option<&str>,
    source: Option<&str>,
    outcome: &str,
    result_count: Option<usize>,
    max_events: usize,
) -> bool {
    if max_events == 0 {
        return false;
    }
    if transaction
        .execute(
            "INSERT INTO audit_events(timestamp,principal,action,project,source,outcome,result_count,latency_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,0)",
            params![
                Utc::now().to_rfc3339(), principal, action, project, source, outcome,
                result_count.map(|count| i64::try_from(count).unwrap_or(i64::MAX)),
            ],
        )
        .is_err()
    {
        return false;
    }
    let _ = trim_audit_events(transaction, max_events);
    true
}

/// Keep the newest `max_events` audit rows. Audit ids come from an
/// AUTOINCREMENT key and rows leave only through this trim, so the retained
/// window is a contiguous id range and the trim is an indexed range delete.
fn trim_audit_events(transaction: &Connection, max_events: usize) -> rusqlite::Result<usize> {
    transaction
        .prepare_cached(
            "DELETE FROM audit_events
             WHERE id<=(SELECT MAX(id) FROM audit_events)-?1",
        )?
        .execute([i64::try_from(max_events).unwrap_or(i64::MAX)])
}

/// Interval after which a new audit row triggers a flush attempt.
const AUDIT_FLUSH_INTERVAL: Duration = Duration::from_secs(2);
/// Buffered rows that trigger a flush attempt regardless of age.
const AUDIT_MAX_PENDING: usize = 256;

pub(super) struct AuditRow {
    timestamp: String,
    principal: String,
    user: Option<String>,
    action: String,
    project: Option<String>,
    source: Option<String>,
    outcome: String,
    result_count: Option<i64>,
    latency_ms: i64,
}

struct PendingAudit {
    rows: VecDeque<AuditRow>,
    /// Retention cap of the most recent `record_audit` call.
    max_events: usize,
    since: std::time::Instant,
}

impl RecoverAfterPanic for PendingAudit {
    fn recover_after_panic(&mut self, _name: &'static str) {
        // The queue is only pushed to and drained whole; nothing to repair.
    }
}

/// Buffered audit trail, modelled on the cache-hit ledger.
///
/// Every HTTP/MCP request used to write its audit row through the writer
/// connection: one commit per request, queued behind ingest, and a
/// `data_version` bump that discarded the cached status statistics. Rows now
/// wait in memory and are written in one transaction when
/// [`AUDIT_MAX_PENDING`] rows are queued or [`AUDIT_FLUSH_INTERVAL`] has
/// passed (only if the writer is free right then), before audit reads and
/// backups, and when the last store handle is dropped. The queue never holds
/// more than the configured retention cap, since older rows would be trimmed
/// on write anyway. Rows queued when the process crashes are lost.
pub(super) struct AuditLedger {
    pending: Mutex<PendingAudit>,
    writer: Arc<Mutex<Connection>>,
    /// Configured retention cap; see [`Store::configure_audit_limit`].
    max_events: AtomicUsize,
    /// Set while a flush queued by `record` is pending or running.
    flushing: AtomicBool,
}

/// Audit retention used before any caller supplies its configured cap.
pub const DEFAULT_AUDIT_MAX_EVENTS: usize = 10_000;

impl AuditLedger {
    pub(super) fn new(writer: Arc<Mutex<Connection>>) -> Self {
        Self {
            pending: Mutex::new(PendingAudit {
                rows: VecDeque::new(),
                max_events: usize::MAX,
                since: std::time::Instant::now(),
            }),
            writer,
            max_events: AtomicUsize::new(DEFAULT_AUDIT_MAX_EVENTS),
            flushing: AtomicBool::new(false),
        }
    }

    fn record(self: &Arc<Self>, row: AuditRow, max_events: usize) {
        let due = {
            let mut pending = lock_recovering(&self.pending, "audit ledger");
            pending.max_events = max_events;
            pending.rows.push_back(row);
            while pending.rows.len() > max_events {
                pending.rows.pop_front();
            }
            pending.rows.len() >= AUDIT_MAX_PENDING
                || pending.since.elapsed() >= AUDIT_FLUSH_INTERVAL
        };
        // A request thread only queues the flush: writing up to
        // `AUDIT_MAX_PENDING` rows and trimming the table is a write
        // transaction, which used to run inline on the async worker that
        // happened to record the row. One flush is in flight at a time.
        if due && !self.flushing.swap(true, AtomicOrdering::AcqRel) {
            let ledger = Arc::clone(self);
            super::locking::off_async_worker(move || {
                if let Ok(connection) = ledger.writer.try_lock()
                    && let Err(error) = ledger.flush_with(&connection, false)
                {
                    tracing::warn!(%error, "audit flush failed");
                }
                ledger.flushing.store(false, AtomicOrdering::Release);
            });
        }
    }

    fn has_pending(&self) -> bool {
        !lock_recovering(&self.pending, "audit ledger")
            .rows
            .is_empty()
    }

    #[cfg(test)]
    pub(super) fn pending_len(&self) -> usize {
        lock_recovering(&self.pending, "audit ledger").rows.len()
    }

    /// Write queued rows through the caller's writer connection. A busy
    /// database leaves them queued for the next attempt. With `wait`, the
    /// write honours the normal busy timeout instead of giving up at once:
    /// explicit flushes (before reads, backups and shutdown) must not skip.
    pub(super) fn flush_with(&self, connection: &Connection, wait: bool) -> Result<()> {
        let (rows, max_events) = {
            let mut pending = lock_recovering(&self.pending, "audit ledger");
            pending.since = std::time::Instant::now();
            if pending.rows.is_empty() {
                return Ok(());
            }
            (std::mem::take(&mut pending.rows), pending.max_events)
        };
        let write = || {
            let transaction = connection.unchecked_transaction()?;
            {
                let mut insert = transaction.prepare_cached(
                    "INSERT INTO audit_events(
                       timestamp,principal,action,project,source,outcome,result_count,latency_ms,user)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                )?;
                for row in &rows {
                    insert.execute(params![
                        row.timestamp,
                        row.principal,
                        row.action,
                        row.project,
                        row.source,
                        row.outcome,
                        row.result_count,
                        row.latency_ms,
                        row.user,
                    ])?;
                }
            }
            trim_audit_events(&transaction, max_events)?;
            transaction.commit()
        };
        let written = if wait {
            write().map(Some).map_err(Into::into)
        } else {
            optional_write(connection, write)
        };
        if !matches!(written, Ok(Some(()))) {
            // Busy or failed: put the rows back ahead of anything queued
            // since, still within the retention cap.
            let mut pending = lock_recovering(&self.pending, "audit ledger");
            let newer = std::mem::replace(&mut pending.rows, rows);
            pending.rows.extend(newer);
            let cap = pending.max_events;
            while pending.rows.len() > cap {
                pending.rows.pop_front();
            }
        }
        written.map(|_| ())
    }
}

impl Drop for AuditLedger {
    fn drop(&mut self) {
        let connection = lock_recovering(&self.writer, "store writer");
        let _ = self.flush_with(&connection, true);
    }
}
