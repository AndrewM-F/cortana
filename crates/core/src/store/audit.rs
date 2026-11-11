use super::*;

impl Store {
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
        if max_events == 0 {
            return Ok(false);
        }
        let connection = self.connection.lock().expect("store lock poisoned");
        let Some(_) = optional_write(&connection, || {
            connection.execute(
                "INSERT INTO audit_events(
                   timestamp,principal,action,project,source,outcome,result_count,latency_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    Utc::now().to_rfc3339(),
                    principal,
                    action,
                    project,
                    source,
                    outcome,
                    result_count.map(|count| i64::try_from(count).unwrap_or(i64::MAX)),
                    i64::try_from(latency_ms).unwrap_or(i64::MAX),
                ],
            )
        })?
        else {
            return Ok(false);
        };
        optional_write(&connection, || {
            connection.execute(
                "DELETE FROM audit_events WHERE id IN (
                   SELECT id FROM audit_events ORDER BY id DESC LIMIT -1 OFFSET ?1
                 )",
                [i64::try_from(max_events).unwrap_or(i64::MAX)],
            )
        })?;
        Ok(true)
    }

    pub fn audit_events(&self, limit: usize) -> Result<Vec<AuditEvent>> {
        let connection = self.connection.lock().expect("store lock poisoned");
        let mut statement = connection.prepare(
            "SELECT timestamp,principal,action,project,source,outcome,result_count,latency_ms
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
        let connection = self.connection.lock().expect("store lock poisoned");
        let mut statement = connection.prepare(
            "SELECT timestamp,principal,action,project,source,outcome,result_count,latency_ms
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
    let _ = transaction.execute(
        "DELETE FROM audit_events WHERE id IN (
           SELECT id FROM audit_events ORDER BY id DESC LIMIT -1 OFFSET ?1
         )",
        [i64::try_from(max_events).unwrap_or(i64::MAX)],
    );
    true
}
