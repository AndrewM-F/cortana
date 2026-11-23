use std::{
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{SqliteVectorIndex, Store, embedding_is_compatible, lock_recovering, row_to_chunk};

const DOCTOR_SAMPLE_LIMIT: i64 = 32;
const MAX_DOCTOR_METADATA_BYTES: i64 = 1024;
const MAX_DOCTOR_VECTOR_BYTES: i64 = 1024 * 1024;
const DOCTOR_SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
const DOCTOR_SQLITE_EXECUTION_TIMEOUT: Duration = Duration::from_secs(2);
const DOCTOR_SQLITE_PROGRESS_OPS: i32 = 1000;
const MAX_DOCTOR_INTEGRITY_BYTES: i64 = 128 * 1024 * 1024;
const MAX_DOCTOR_INTEGRITY_VALUE_BYTES: i32 = 1024 * 1024;
const DOCTOR_METADATA_QUERY: &str = "SELECT key,typeof(value),length(CAST(value AS BLOB)),
       CASE WHEN typeof(value)='text' AND length(CAST(value AS BLOB))<=?1 THEN value END
FROM meta WHERE key IN ('corpus_revision','embedding_fingerprint') LIMIT 2";

/// Stable result code for a bounded, read-only store doctor probe.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStoreCode {
    Missing,
    Unreadable,
    MetadataInvalid,
    DimensionMismatch,
    SampleInvalid,
    IntegrityInvalid,
    IntegrityBudgetExceeded,
    IntegrityUnavailable,
    SampleOk,
    TimedOut,
}

/// Result of an optional full SQLite integrity scan.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorIntegrityState {
    NotChecked,
    Passed,
    Failed,
    TimedOut,
}

/// Agreement with an expected fingerprint, without returning the fingerprint itself.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorGenerationState {
    #[default]
    NotChecked,
    Matching,
    Mismatch,
    Unrecorded,
}

/// Safe summary of a read-only bounded SQLite store probe.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DoctorStoreReport {
    pub code: DoctorStoreCode,
    pub sample_limit: usize,
    pub sampled_chunks: Option<usize>,
    pub configured_dimension: Option<usize>,
    pub indexed_dimension: Option<usize>,
    pub corpus_revision: Option<u64>,
    pub full_integrity: DoctorIntegrityState,
    #[serde(default)]
    pub embedding_generation: DoctorGenerationState,
    /// The read-only snapshot proved an unrecorded index safe to initialize.
    #[serde(skip)]
    pub unrecorded_generation_is_empty: bool,
}

/// Open an existing database read-only and validate only small metadata and a
/// fixed sample of stored vectors. SQLite may create WAL/SHM coordination
/// sidecars while opening a live database; no SQL writes, migrations, or
/// fingerprint updates occur, and a full integrity scan is never performed.
pub fn probe_database(path: &Path, configured_dimension: Option<usize>) -> DoctorStoreReport {
    probe_database_with_deadline(
        path,
        configured_dimension,
        Instant::now() + DOCTOR_SQLITE_EXECUTION_TIMEOUT,
        DOCTOR_SQLITE_PROGRESS_OPS,
        false,
        None,
    )
}

pub fn probe_database_integrity(
    path: &Path,
    configured_dimension: Option<usize>,
) -> DoctorStoreReport {
    probe_database_with_deadline(
        path,
        configured_dimension,
        Instant::now() + DOCTOR_SQLITE_EXECUTION_TIMEOUT,
        DOCTOR_SQLITE_PROGRESS_OPS,
        true,
        None,
    )
}

/// Compare generation metadata within the same bounded, read-only integrity snapshot.
pub fn probe_database_integrity_with_generation(
    path: &Path,
    configured_dimension: Option<usize>,
    expected_fingerprint: &str,
) -> DoctorStoreReport {
    probe_database_with_deadline(
        path,
        configured_dimension,
        Instant::now() + DOCTOR_SQLITE_EXECUTION_TIMEOUT,
        DOCTOR_SQLITE_PROGRESS_OPS,
        true,
        Some(expected_fingerprint),
    )
}

