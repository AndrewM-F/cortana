//! Opt-in in-memory copy of the vector scan's inputs.
//!
//! The vector scan steps every `chunk_vectors` row in scope through SQLite
//! and reads every document's scope and ACL from the scope index. With the
//! cache on, the first search loads both into flat arrays (the int8 vectors
//! with their norms, and each document's interned project, source and ACL)
//! and later searches scan memory instead. Exact rescoring still reads the
//! few hundred candidates' `f32` vectors from SQLite in the search's own
//! snapshot, so the cache never decides a final score.
//!
//! A snapshot is keyed by values every writer changes with the vectors or
//! the documents they belong to, in this process or another: the corpus
//! revision, the embedding generation, the highest chunk, vector and
//! document rowids, and whether any vector is pending quantization. Each
//! search reads the key in its read transaction; a different key drops the
//! snapshot and reloads it in that same transaction. A snapshot nobody
//! searched for the idle period is released by a background thread.

use std::sync::{TryLockError, Weak};
use std::time::Instant;

use super::*;

/// The default idle period after which a loaded cache is released.
pub const DEFAULT_VECTOR_CACHE_IDLE: Duration = Duration::from_secs(600);

/// A row's document is NULL in `chunk_vectors`.
const NO_DOCUMENT: u32 = u32::MAX;
/// A row's document rowid names no document (a stale row).
const UNKNOWN_DOCUMENT: u32 = u32::MAX - 1;

pub(super) struct VectorCache {
    enabled: AtomicBool,
    state: Mutex<CacheState>,
    /// Held while one search loads a snapshot; concurrent searches scan
    /// SQLite meanwhile instead of waiting.
    loading: Mutex<()>,
}

struct CacheState {
    snapshot: Option<Arc<VectorSnapshot>>,
    idle: Duration,
    last_used: Instant,
    reaper_running: bool,
}

impl RecoverAfterPanic for CacheState {
    fn recover_after_panic(&mut self, _name: &'static str) {
        // Only an optimisation: start over.
        self.snapshot = None;
    }
}

/// Everything that changes when the vectors or their documents change.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotKey {
    corpus_revision: Option<String>,
    embedding_fingerprint: Option<String>,
    max_chunk_rowid: Option<i64>,
    max_vector_rowid: Option<i64>,
    max_document_rowid: Option<i64>,
    pending_vectors: bool,
}

/// (chunk rowid, dense document index, a quantized vector of another
/// dimension, or `None` for a row that is always rescored).
type IrregularRow = (i64, u32, Option<Box<[u8]>>);

pub(super) struct VectorSnapshot {
    key: SnapshotKey,
    /// Document rowid to dense document index.
    document_index: HashMap<i64, u32>,
    document_project: Vec<u32>,
    document_source: Vec<u32>,
    document_acl: Vec<u32>,
    projects: HashMap<String, u32>,
    sources: HashMap<String, u32>,
    /// Each distinct ACL, parsed; `None` when it does not parse.
    acls: Vec<Option<Vec<String>>>,
    /// The dimension of `quantized`'s rows.
    dimension: usize,
    /// (chunk rowid, dense document index) of rows quantized at `dimension`.
    rows: Vec<(i64, u32)>,
    quantized: Vec<i8>,
    /// Each row's squared norm, summed as the scan sums it.
    norms: Vec<f32>,
    /// Rows without a vector of `dimension`: pending, unquantizable, or of
    /// another dimension (kept as stored).
    irregular: Vec<IrregularRow>,
    resident_bytes: usize,
}

impl VectorCache {
    pub(super) fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            state: Mutex::new(CacheState {
                snapshot: None,
                idle: DEFAULT_VECTOR_CACHE_IDLE,
                last_used: Instant::now(),
                reaper_running: false,
            }),
            loading: Mutex::new(()),
        }
    }

    pub(super) fn configure(&self, enabled: bool, idle: Duration) {
        let mut state = lock_recovering(&self.state, "vector cache");
        state.idle = idle;
        self.enabled.store(enabled, AtomicOrdering::Release);
        if !enabled {
            state.snapshot = None;
        }
    }

    pub(super) fn invalidate(&self) {
        lock_recovering(&self.state, "vector cache").snapshot = None;
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled.load(AtomicOrdering::Acquire)
    }

    pub(super) fn resident_bytes(&self) -> usize {
        lock_recovering(&self.state, "vector cache")
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.resident_bytes)
    }

    /// The snapshot matching `connection`'s read transaction, loading it
    /// when there is none or the store changed. `None` while another search
    /// is loading one.
    pub(super) fn snapshot(
        self: &Arc<Self>,
        connection: &Connection,
    ) -> Result<Option<Arc<VectorSnapshot>>> {
        let key = SnapshotKey::read(connection)?;
        {
            let mut state = lock_recovering(&self.state, "vector cache");
            state.last_used = Instant::now();
            match &state.snapshot {
                Some(snapshot) if snapshot.key == key => return Ok(Some(Arc::clone(snapshot))),
                // Stale: release it before loading its replacement.
                Some(_) => state.snapshot = None,
                None => {}
            }
        }
        let _loading = match self.loading.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(None),
        };
        let snapshot = Arc::new(VectorSnapshot::load(connection, key)?);
        if !self.enabled() {
            return Ok(Some(snapshot));
        }
        let mut state = lock_recovering(&self.state, "vector cache");
        state.snapshot = Some(Arc::clone(&snapshot));
        state.last_used = Instant::now();
        if !state.reaper_running {
            state.reaper_running = self.spawn_reaper();
        }
        Ok(Some(snapshot))
    }

    /// Start the thread that releases the snapshot after the idle period.
    /// It exits once it released it or the store is dropped.
    fn spawn_reaper(self: &Arc<Self>) -> bool {
        let cache = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("cortana-vector-cache".into())
            .spawn(move || reap_when_idle(&cache));
        if let Err(error) = &spawned {
            tracing::warn!(%error, "could not start the vector cache idle timer");
        }
        spawned.is_ok()
    }

    #[cfg(test)]
    pub(super) fn is_loaded(&self) -> bool {
        lock_recovering(&self.state, "vector cache")
            .snapshot
            .is_some()
    }
}

