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
//!
//! With the approximate index on, a snapshot of at least the configured
//! number of rows also builds an inverted-file index (see `ann`) on a
//! background thread. Searches scan every row until it is ready, then only
//! the partitions nearest the query. Exact rescoring is unchanged.

use std::sync::{OnceLock, TryLockError, Weak};
use std::time::Instant;

use super::ann::IvfIndex;
use super::vector_index::{SnapshotKey, SqliteVectorIndex, VectorIndex};
use super::*;

/// The default idle period after which a loaded cache is released.
pub const DEFAULT_VECTOR_CACHE_IDLE: Duration = Duration::from_secs(600);

/// A row's document is NULL in `chunk_vectors`.
const NO_DOCUMENT: u32 = u32::MAX;
/// A row's document rowid names no document (a stale row).
const UNKNOWN_DOCUMENT: u32 = u32::MAX - 1;

pub(super) struct VectorCache {
    enabled: AtomicBool,
    /// Rows at which a snapshot builds an approximate index; zero is off.
    ann_min_rows: AtomicUsize,
    /// Build the approximate index on the loading search's thread instead of
    /// in the background (tests and benchmarks).
    ann_synchronous: AtomicBool,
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
    /// Slots in `rows` without a document, which an unscoped search always
    /// rescores; the approximate index may not probe them.
    orphan_slots: Vec<u32>,
    resident_bytes: usize,
    /// The approximate index over `quantized`, once built.
    ann: OnceLock<IvfIndex>,
    /// Set when the snapshot is replaced or released, to stop a build.
    ann_cancelled: AtomicBool,
}

impl VectorCache {
    pub(super) fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            ann_min_rows: AtomicUsize::new(0),
            ann_synchronous: AtomicBool::new(false),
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
            release(&mut state.snapshot);
        }
    }

    /// Build an approximate index for snapshots of at least `min_rows` rows;
    /// zero turns it off. A loaded snapshot is released so the next search
    /// loads one under the new setting.
    pub(super) fn configure_ann(&self, min_rows: usize, synchronous: bool) {
        let mut state = lock_recovering(&self.state, "vector cache");
        self.ann_min_rows.store(min_rows, AtomicOrdering::Release);
        self.ann_synchronous
            .store(synchronous, AtomicOrdering::Release);
        release(&mut state.snapshot);
    }

    pub(super) fn invalidate(&self) {
        release(&mut lock_recovering(&self.state, "vector cache").snapshot);
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled.load(AtomicOrdering::Acquire)
    }

    pub(super) fn resident_bytes(&self) -> usize {
        lock_recovering(&self.state, "vector cache")
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| {
                snapshot.resident_bytes + snapshot.ann.get().map_or(0, IvfIndex::resident_bytes)
            })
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
                Some(_) => release(&mut state.snapshot),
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
        let min_rows = self.ann_min_rows.load(AtomicOrdering::Acquire);
        let wants_ann = min_rows > 0 && snapshot.rows.len() >= min_rows;
        if wants_ann && self.ann_synchronous.load(AtomicOrdering::Acquire) {
            snapshot.build_ann();
        }
        let mut state = lock_recovering(&self.state, "vector cache");
        release(&mut state.snapshot);
        state.snapshot = Some(Arc::clone(&snapshot));
        state.last_used = Instant::now();
        if !state.reaper_running {
            state.reaper_running = self.spawn_reaper();
        }
        drop(state);
        if wants_ann && snapshot.ann.get().is_none() {
            spawn_ann_build(&snapshot);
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
    pub(super) fn ann_ready(&self) -> bool {
        lock_recovering(&self.state, "vector cache")
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.ann.get().is_some())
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
                release(&mut state.snapshot);
                state.reaper_running = false;
                return;
            }
            idle - elapsed
        };
        std::thread::sleep(wait);
    }
}

/// Drop the cache's reference to a snapshot and stop its index build.
/// Searches still holding the snapshot keep using it.
fn release(snapshot: &mut Option<Arc<VectorSnapshot>>) {
    if let Some(snapshot) = snapshot.take() {
        snapshot.ann_cancelled.store(true, AtomicOrdering::Release);
    }
}