fn probe_database_with_deadline(
    path: &Path,
    configured_dimension: Option<usize>,
    deadline: Instant,
    progress_ops: i32,
    full_integrity: bool,
    expected_fingerprint: Option<&str>,
) -> DoctorStoreReport {
    let mut report = doctor_report(
        DoctorStoreCode::Unreadable,
        configured_dimension,
        None,
        None,
        None,
    );
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            report.code = DoctorStoreCode::Missing;
            return report;
        }
        Err(_) => return report,
    };
    if !metadata.file_type().is_file() || metadata.len() == 0 {
        return report;
    }
    let mut header = [0_u8; 16];
    if open_database_header(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_err()
        || &header != b"SQLite format 3\0"
    {
        return report;
    }
    if configured_dimension == Some(0) {
        report.code = DoctorStoreCode::MetadataInvalid;
        return report;
    }
    let canonical_path = match path.canonicalize() {
        Ok(path) => path,
        Err(_) => return report,
    };
    let connection = match Connection::open_with_flags(
        canonical_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ) {
        Ok(connection) => connection,
        Err(_) => return report,
    };
    if connection.busy_timeout(DOCTOR_SQLITE_BUSY_TIMEOUT).is_err() {
        return report;
    }
    let timeout_triggered = Arc::new(AtomicBool::new(false));
    let progress_timeout_triggered = Arc::clone(&timeout_triggered);
    let mut connection = connection;
    if connection
        .progress_handler(
            progress_ops,
            Some(move || {
                let timed_out = Instant::now() >= deadline;
                if timed_out {
                    progress_timeout_triggered.store(true, Ordering::Relaxed);
                }
                timed_out
            }),
        )
        .is_err()
    {
        return report;
    }

    let mut report = match check_read_only_database(
        &connection,
        configured_dimension,
        full_integrity.then_some(deadline),
        expected_fingerprint,
    ) {
        Ok(snapshot) => {
            let mut report = doctor_report(
                DoctorStoreCode::SampleOk,
                configured_dimension,
                snapshot.indexed_dimension,
                Some(snapshot.corpus_revision),
                Some(snapshot.sampled_chunks),
            );
            report.embedding_generation = snapshot.embedding_generation;
            report.unrecorded_generation_is_empty = snapshot.unrecorded_generation_is_empty;
            report
        }
        Err(DoctorProbeFailure::TimedOut) => doctor_report(
            DoctorStoreCode::TimedOut,
            configured_dimension,
            None,
            None,
            None,
        ),
        Err(_) if timeout_triggered.load(Ordering::Relaxed) => doctor_report(
            DoctorStoreCode::TimedOut,
            configured_dimension,
            None,
            None,
            None,
        ),
        Err(DoctorProbeFailure::MetadataInvalid) => doctor_report(
            DoctorStoreCode::MetadataInvalid,
            configured_dimension,
            None,
            None,
            None,
        ),
        Err(DoctorProbeFailure::DimensionMismatch(indexed_dimension)) => doctor_report(
            DoctorStoreCode::DimensionMismatch,
            configured_dimension,
            indexed_dimension,
            None,
            None,
        ),
        Err(DoctorProbeFailure::SampleInvalid(indexed_dimension)) => doctor_report(
            DoctorStoreCode::SampleInvalid,
            configured_dimension,
            indexed_dimension,
            None,
            None,
        ),
        Err(DoctorProbeFailure::IntegrityInvalid) => doctor_report(
            DoctorStoreCode::IntegrityInvalid,
            configured_dimension,
            None,
            None,
            None,
        ),
        Err(DoctorProbeFailure::IntegrityBudgetExceeded) => doctor_report(
            DoctorStoreCode::IntegrityBudgetExceeded,
            configured_dimension,
            None,
            None,
            None,
        ),
        Err(DoctorProbeFailure::IntegrityUnavailable) => doctor_report(
            DoctorStoreCode::IntegrityUnavailable,
            configured_dimension,
            None,
            None,
            None,
        ),
    };
    if full_integrity {
        report.full_integrity = match report.code {
            DoctorStoreCode::SampleOk => DoctorIntegrityState::Passed,
            DoctorStoreCode::IntegrityInvalid => DoctorIntegrityState::Failed,
            DoctorStoreCode::TimedOut => DoctorIntegrityState::TimedOut,
            _ => DoctorIntegrityState::NotChecked,
        };
    }
    report
}

#[cfg(windows)]
// WinBase.h FILE_FLAG_OPEN_REPARSE_POINT value used by Windows OpenOptionsExt.
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

fn open_database_header(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::other("database is not a regular file"));
    }
    Ok(file)
}