fn reap_when_idle(cache: &Weak<VectorCache>) {
    loop {
        let wait = {
            let Some(cache) = cache.upgrade() else {
                return;
            };
            let mut state = lock_recovering(&cache.state, "vector cache");
            let idle = state.idle;
            let elapsed = state.last_used.elapsed();
            if state.snapshot.is_none() || elapsed >= idle {
                state.snapshot = None;
                state.reaper_running = false;
                return;
            }
            idle - elapsed
        };
        std::thread::sleep(wait);
    }
}

impl SnapshotKey {
    fn read(connection: &Connection) -> Result<Self> {
        Ok(connection
            .prepare_cached(
                "SELECT (SELECT value FROM meta WHERE key='corpus_revision'),
                        (SELECT value FROM meta WHERE key='embedding_fingerprint'),
                        (SELECT max(rowid) FROM chunks),
                        (SELECT max(chunk_rowid) FROM chunk_vectors),
                        (SELECT max(rowid) FROM documents),
                        EXISTS(SELECT 1 FROM chunk_vectors WHERE quantized IS NULL)",
            )?
            .query_row([], |row| {
                Ok(Self {
                    corpus_revision: row.get(0)?,
                    embedding_fingerprint: row.get(1)?,
                    max_chunk_rowid: row.get(2)?,
                    max_vector_rowid: row.get(3)?,
                    max_document_rowid: row.get(4)?,
                    pending_vectors: row.get(5)?,
                })
            })?)
    }
}

fn intern(table: &mut HashMap<String, u32>, value: &str) -> u32 {
    if let Some(id) = table.get(value) {
        return *id;
    }
    let id = u32::try_from(table.len()).unwrap_or(u32::MAX);
    table.insert(value.to_owned(), id);
    id
}