/// Build the snapshot's approximate index on a background thread. The
/// thread holds the snapshot until it finishes or the build is cancelled.
fn spawn_ann_build(snapshot: &Arc<VectorSnapshot>) {
    let snapshot = Arc::clone(snapshot);
    let spawned = std::thread::Builder::new()
        .name("cortana-vector-ann".into())
        .spawn(move || snapshot.build_ann());
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not start the approximate vector index build");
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
        let mut orphan_slots = Vec::new();
        {
            let mut zeros = Vec::new();
            SqliteVectorIndex.scan_quantized(connection, None, None, &mut |row| {
                let document = match row.document_rowid {
                    None => NO_DOCUMENT,
                    Some(rowid) => document_index
                        .get(&rowid)
                        .copied()
                        .unwrap_or(UNKNOWN_DOCUMENT),
                };
                match row.quantized {
                    Some(blob) if !blob.is_empty() => {
                        if dimension == 0 {
                            dimension = blob.len();
                            zeros = vec![0.0_f32; dimension];
                        }
                        if blob.len() == dimension {
                            if document == NO_DOCUMENT {
                                orphan_slots.push(u32::try_from(rows.len()).unwrap_or(u32::MAX));
                            }
                            rows.push((row.chunk_rowid, document));
                            quantized.extend(blob.iter().map(|value| *value as i8));
                            norms.push(quantized_norm(&zeros, blob));
                        } else {
                            irregular.push((row.chunk_rowid, document, Some(blob.into())));
                        }
                    }
                    _ => irregular.push((row.chunk_rowid, document, None)),
                }
                Ok(())
            })?;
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
            + orphan_slots.capacity() * 4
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
            orphan_slots,
            resident_bytes,
            ann: OnceLock::new(),
            ann_cancelled: AtomicBool::new(false),
        })
    }

    /// Build and install the approximate index unless one exists or the
    /// snapshot was released meanwhile.
    fn build_ann(&self) {
        if self.ann.get().is_some() || self.ann_cancelled.load(AtomicOrdering::Acquire) {
            return;
        }
        let started = Instant::now();
        if let Some(index) = IvfIndex::build(&self.quantized, self.dimension, &self.ann_cancelled) {
            tracing::debug!(
                rows = self.rows.len(),
                partitions = index.list_count(),
                elapsed_ms = started.elapsed().as_millis() as u64,
                "built the approximate vector index"
            );
            let _ = self.ann.set(index);
        }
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
    ///
    /// With an approximate index built, only the rows of the partitions
    /// nearest the query are offered, until at least `candidates` visible
    /// rows were; rows without a document and irregular rows are always
    /// visited as before.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn scan(
        &self,
        query: &[f32],
        query_norm: f32,
        scoped: bool,
        visible: &[bool],
        candidates: usize,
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
        let index = self
            .ann
            .get()
            .filter(|index| scored && index.dimension() == query.len());
        if let Some(index) = index {
            if !scoped {
                for slot in &self.orphan_slots {
                    rescore(self.rows[*slot as usize].0);
                }
            }
            index.probe(query, candidates, |slot| {
                let slot = slot as usize;
                let (chunk_rowid, document) = self.rows[slot];
                if document == NO_DOCUMENT || allowed(document) != Some(true) {
                    return false;
                }
                let start = slot * self.dimension;
                let dot = quantized_dot(query, &self.quantized[start..start + self.dimension]);
                offer(
                    cosine_from_parts(dot, query_norm, self.norms[slot]),
                    chunk_rowid,
                );
                true
            });
        } else {
            for (slot, (chunk_rowid, document)) in self.rows.iter().enumerate() {
                match allowed(*document) {
                    Some(true) if scored => {
                        let start = slot * self.dimension;
                        let dot =
                            quantized_dot(query, &self.quantized[start..start + self.dimension]);
                        offer(
                            cosine_from_parts(dot, query_norm, self.norms[slot]),
                            *chunk_rowid,
                        );
                    }
                    Some(_) => rescore(*chunk_rowid),
                    None => {}
                }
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