fn doctor_report(
    code: DoctorStoreCode,
    configured_dimension: Option<usize>,
    indexed_dimension: Option<usize>,
    corpus_revision: Option<u64>,
    sampled_chunks: Option<usize>,
) -> DoctorStoreReport {
    DoctorStoreReport {
        code,
        sample_limit: DOCTOR_SAMPLE_LIMIT as usize,
        sampled_chunks,
        configured_dimension,
        indexed_dimension,
        corpus_revision,
        full_integrity: DoctorIntegrityState::NotChecked,
        embedding_generation: DoctorGenerationState::NotChecked,
        unrecorded_generation_is_empty: false,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DoctorProbeFailure {
    MetadataInvalid,
    DimensionMismatch(Option<usize>),
    SampleInvalid(Option<usize>),
    IntegrityInvalid,
    IntegrityBudgetExceeded,
    IntegrityUnavailable,
    TimedOut,
}

fn sqlite_probe_failure(
    error: rusqlite::Error,
    fallback: DoctorProbeFailure,
) -> DoctorProbeFailure {
    match error.sqlite_error_code() {
        Some(
            rusqlite::ErrorCode::DatabaseBusy
            | rusqlite::ErrorCode::DatabaseLocked
            | rusqlite::ErrorCode::OperationInterrupted,
        ) => DoctorProbeFailure::TimedOut,
        Some(rusqlite::ErrorCode::TooBig) => DoctorProbeFailure::IntegrityBudgetExceeded,
        _ => fallback,
    }
}

#[derive(Debug, Eq, PartialEq)]
struct DoctorSnapshot {
    corpus_revision: u64,
    indexed_dimension: Option<usize>,
    sampled_chunks: usize,
    embedding_generation: DoctorGenerationState,
    unrecorded_generation_is_empty: bool,
}

fn check_read_only_database(
    connection: &Connection,
    configured_dimension: Option<usize>,
    integrity_deadline: Option<Instant>,
    expected_fingerprint: Option<&str>,
) -> std::result::Result<DoctorSnapshot, DoctorProbeFailure> {
    check_read_only_database_with(
        connection,
        configured_dimension,
        integrity_deadline,
        expected_fingerprint,
        || {},
    )
}

fn check_read_only_database_with(
    connection: &Connection,
    configured_dimension: Option<usize>,
    integrity_deadline: Option<Instant>,
    expected_fingerprint: Option<&str>,
    after_metadata: impl FnOnce(),
) -> std::result::Result<DoctorSnapshot, DoctorProbeFailure> {
    let snapshot = connection
        .unchecked_transaction()
        .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
    let (revision, fingerprint) = read_doctor_metadata(&snapshot)?;
    let embedding_generation = match expected_fingerprint {
        None => DoctorGenerationState::NotChecked,
        Some(expected)
            if expected.trim().is_empty()
                || expected.len() > MAX_DOCTOR_METADATA_BYTES as usize =>
        {
            DoctorGenerationState::NotChecked
        }
        Some(expected) => match fingerprint.as_deref() {
            None => DoctorGenerationState::Unrecorded,
            Some(current) if current == expected => DoctorGenerationState::Matching,
            Some(_) => DoctorGenerationState::Mismatch,
        },
    };
    after_metadata();
    let corpus_revision = revision
        .context("corpus revision missing")
        .and_then(|value| value.parse::<u64>().context("corpus revision invalid"))
        .map_err(|_| DoctorProbeFailure::MetadataInvalid)?;
    let indexed_dimension = fingerprint
        .as_deref()
        .map(recorded_embedding_dimension)
        .transpose()
        .map_err(|_| DoctorProbeFailure::MetadataInvalid)?
        .flatten();
    if let (Some(configured), Some(indexed)) = (configured_dimension, indexed_dimension)
        && configured != indexed
    {
        return Err(DoctorProbeFailure::DimensionMismatch(indexed_dimension));
    }
    let expected_dimension = configured_dimension.or(indexed_dimension);
    let sampled_chunks = read_doctor_vectors(&snapshot, expected_dimension, indexed_dimension)?;
    let unrecorded_generation_is_empty = embedding_generation == DoctorGenerationState::Unrecorded
        && super::embeddings::embedding_generation_has_data(&snapshot)
            .is_ok_and(|populated| !populated);
    if let Some(deadline) = integrity_deadline {
        check_sqlite_integrity(&snapshot, deadline, MAX_DOCTOR_INTEGRITY_BYTES)?;
    }
    Ok(DoctorSnapshot {
        corpus_revision,
        indexed_dimension,
        sampled_chunks,
        embedding_generation,
        unrecorded_generation_is_empty,
    })
}

fn check_sqlite_integrity(
    source: &Connection,
    deadline: Instant,
    max_bytes: i64,
) -> std::result::Result<(), DoctorProbeFailure> {
    use rusqlite::backup::{Backup, StepResult};
    let failure = sqlite_integrity_failure;
    let pages: i64 = source
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .map_err(failure)?;
    let page_size: i64 = source
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .map_err(failure)?;
    if pages < 0
        || page_size <= 0
        || pages
            .checked_mul(page_size)
            .is_none_or(|bytes| bytes > max_bytes)
    {
        return Err(DoctorProbeFailure::IntegrityBudgetExceeded);
    }
    if Instant::now() >= deadline {
        return Err(DoctorProbeFailure::TimedOut);
    }
    // Read-only SQLite handles omit CHECK expressions; validate a private memory copy.
    let mut copy = Connection::open_in_memory().map_err(failure)?;
    copy.set_limit(
        rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH,
        MAX_DOCTOR_INTEGRITY_VALUE_BYTES,
    )
    .map_err(failure)?;
    copy.set_limit(
        rusqlite::limits::Limit::SQLITE_LIMIT_SQL_LENGTH,
        MAX_DOCTOR_INTEGRITY_VALUE_BYTES,
    )
    .map_err(failure)?;
    {
        let backup = Backup::new(source, &mut copy).map_err(failure)?;
        loop {
            if Instant::now() >= deadline {
                return Err(DoctorProbeFailure::TimedOut);
            }
            match backup.step(64).map_err(failure)? {
                StepResult::Done => break,
                StepResult::More => {}
                _ => return Err(DoctorProbeFailure::TimedOut),
            }
        }
    }
    if Instant::now() >= deadline {
        return Err(DoctorProbeFailure::TimedOut);
    }
    copy.progress_handler(
        DOCTOR_SQLITE_PROGRESS_OPS,
        Some(move || Instant::now() >= deadline),
    )
    .map_err(failure)?;
    copy.pragma_update(None, "query_only", true)
        .map_err(failure)?;
    let result: String = copy
        .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
        .map_err(failure)?;
    if result != "ok" {
        return Err(DoctorProbeFailure::IntegrityInvalid);
    }
    let foreign_key_violation = copy
        .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
        .optional()
        .map_err(failure)?;
    if foreign_key_violation.is_some() {
        return Err(DoctorProbeFailure::IntegrityInvalid);
    }
    if Instant::now() >= deadline {
        return Err(DoctorProbeFailure::TimedOut);
    }
    Ok(())
}

fn sqlite_integrity_failure(error: rusqlite::Error) -> DoctorProbeFailure {
    use rusqlite::ErrorCode;
    let fallback = if matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase | ErrorCode::ConstraintViolation)
    ) {
        DoctorProbeFailure::IntegrityInvalid
    } else {
        DoctorProbeFailure::IntegrityUnavailable
    };
    sqlite_probe_failure(error, fallback)
}