impl VectorSnapshot {
    fn load(connection: &Connection, key: SnapshotKey) -> Result<Self> {
        let mut document_index = HashMap::new();
        let mut document_project = Vec::new();
        let mut document_source = Vec::new();
        let mut document_acl = Vec::new();
        let mut projects = HashMap::new();
        let mut sources = HashMap::new();
        let mut acl_ids = HashMap::new();
        let mut acls = Vec::new();
        {
            let mut statement =
                connection.prepare("SELECT rowid,project,source,acl_json FROM documents")?;
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let index = u32::try_from(document_project.len())
                    .ok()
                    .filter(|index| *index < UNKNOWN_DOCUMENT)
                    .context("too many documents for the vector cache")?;
                document_index.insert(row.get::<_, i64>(0)?, index);
                document_project.push(intern(&mut projects, row.get_ref(1)?.as_str()?));
                document_source.push(intern(&mut sources, row.get_ref(2)?.as_str()?));
                let acl_json = row.get_ref(3)?.as_str()?;
                let before = acl_ids.len();
                let acl = intern(&mut acl_ids, acl_json);
                if acl_ids.len() > before {
                    acls.push(serde_json::from_str::<Vec<String>>(acl_json).ok());
                }
                document_acl.push(acl);
            }
        }
        let mut dimension = 0;
        let mut rows = Vec::new();
        let mut quantized = Vec::new();
        let mut norms = Vec::new();
        let mut irregular: Vec<IrregularRow> = Vec::new();
        {
            let mut statement = connection
                .prepare("SELECT chunk_rowid,document_rowid,quantized FROM chunk_vectors")?;
            let mut result = statement.query([])?;
            let mut zeros = Vec::new();
            while let Some(row) = result.next()? {
                let chunk_rowid: i64 = row.get(0)?;
                let document = match row.get::<_, Option<i64>>(1)? {
                    None => NO_DOCUMENT,
                    Some(rowid) => document_index
                        .get(&rowid)
                        .copied()
                        .unwrap_or(UNKNOWN_DOCUMENT),
                };
                match row.get_ref(2)? {
                    ValueRef::Blob(blob) if !blob.is_empty() => {
                        if dimension == 0 {
                            dimension = blob.len();
                            zeros = vec![0.0_f32; dimension];
                        }
                        if blob.len() == dimension {
                            rows.push((chunk_rowid, document));
                            quantized.extend(blob.iter().map(|value| *value as i8));
                            // The scan's own lanes, so the score is bit-identical.
                            norms.push(quantized_norm(&zeros, blob));
                        } else {
                            irregular.push((chunk_rowid, document, Some(blob.into())));
                        }
                    }
                    _ => irregular.push((chunk_rowid, document, None)),
                }
            }
        }
        let resident_bytes = document_index.capacity() * (8 + 4 + 8)
            + document_project.capacity() * 4 * 3
            + projects
                .keys()
                .chain(sources.keys())
                .map(|key: &String| key.len() + 32)
                .sum::<usize>()
            + acl_ids.keys().map(|key| 2 * key.len() + 64).sum::<usize>()
            + rows.capacity() * 16
            + quantized.capacity()
            + norms.capacity() * 4
            + irregular
                .iter()
                .map(|(_, _, blob)| 32 + blob.as_ref().map_or(0, |blob| blob.len()))
                .sum::<usize>();
        Ok(Self {
            key,
            document_index,
            document_project,
            document_source,
            document_acl,
            projects,
            sources,
            acls,
            dimension,
            rows,
            quantized,
            norms,
            irregular,
            resident_bytes,
        })
    }

    /// Whether each document (by dense index) is in scope and visible to
    /// `principal_acl`. In-scope documents whose ACL does not parse are
    /// hidden with a warning, as the SQLite scan hides them.
    pub(super) fn visibility(
        &self,
        project: Option<&str>,
        source: Option<&str>,
        principal_acl: &[String],
    ) -> Vec<bool> {
        let mut visible = vec![false; self.document_project.len()];
        let project = match project.map(|project| self.projects.get(project)) {
            Some(None) => return visible,
            Some(Some(id)) => Some(*id),
            None => None,
        };
        let source = match source.map(|source| self.sources.get(source)) {
            Some(None) => return visible,
            Some(Some(id)) => Some(*id),
            None => None,
        };
        let decisions = self
            .acls
            .iter()
            .map(|acl| acl.as_ref().map(|acl| acl_allows(acl, principal_acl)))
            .collect::<Vec<_>>();
        let mut unreadable = 0_usize;
        for (index, visible) in visible.iter_mut().enumerate() {
            if project.is_some_and(|project| self.document_project[index] != project)
                || source.is_some_and(|source| self.document_source[index] != source)
            {
                continue;
            }
            match decisions[self.document_acl[index] as usize] {
                Some(allowed) => *visible = allowed,
                None => unreadable += 1,
            }
        }
        if unreadable > 0 {
            tracing::warn!(
                documents = unreadable,
                "skipping the chunks of documents with an unreadable ACL in a vector search"
            );
        }
        visible
    }

    /// Whether the document with this rowid is visible, given
    /// [`VectorSnapshot::visibility`]'s answer.
    pub(super) fn document_visible(&self, visible: &[bool], document_rowid: i64) -> bool {
        self.document_index
            .get(&document_rowid)
            .is_some_and(|index| visible[*index as usize])
    }

    /// The scan over the cached rows: each visible row with a vector of the
    /// query's dimension is `offer`ed its approximate score; the rest of the
    /// visible rows, and rows without a document in an unscoped search, are
    /// passed to `rescore`. The same decisions the SQLite scan makes.
    pub(super) fn scan(
        &self,
        query: &[f32],
        query_norm: f32,
        scoped: bool,
        visible: &[bool],
        mut offer: impl FnMut(f32, i64),
        mut rescore: impl FnMut(i64),
    ) {
        let allowed = |document: u32| -> Option<bool> {
            match document {
                NO_DOCUMENT => (!scoped).then_some(false),
                UNKNOWN_DOCUMENT => None,
                index => visible[index as usize].then_some(true),
            }
        };
        let scored = self.dimension == query.len() && self.dimension > 0;
        for (slot, (chunk_rowid, document)) in self.rows.iter().enumerate() {
            match allowed(*document) {
                Some(true) if scored => {
                    let start = slot * self.dimension;
                    let dot = quantized_dot(query, &self.quantized[start..start + self.dimension]);
                    offer(
                        cosine_from_parts(dot, query_norm, self.norms[slot]),
                        *chunk_rowid,
                    );
                }
                Some(_) => rescore(*chunk_rowid),
                None => {}
            }
        }
        for (chunk_rowid, document, blob) in &self.irregular {
            match (allowed(*document), blob) {
                (Some(true), Some(blob)) if blob.len() == query.len() => {
                    offer(cosine_with_quantized(query, query_norm, blob), *chunk_rowid);
                }
                (Some(_), _) => rescore(*chunk_rowid),
                (None, _) => {}
            }
        }
    }
}
