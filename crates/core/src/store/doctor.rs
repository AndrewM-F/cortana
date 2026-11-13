use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};

use super::{Store, embedding_is_compatible, lock_recovering, row_to_chunk};

const DOCTOR_SAMPLE_LIMIT: i64 = 32;
const DOCTOR_SAMPLE_QUERY: &str = "SELECT c.id,d.source,d.source_id,d.title,d.uri,c.content,
       d.acl_json,c.embedding_blob,c.embedding_json,d.updated_at,c.strategy,c.parent_key,
       c.previous_key,c.next_key,d.metadata_json
FROM chunks c LEFT JOIN documents d ON d.id=c.document_id
ORDER BY c.rowid LIMIT ?1";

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

        let mut statement = connection.prepare_cached(DOCTOR_SAMPLE_QUERY)?;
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
                         id,document_id,ordinal,content,embedding_json,embedding_blob
                     ) VALUES(?1,?2,0,'fixture chunk','[]',?3)",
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