fn read_doctor_metadata(
    connection: &Connection,
) -> std::result::Result<(Option<String>, Option<String>), DoctorProbeFailure> {
    let mut statement = connection
        .prepare(DOCTOR_METADATA_QUERY)
        .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
    let mut rows = statement
        .query(params![MAX_DOCTOR_METADATA_BYTES])
        .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
    let mut revision = None;
    let mut fingerprint = None;
    while let Some(row) = rows
        .next()
        .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?
    {
        let key: String = row
            .get(0)
            .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
        let value_type: String = row
            .get(1)
            .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
        let length: Option<i64> = row
            .get(2)
            .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
        let value: Option<String> = row
            .get(3)
            .map_err(|error| sqlite_probe_failure(error, DoctorProbeFailure::MetadataInvalid))?;
        if value_type != "text"
            || length.is_none_or(|length| !(0..=MAX_DOCTOR_METADATA_BYTES).contains(&length))
        {
            return Err(DoctorProbeFailure::MetadataInvalid);
        }
        let value = value.ok_or(DoctorProbeFailure::MetadataInvalid)?;
        match key.as_str() {
            "corpus_revision" => revision = Some(value),
            "embedding_fingerprint" => fingerprint = Some(value),
            _ => return Err(DoctorProbeFailure::MetadataInvalid),
        }
    }
    Ok((revision, fingerprint))
}

fn read_doctor_vectors(
    connection: &Connection,
    expected_dimension: Option<usize>,
    indexed_dimension: Option<usize>,
) -> std::result::Result<usize, DoctorProbeFailure> {
    let sample_invalid = DoctorProbeFailure::SampleInvalid(indexed_dimension);
    let mut statement = SqliteVectorIndex
        .doctor_vector_query(connection)
        .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
    let mut rows = statement
        .query(params![MAX_DOCTOR_VECTOR_BYTES, DOCTOR_SAMPLE_LIMIT])
        .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
    let mut checked = 0;
    while let Some(row) = rows
        .next()
        .map_err(|error| sqlite_probe_failure(error, sample_invalid))?
    {
        let blob_type: String = row
            .get(0)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
        let blob_length: Option<i64> = row
            .get(1)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
        let blob: Option<Vec<u8>> = row
            .get(2)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
        let json_type: String = row
            .get(3)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
        let json_length: Option<i64> = row
            .get(4)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;
        let json: Option<String> = row
            .get(5)
            .map_err(|error| sqlite_probe_failure(error, sample_invalid))?;

        if blob_type != "null" && blob_type != "blob"
            || blob_length.is_some_and(|length| !(0..=MAX_DOCTOR_VECTOR_BYTES).contains(&length))
            || json_type != "text"
            || json_length.is_none_or(|length| !(0..=MAX_DOCTOR_VECTOR_BYTES).contains(&length))
        {
            return Err(sample_invalid);
        }

        let vector = if let Some(blob) = blob {
            let (chunks, remainder) = blob.as_chunks::<4>();
            if !remainder.is_empty() {
                return Err(sample_invalid);
            }
            chunks
                .iter()
                .map(|chunk| f32::from_le_bytes(*chunk))
                .collect()
        } else {
            serde_json::from_str::<Vec<f32>>(&json.ok_or(sample_invalid)?)
                .map_err(|_| sample_invalid)?
        };
        if !embedding_is_compatible(&vector, expected_dimension) {
            return Err(sample_invalid);
        }
        checked += 1;
    }
    Ok(checked)
}

impl Store {
    /// Check store metadata and decode a fixed-size sample of stored chunks.
    /// Full SQLite integrity checks remain available through `integrity_check`.
    pub fn doctor_check(&self, configured_dimension: Option<usize>) -> Result<usize> {
        if let Some(dimension) = configured_dimension {
            anyhow::ensure!(dimension > 0, "configured embedding dimension is zero");
        }

        let connection = lock_recovering(&self.probe_connection, "doctor sample");
        let revision: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key='corpus_revision'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        revision
            .context("database metadata is unavailable")?
            .parse::<u64>()
            .context("database corpus revision is invalid")?;
        let fingerprint: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let fingerprint_dimension = if let Some(fingerprint) = fingerprint.as_deref() {
            recorded_embedding_dimension(fingerprint)?
        } else {
            None
        };
        if let (Some(configured), Some(recorded)) = (configured_dimension, fingerprint_dimension) {
            anyhow::ensure!(
                configured == recorded,
                "configured embedding dimension {configured} differs from the index fingerprint dimension {recorded}"
            );
        }
        let expected_dimension = configured_dimension.or(fingerprint_dimension);

        let mut statement = SqliteVectorIndex.doctor_chunk_query(&connection)?;
        let mut rows = statement.query(params![DOCTOR_SAMPLE_LIMIT])?;
        let mut checked = 0;
        while let Some(row) = rows.next()? {
            let chunk = row_to_chunk(row).context("decode a stored chunk in the doctor sample")?;
            anyhow::ensure!(
                !chunk.id.is_empty(),
                "doctor sample contains a chunk with an empty ID"
            );
            anyhow::ensure!(
                embedding_is_compatible(&chunk.embedding, expected_dimension),
                "doctor sample found an invalid embedding for chunk {} (expected dimension: {})",
                chunk.id,
                expected_dimension
                    .map(|dimension| dimension.to_string())
                    .unwrap_or_else(|| "non-empty finite vector".into())
            );
            checked += 1;
        }
        Ok(checked)
    }
}

fn recorded_embedding_dimension(fingerprint: &str) -> Result<Option<usize>> {
    let provider = fingerprint.split(':').next().unwrap_or_default();
    if provider != "deterministic" && provider != "openai" {
        return Ok(None);
    }
    let dimension = fingerprint
        .rsplit(':')
        .next()
        .context("embedding fingerprint dimension is missing")?
        .parse::<usize>()
        .context("embedding fingerprint dimension is invalid")?;
    anyhow::ensure!(
        dimension > 0,
        "embedding fingerprint dimension must be greater than zero"
    );
    Ok(Some(dimension))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use chrono::Utc;
    use rusqlite::params;
    use tempfile::tempdir;

    use super::*;

    fn store_with_fixture_chunks(
        document_count: usize,
        vector_dimension: usize,
    ) -> (tempfile::TempDir, Store) {
        let directory = tempdir().expect("temporary directory");
        let store = Store::open(&directory.path().join("store.sqlite3")).expect("store");
        store
            .ensure_fingerprint("deterministic:16")
            .expect("embedding fingerprint");
        let updated_at = Utc::now().to_rfc3339();
        let vector = std::iter::repeat_n(1.0_f32.to_le_bytes(), vector_dimension)
            .flatten()
            .collect::<Vec<_>>();
        let mut connection = store.writer();
        let transaction = connection.transaction().expect("fixture transaction");
        {
            let mut insert_document = transaction
                .prepare_cached(
                    "INSERT INTO documents(
                         id,source,source_id,title,uri,content_hash,updated_at,project,
                         acl_json,metadata_json,content
                     ) VALUES(?1,'test',?2,?2,NULL,'hash',?3,'fixture','[]','{}',?4)",
                )
                .expect("document insert statement");
            let mut insert_chunk = transaction
                .prepare_cached(
                    "INSERT INTO chunks(
                         id,document_id,ordinal,content,embedding_blob
                     ) VALUES(?1,?2,0,'fixture chunk',?3)",
                )
                .expect("chunk insert statement");
            for index in 0..document_count {
                let document_id = format!("document-{index}");
                insert_document
                    .execute(params![
                        document_id,
                        format!("source-{index}"),
                        updated_at,
                        "fixture body"
                    ])
                    .expect("fixture document");
                insert_chunk
                    .execute(params![format!("chunk-{index}"), document_id, vector])
                    .expect("fixture chunk");
            }
        }
        transaction.commit().expect("fixture commit");
        drop(connection);
        (directory, store)
    }

    #[test]
    fn doctor_compares_complete_embedding_generations_without_recording_or_exposing_them() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let path = directory.path().join("store.sqlite3");
        let current = "openai:http://127.0.0.1:6999/v1:synthetic-private-generation-a:16";
        let different = "openai:http://127.0.0.1:6999/v1:synthetic-private-generation-b:16";
        store
            .writer()
            .execute(
                "UPDATE meta SET value=?1 WHERE key='embedding_fingerprint'",
                [current],
            )
            .unwrap();
        let matching = probe_database_integrity_with_generation(&path, Some(16), current);
        assert_eq!(matching.code, DoctorStoreCode::SampleOk);
        assert_eq!(
            matching.embedding_generation,
            DoctorGenerationState::Matching
        );
        assert!(
            !serde_json::to_string(&matching)
                .unwrap()
                .contains("synthetic-private-generation")
        );
        let mut previous_report = serde_json::to_value(&matching).unwrap();
        previous_report
            .as_object_mut()
            .unwrap()
            .remove("embedding_generation");
        let previous_report: DoctorStoreReport = serde_json::from_value(previous_report).unwrap();
        assert_eq!(
            previous_report.embedding_generation,
            DoctorGenerationState::NotChecked
        );
        for invalid in [
            String::new(),
            " ".into(),
            "x".repeat(MAX_DOCTOR_METADATA_BYTES as usize + 1),
        ] {
            assert_eq!(
                probe_database_integrity_with_generation(&path, Some(16), &invalid)
                    .embedding_generation,
                DoctorGenerationState::NotChecked
            );
        }
        let mismatch = probe_database_integrity_with_generation(&path, Some(16), different);
        assert_eq!(mismatch.code, DoctorStoreCode::SampleOk);
        assert_eq!(
            mismatch.embedding_generation,
            DoctorGenerationState::Mismatch
        );
        let recorded: String = store
            .writer()
            .query_row(
                "SELECT value FROM meta WHERE key='embedding_fingerprint'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recorded, current);
        store
            .writer()
            .execute("DELETE FROM meta WHERE key='embedding_fingerprint'", [])
            .unwrap();
        let unrecorded = probe_database_integrity_with_generation(&path, Some(16), current);
        assert_eq!(
            unrecorded.embedding_generation,
            DoctorGenerationState::Unrecorded
        );
        assert_eq!(store.stats().unwrap().embedding_fingerprint, None);
        assert_eq!(store.stats().unwrap().documents, 1);
    }

    #[test]
    fn doctor_generation_probe_does_not_initialize_a_missing_database() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("missing.sqlite3");
        let report = probe_database_integrity_with_generation(&path, Some(16), "synthetic:16");
        assert_eq!(report.code, DoctorStoreCode::Missing);
        assert_eq!(
            report.embedding_generation,
            DoctorGenerationState::NotChecked
        );
        assert!(!path.exists());
    }

    #[test]
    fn read_only_doctor_probe_reports_missing_without_creating_a_database() {
        let directory = tempdir().expect("temporary directory");
        let database = directory.path().join("missing.sqlite3");

        let report = probe_database(&database, Some(16));

        assert_eq!(report.code, DoctorStoreCode::Missing);
        assert_eq!(report.sample_limit, DOCTOR_SAMPLE_LIMIT as usize);
        assert_eq!(report.full_integrity, DoctorIntegrityState::NotChecked);
        assert_eq!(report.sampled_chunks, None);
        assert!(!database.exists());
    }

    #[test]
    fn full_doctor_probe_checks_integrity_without_changing_database_bytes() {
        let (directory, store) = store_with_fixture_chunks(3, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let before = std::fs::read(&database).unwrap();
        let modified = std::fs::metadata(&database).unwrap().modified().unwrap();
        let report = probe_database_integrity(&database, Some(16));
        assert_eq!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(
            serde_json::to_value(report.full_integrity).unwrap(),
            "passed"
        );
        assert_eq!(std::fs::read(&database).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&database).unwrap().modified().unwrap(),
            modified
        );
    }

    #[test]
    fn full_doctor_probe_finds_constraint_corruption_outside_the_vector_sample() {
        let (directory, store) = store_with_fixture_chunks(3, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE synthetic_integrity_fixture(value INTEGER CHECK(value > 0));
            PRAGMA ignore_check_constraints=ON;
            INSERT INTO synthetic_integrity_fixture VALUES(-1);
            PRAGMA ignore_check_constraints=OFF;",
            )
            .unwrap();
        let integrity: String = connection
            .query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))
            .unwrap();
        assert_ne!(
            integrity, "ok",
            "fixture must contain a real SQLite integrity failure"
        );
        drop(connection);
        assert_eq!(
            probe_database(&database, Some(16)).code,
            DoctorStoreCode::SampleOk
        );
        let report = probe_database_integrity(&database, Some(16));
        assert_ne!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(
            serde_json::to_value(report.full_integrity).unwrap(),
            "failed"
        );
    }

    #[test]
    fn full_doctor_probe_rejects_foreign_key_violations() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys=OFF;
            CREATE TABLE synthetic_parent(id INTEGER PRIMARY KEY);
            CREATE TABLE synthetic_child(parent_id INTEGER REFERENCES synthetic_parent(id));
            INSERT INTO synthetic_child VALUES(99);",
            )
            .unwrap();
        drop(connection);
        let report = probe_database_integrity(&database, Some(16));
        assert_eq!(report.code, DoctorStoreCode::IntegrityInvalid);
        assert_eq!(report.full_integrity, DoctorIntegrityState::Failed);
    }

    #[test]
    fn full_doctor_probe_bounds_values_created_by_constraint_expressions() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let connection = Connection::open(&database).unwrap();
        connection.execute_batch("CREATE TABLE synthetic_checker_allocation(value INTEGER CHECK(length(zeroblob(2097152)) > 0)); INSERT INTO synthetic_checker_allocation VALUES(1);").unwrap();
        drop(connection);
        let report = probe_database_integrity(&database, Some(16));
        assert_eq!(report.code, DoctorStoreCode::IntegrityBudgetExceeded);
        assert_eq!(report.full_integrity, DoctorIntegrityState::NotChecked);
    }

    #[test]
    fn full_doctor_probe_does_not_misreport_operational_failures_as_corruption() {
        use rusqlite::ffi;
        for (raw, expected) in [
            (ffi::SQLITE_NOMEM, DoctorProbeFailure::IntegrityUnavailable),
            (ffi::SQLITE_IOERR, DoctorProbeFailure::IntegrityUnavailable),
            (ffi::SQLITE_ERROR, DoctorProbeFailure::IntegrityUnavailable),
            (ffi::SQLITE_CORRUPT, DoctorProbeFailure::IntegrityInvalid),
            (ffi::SQLITE_NOTADB, DoctorProbeFailure::IntegrityInvalid),
            (ffi::SQLITE_CONSTRAINT, DoctorProbeFailure::IntegrityInvalid),
            (
                ffi::SQLITE_TOOBIG,
                DoctorProbeFailure::IntegrityBudgetExceeded,
            ),
            (ffi::SQLITE_BUSY, DoctorProbeFailure::TimedOut),
            (ffi::SQLITE_LOCKED, DoctorProbeFailure::TimedOut),
            (ffi::SQLITE_INTERRUPT, DoctorProbeFailure::TimedOut),
        ] {
            let error = rusqlite::Error::SqliteFailure(ffi::Error::new(raw), None);
            assert_eq!(sqlite_integrity_failure(error), expected);
        }
    }

    #[test]
    fn full_doctor_probe_supports_nondefault_page_sizes() {
        let directory = tempdir().unwrap();
        let database = directory.path().join("store.sqlite3");
        let connection = Connection::open(&database).unwrap();
        connection
            .execute_batch("PRAGMA page_size=8192; CREATE TABLE synthetic_seed(value INTEGER);")
            .unwrap();
        drop(connection);
        let store = Store::open(&database).unwrap();
        store.ensure_fingerprint("deterministic:16").unwrap();
        drop(store);
        let report = probe_database_integrity(&database, Some(16));
        assert_eq!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(report.full_integrity, DoctorIntegrityState::Passed);
    }

    #[test]
    fn full_doctor_probe_cannot_pass_an_exhausted_size_or_time_budget() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let connection =
            Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert!(matches!(
            check_sqlite_integrity(&connection, Instant::now() + Duration::from_secs(2), 1),
            Err(DoctorProbeFailure::IntegrityBudgetExceeded)
        ));
        assert!(matches!(
            check_sqlite_integrity(
                &connection,
                Instant::now() - Duration::from_secs(1),
                MAX_DOCTOR_INTEGRITY_BYTES
            ),
            Err(DoctorProbeFailure::TimedOut)
        ));
        drop(connection);
        let report = probe_database_with_deadline(
            &database,
            Some(16),
            Instant::now() - Duration::from_secs(1),
            1,
            true,
            Some("deterministic:16"),
        );
        assert_eq!(report.code, DoctorStoreCode::TimedOut);
        assert_eq!(report.full_integrity, DoctorIntegrityState::TimedOut);
    }

    #[test]
    fn full_doctor_probe_keeps_integrity_in_the_metadata_snapshot() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        store.writer().execute_batch("CREATE TABLE synthetic_integrity_fixture(value INTEGER CHECK(value > 0)); INSERT INTO synthetic_integrity_fixture VALUES(1);").unwrap();
        let connection =
            Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        check_read_only_database_with(
            &connection,
            Some(16),
            Some(Instant::now() + Duration::from_secs(2)),
            Some("deterministic:16"),
            || {
                store
                    .writer()
                    .execute_batch(
                        "PRAGMA ignore_check_constraints=ON;
                INSERT INTO synthetic_integrity_fixture VALUES(-1);
                PRAGMA ignore_check_constraints=OFF;",
                    )
                    .unwrap();
            },
        )
        .expect("the pinned snapshot predates the corrupt concurrent write");
        drop(connection);
        assert_eq!(
            probe_database_integrity(&database, Some(16)).code,
            DoctorStoreCode::IntegrityInvalid
        );
        drop(store);
    }

    #[test]
    fn read_only_doctor_probe_leaves_existing_database_bytes_and_metadata_unchanged() {
        let (directory, store) = store_with_fixture_chunks(3, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let before_bytes = std::fs::read(&database).expect("read fixture database");
        let before_metadata = std::fs::metadata(&database).expect("fixture metadata");
        let before_modified = before_metadata
            .modified()
            .expect("fixture modification time");

        let report = probe_database(&database, Some(16));

        let after_bytes = std::fs::read(&database).expect("read probed database");
        let after_metadata = std::fs::metadata(&database).expect("probed metadata");
        assert_eq!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(report.sampled_chunks, Some(3));
        assert_eq!(after_bytes, before_bytes);
        assert_eq!(after_metadata.len(), before_metadata.len());
        assert_eq!(
            after_metadata.modified().expect("modification time"),
            before_modified
        );
    }

    #[test]
    fn read_only_doctor_probe_sanitizes_invalid_database_and_metadata_states() {
        let directory = tempdir().expect("temporary directory");
        let invalid_sqlite = directory.path().join("not-sqlite.db");
        std::fs::write(&invalid_sqlite, b"not a sqlite database").expect("write fixture");
        assert_eq!(
            probe_database(&invalid_sqlite, None).code,
            DoctorStoreCode::Unreadable
        );

        let metadata_database = directory.path().join("unknown-schema.db");
        let connection = Connection::open(&metadata_database).expect("create empty fixture");
        connection
            .execute_batch("CREATE TABLE future_schema(value TEXT);")
            .expect("create unknown schema");
        drop(connection);
        let report = probe_database(&metadata_database, Some(16));
        assert_eq!(report.code, DoctorStoreCode::MetadataInvalid);
        assert_eq!(report.sampled_chunks, None);
        assert_eq!(report.indexed_dimension, None);
    }

    #[test]
    fn read_only_doctor_probe_returns_stable_dimension_and_sample_failures() {
        let (dimension_directory, dimension_store) = store_with_fixture_chunks(1, 16);
        let dimension_database = dimension_directory.path().join("store.sqlite3");
        drop(dimension_store);
        let report = probe_database(&dimension_database, Some(8));
        assert_eq!(report.code, DoctorStoreCode::DimensionMismatch);
        assert_eq!(report.configured_dimension, Some(8));
        assert_eq!(report.indexed_dimension, Some(16));
        assert_eq!(report.sampled_chunks, None);

        let (sample_directory, sample_store) = store_with_fixture_chunks(1, 16);
        sample_store
            .writer()
            .execute(
                "UPDATE chunks SET embedding_blob=X'01' WHERE id='chunk-0'",
                [],
            )
            .expect("corrupt fixture vector");
        let sample_database = sample_directory.path().join("store.sqlite3");
        drop(sample_store);
        let report = probe_database(&sample_database, None);
        assert_eq!(report.code, DoctorStoreCode::SampleInvalid);
        assert_eq!(report.indexed_dimension, Some(16));
        assert_eq!(report.sampled_chunks, None);
    }

    #[test]
    fn read_only_doctor_probe_rejects_oversized_vector_payload_before_loading_it() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        store
            .writer()
            .execute(
                "UPDATE chunks SET embedding_blob=?1 WHERE id='chunk-0'",
                params![vec![0_u8; MAX_DOCTOR_VECTOR_BYTES as usize + 1]],
            )
            .expect("write oversized fixture blob");
        let database = directory.path().join("store.sqlite3");
        drop(store);

        let report = probe_database(&database, None);

        assert_eq!(report.code, DoctorStoreCode::SampleInvalid);
        assert_eq!(report.sample_limit, DOCTOR_SAMPLE_LIMIT as usize);
        assert_eq!(report.full_integrity, DoctorIntegrityState::NotChecked);
        let legacy = Connection::open(&database).expect("legacy fixture connection");
        legacy
            .execute(
                "ALTER TABLE chunks ADD COLUMN embedding_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .expect("restore the legacy JSON column");
        legacy
            .execute(
                "UPDATE chunks SET embedding_blob=?1,embedding_json=?2 WHERE id='chunk-0'",
                params![
                    [1.0_f32; 16]
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                        .collect::<Vec<_>>(),
                    "x".repeat(MAX_DOCTOR_VECTOR_BYTES as usize + 1),
                ],
            )
            .expect("write oversized fixture JSON");
        drop(legacy);
        assert_eq!(
            probe_database(&database, None).code,
            DoctorStoreCode::SampleInvalid
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_only_doctor_probe_rejects_database_symlinks() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let canonical_directory = directory
            .path()
            .canonicalize()
            .expect("canonical fixture dir");
        let database = canonical_directory.join("store.sqlite3");
        drop(store);
        let link = canonical_directory.join("store-link.sqlite3");
        std::os::unix::fs::symlink(&database, &link).expect("create database symlink");

        assert!(open_database_header(&link).is_err());
        assert!(
            Connection::open_with_flags(
                &link,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .is_err()
        );
        assert_eq!(
            probe_database(&link, Some(16)).code,
            DoctorStoreCode::Unreadable
        );
    }

    #[test]
    fn read_only_doctor_probe_reads_committed_metadata_from_an_active_wal() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        store
            .writer()
            .execute("UPDATE meta SET value='42' WHERE key='corpus_revision'", [])
            .expect("commit fixture revision to WAL");
        let wal = directory.path().join("store.sqlite3-wal");
        assert!(wal.exists(), "fixture should retain its active WAL");

        let report = probe_database(&database, Some(16));

        assert_eq!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(report.corpus_revision, Some(42));
        assert_eq!(report.indexed_dimension, Some(16));
        drop(store);
    }

    #[test]
    fn read_only_doctor_probe_uses_one_snapshot_across_metadata_and_sample() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        store
            .writer()
            .execute("UPDATE meta SET value='42' WHERE key='corpus_revision'", [])
            .expect("commit initial metadata to WAL");
        let canonical_database = database.canonicalize().expect("canonical database");
        let connection = Connection::open_with_flags(
            canonical_database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .expect("open read-only test connection");

        let report = check_read_only_database_with(
            &connection,
            Some(16),
            None,
            Some("deterministic:16"),
            || {
                store
                    .writer()
                    .execute_batch(
                        "UPDATE meta SET value='84' WHERE key='corpus_revision';
                     UPDATE meta SET value='deterministic:8' WHERE key='embedding_fingerprint';",
                    )
                    .expect("commit a concurrent metadata change");
            },
        )
        .expect("probe a consistent read snapshot");

        assert_eq!(
            report,
            DoctorSnapshot {
                corpus_revision: 42,
                indexed_dimension: Some(16),
                sampled_chunks: 1,
                embedding_generation: DoctorGenerationState::Matching,
                unrecorded_generation_is_empty: false,
            }
        );
        let writer = store.writer();
        let latest_revision: String = writer
            .query_row(
                "SELECT value FROM meta WHERE key='corpus_revision'",
                [],
                |row| row.get(0),
            )
            .expect("latest corpus revision");
        assert_eq!(latest_revision, "84");
        drop(writer);
        drop(connection);
        drop(store);
    }

    #[test]
    fn read_only_doctor_probe_reports_a_deterministic_sqlite_vm_timeout() {
        let (directory, store) = store_with_fixture_chunks(1, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);

        let report = probe_database_with_deadline(
            &database,
            Some(16),
            Instant::now() - Duration::from_secs(1),
            1,
            false,
            Some("deterministic:16"),
        );

        assert_eq!(report.code, DoctorStoreCode::TimedOut);
        assert_eq!(report.sampled_chunks, None);
        assert_eq!(report.corpus_revision, None);
        assert_eq!(
            report.embedding_generation,
            DoctorGenerationState::NotChecked
        );
    }

    #[test]
    fn doctor_sample_decodes_only_a_bounded_part_of_a_sixteen_thousand_document_fixture() {
        let (_directory, store) = store_with_fixture_chunks(16_000, 16);
        let started = Instant::now();

        let checked = store.doctor_check(Some(16)).expect("doctor sample");

        assert_eq!(checked, DOCTOR_SAMPLE_LIMIT as usize);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded doctor sample took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn read_only_doctor_probe_samples_at_most_thirty_two_rows_from_large_store() {
        let (directory, store) = store_with_fixture_chunks(16_000, 16);
        let database = directory.path().join("store.sqlite3");
        drop(store);
        let started = Instant::now();

        let report = probe_database(&database, Some(16));

        assert_eq!(report.code, DoctorStoreCode::SampleOk);
        assert_eq!(report.sample_limit, DOCTOR_SAMPLE_LIMIT as usize);
        assert_eq!(report.sampled_chunks, Some(DOCTOR_SAMPLE_LIMIT as usize));
        assert_eq!(report.full_integrity, DoctorIntegrityState::NotChecked);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn doctor_sample_checks_vector_dimensions_from_known_fingerprint_metadata() {
        let (_directory, store) = store_with_fixture_chunks(1, 2);

        let error = store
            .doctor_check(None)
            .expect_err("sample vector dimension must match the stored fingerprint");

        assert!(error.to_string().contains("invalid embedding"));
    }

    #[test]
    fn doctor_sample_rejects_a_corrupt_encoded_vector() {
        let (_directory, store) = store_with_fixture_chunks(1, 16);
        store
            .writer()
            .execute(
                "UPDATE chunks SET embedding_blob=X'01' WHERE id='chunk-0'",
                [],
            )
            .expect("corrupt fixture vector");

        let error = store
            .doctor_check(None)
            .expect_err("sample vector decoder must reject malformed bytes");

        assert!(format!("{error:#}").contains("divisible by four"));
    }

    #[test]
    fn doctor_sample_rejects_an_invalid_corpus_revision() {
        let (_directory, store) = store_with_fixture_chunks(0, 16);
        store
            .writer()
            .execute(
                "UPDATE meta SET value='invalid' WHERE key='corpus_revision'",
                [],
            )
            .expect("corrupt corpus revision");

        let error = store
            .doctor_check(None)
            .expect_err("corpus revision must be an integer");

        assert!(
            error
                .to_string()
                .contains("database corpus revision is invalid")
        );
    }
}
