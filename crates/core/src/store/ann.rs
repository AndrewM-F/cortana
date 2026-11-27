//! Approximate nearest-neighbour partitioning for the cached vector scan.
//!
//! An inverted-file index (IVF) over the snapshot's int8 vectors: spherical
//! k-means splits the rows into `lists` partitions, and a search scans the
//! partitions whose centroids are closest to the query instead of every row.
//! The index only chooses which rows the prefilter scores. The prefilter
//! still keeps its best candidates, and the store still rescores them exactly
//! from their stored `f32` vectors, so the index never decides a final score
//! and an out-of-scope or stale row can only be dropped, never shown.
//!
//! A search keeps probing partitions, nearest first, until it has probed
//! `probe_fraction` of them and offered at least `min_candidates` visible
//! rows, so a narrow project, source or ACL scope reads more partitions
//! instead of returning too few candidates. When nearly every partition would
//! be read anyway, the caller scans every row.
//!
//! Training is deterministic: the initial centroids are evenly spaced rows,
//! so the same snapshot always builds the same index.

use std::sync::atomic::{AtomicBool, Ordering};

/// Rows below which an index is not worth building: a full scan of this many
/// int8 vectors is already a few milliseconds.
pub(super) const DEFAULT_ANN_MIN_ROWS: usize = 50_000;

/// k-means iterations over the training sample.
const TRAINING_ITERATIONS: usize = 6;
/// Training rows per partition. More rows per centroid steadies the
/// partitions; the assignment of every row afterwards dominates the cost.
const TRAINING_ROWS_PER_LIST: usize = 48;
/// The least share of partitions a search probes.
const DEFAULT_PROBE_FRACTION: f32 = 0.08;

pub(super) struct IvfIndex {
    dimension: usize,
    /// `lists * dimension` unit-length centroids.
    centroids: Vec<f32>,
    /// Row slots (indexes into the snapshot's `rows`) per partition.
    lists: Vec<Vec<u32>>,
    probe_fraction: f32,
}

impl IvfIndex {
    /// Partition `rows` int8 vectors of `dimension` stored row-major in
    /// `quantized`. `None` when there are too few rows to partition, the
    /// shape is inconsistent, or `cancelled` is set while building.
    pub(super) fn build(
        quantized: &[i8],
        dimension: usize,
        cancelled: &AtomicBool,
    ) -> Option<Self> {
        if dimension == 0 || !quantized.len().is_multiple_of(dimension) {
            return None;
        }
        let rows = quantized.len() / dimension;
        if rows < 2 * TRAINING_ROWS_PER_LIST || u32::try_from(rows).is_err() {
            return None;
        }
        let row = |slot: usize| &quantized[slot * dimension..(slot + 1) * dimension];
        // About sqrt(rows) partitions: ~316 at 100k rows.
        let list_count = ((rows as f64).sqrt() as usize).clamp(8, 4_096);
        let sample_size = (list_count * TRAINING_ROWS_PER_LIST).min(rows);
        let sample = (0..sample_size)
            .map(|index| index * rows / sample_size)
            .collect::<Vec<_>>();
        let mut centroids = Vec::with_capacity(list_count * dimension);
        for index in 0..list_count {
            let slot = sample[index * sample_size / list_count];
            centroids.extend(row(slot).iter().map(|value| f32::from(*value)));
        }
        normalize_rows(&mut centroids, dimension);
        let mut sums = vec![0.0_f32; list_count * dimension];
        let mut counts = vec![0_usize; list_count];
        for _ in 0..TRAINING_ITERATIONS {
            if cancelled.load(Ordering::Relaxed) {
                return None;
            }
            sums.fill(0.0);
            counts.fill(0);
            for slot in &sample {
                let vector = row(*slot);
                let nearest = nearest_centroid(&centroids, dimension, vector);
                counts[nearest] += 1;
                for (sum, value) in sums[nearest * dimension..(nearest + 1) * dimension]
                    .iter_mut()
                    .zip(vector)
                {
                    *sum += f32::from(*value);
                }
            }
            for (list, count) in counts.iter().enumerate() {
                // An empty partition keeps its previous centroid.
                if *count > 0 {
                    centroids[list * dimension..(list + 1) * dimension]
                        .copy_from_slice(&sums[list * dimension..(list + 1) * dimension]);
                }
            }
            normalize_rows(&mut centroids, dimension);
        }
        let lists = assign_rows(&centroids, dimension, quantized, rows, cancelled)?;
        Some(Self {
            dimension,
            centroids,
            lists,
            probe_fraction: DEFAULT_PROBE_FRACTION,
        })
    }

    #[cfg(test)]
    pub(super) fn with_probe_fraction(mut self, probe_fraction: f32) -> Self {
        self.probe_fraction = probe_fraction;
        self
    }

    pub(super) fn dimension(&self) -> usize {
        self.dimension
    }

    pub(super) fn list_count(&self) -> usize {
        self.lists.len()
    }

    pub(super) fn resident_bytes(&self) -> usize {
        self.centroids.capacity() * 4
            + self
                .lists
                .iter()
                .map(|list| list.capacity() * 4 + 24)
                .sum::<usize>()
    }

    /// Partitions nearest the query first. `query` has the index's dimension.
    pub(super) fn probe_order(&self, query: &[f32]) -> Vec<usize> {
        let mut scored = self
            .centroids
            .chunks_exact(self.dimension)
            .enumerate()
            .map(|(list, centroid)| (dot(query, centroid), list))
            .collect::<Vec<_>>();
        scored
            .sort_unstable_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
        scored.into_iter().map(|(_, list)| list).collect()
    }

    /// Visit row slots partition by partition, nearest first, until at least
    /// the probe fraction of partitions has been read and `visit` has
    /// reported `min_candidates` visible rows. `visit` returns whether the
    /// row was visible. Returns the number of partitions read.
    pub(super) fn probe(
        &self,
        query: &[f32],
        min_candidates: usize,
        mut visit: impl FnMut(u32) -> bool,
    ) -> usize {
        let min_lists = ((self.lists.len() as f32 * self.probe_fraction).ceil() as usize)
            .clamp(1, self.lists.len());
        let mut offered = 0_usize;
        let mut probed = 0_usize;
        for list in self.probe_order(query) {
            if probed >= min_lists && offered >= min_candidates {
                break;
            }
            probed += 1;
            for slot in &self.lists[list] {
                if visit(*slot) {
                    offered += 1;
                }
            }
        }
        probed
    }
}

fn dot(left: &[f32], right: &[f32]) -> f32 {
    const LANES: usize = 8;
    let (left_lanes, left_tail) = left.as_chunks::<LANES>();
    let (right_lanes, right_tail) = right.as_chunks::<LANES>();
    let mut sums = [0.0_f32; LANES];
    for (left, right) in left_lanes.iter().zip(right_lanes) {
        for lane in 0..LANES {
            sums[lane] += left[lane] * right[lane];
        }
    }
    let mut total = sums.iter().sum::<f32>();
    for (left, right) in left_tail.iter().zip(right_tail) {
        total += left * right;
    }
    total
}

fn normalize_rows(rows: &mut [f32], dimension: usize) {
    for row in rows.chunks_exact_mut(dimension) {
        let norm = row.iter().map(|value| value * value).sum::<f32>().sqrt();
        if norm.is_normal() {
            for value in row {
                *value /= norm;
            }
        }
    }
}

/// The centroid with the largest dot product: the nearest by cosine, since
/// the centroids have unit length and the row's own norm is shared.
fn nearest_centroid(centroids: &[f32], dimension: usize, vector: &[i8]) -> usize {
    let mut best = (f32::NEG_INFINITY, 0_usize);
    for (list, centroid) in centroids.chunks_exact(dimension).enumerate() {
        let score = super::quantized_dot(centroid, vector);
        if score > best.0 {
            best = (score, list);
        }
    }
    best.1
}

/// Assign every row to its nearest centroid, spread over the available
/// cores. Each thread assigns a contiguous range, so the lists keep slot
/// order and the result does not depend on the thread count.
fn assign_rows(
    centroids: &[f32],
    dimension: usize,
    quantized: &[i8],
    rows: usize,
    cancelled: &AtomicBool,
) -> Option<Vec<Vec<u32>>> {
    let list_count = centroids.len() / dimension;
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, 8)
        .min(rows.div_ceil(4_096));
    let per_thread = rows.div_ceil(threads);
    let assignments = std::thread::scope(|scope| {
        let workers = (0..threads)
            .map(|thread| {
                let start = thread * per_thread;
                let end = (start + per_thread).min(rows);
                scope.spawn(move || {
                    let mut nearest = Vec::with_capacity(end.saturating_sub(start));
                    for slot in start..end {
                        if slot % 1_024 == 0 && cancelled.load(Ordering::Relaxed) {
                            return None;
                        }
                        let vector = &quantized[slot * dimension..(slot + 1) * dimension];
                        nearest.push(nearest_centroid(centroids, dimension, vector) as u32);
                    }
                    Some(nearest)
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .map(|worker| worker.join().ok().flatten())
            .collect::<Option<Vec<_>>>()
    })?;
    let mut lists = vec![Vec::new(); list_count];
    for (slot, list) in assignments.into_iter().flatten().enumerate() {
        lists[list as usize].push(slot as u32);
    }
    Some(lists)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn unit(&mut self) -> f32 {
            (self.next() % 20_001) as f32 / 10_000.0 - 1.0
        }
    }

    fn quantize(vector: &[f32]) -> Vec<i8> {
        let max = vector
            .iter()
            .fold(0.0_f32, |max, value| max.max(value.abs()));
        vector
            .iter()
            .map(|value| (value / max * 127.0).round() as i8)
            .collect()
    }

    /// Rows clustered around topics, as embeddings of a real corpus are,
    /// plus noise, and queries near random topics.
    fn corpus(rows: usize, dimension: usize, topics: usize) -> (Vec<i8>, Vec<Vec<f32>>) {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let centers = (0..topics)
            .map(|_| (0..dimension).map(|_| rng.unit()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        let mut quantized = Vec::with_capacity(rows * dimension);
        for _ in 0..rows {
            let center = &centers[(rng.next() % topics as u64) as usize];
            let vector = center
                .iter()
                .map(|value| value + 0.6 * rng.unit())
                .collect::<Vec<_>>();
            quantized.extend(quantize(&vector));
        }
        let queries = (0..40)
            .map(|_| {
                let center = &centers[(rng.next() % topics as u64) as usize];
                center
                    .iter()
                    .map(|value| value + 0.6 * rng.unit())
                    .collect::<Vec<_>>()
            })
            .collect();
        (quantized, queries)
    }

    fn cosine(query: &[f32], row: &[i8]) -> f32 {
        let dot = super::super::quantized_dot(query, row);
        let norm = row
            .iter()
            .map(|value| f32::from(*value) * f32::from(*value))
            .sum::<f32>()
            .sqrt();
        let query_norm = query.iter().map(|value| value * value).sum::<f32>().sqrt();
        dot / (norm * query_norm)
    }

    fn top(scored: impl Iterator<Item = (f32, u32)>, limit: usize) -> Vec<u32> {
        let mut scored = scored.collect::<Vec<_>>();
        scored.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, slot)| slot)
            .collect()
    }

    /// Recall@10 of the IVF candidate set, re-ranked as the store re-ranks
    /// it, against the brute-force top 10.
    fn recall(index: &IvfIndex, quantized: &[i8], dimension: usize, queries: &[Vec<f32>]) -> f64 {
        let rows = quantized.len() / dimension;
        let row =
            |slot: u32| &quantized[slot as usize * dimension..(slot as usize + 1) * dimension];
        let keep = 10 * 2 + 64;
        let mut found = 0_usize;
        for query in queries {
            let exact = top(
                (0..rows as u32).map(|slot| (cosine(query, row(slot)), slot)),
                10,
            );
            let mut candidates = Vec::new();
            index.probe(query, keep, |slot| {
                candidates.push((cosine(query, row(slot)), slot));
                true
            });
            let approximate = top(candidates.into_iter(), 10)
                .into_iter()
                .collect::<HashSet<_>>();
            found += exact
                .iter()
                .filter(|slot| approximate.contains(slot))
                .count();
        }
        found as f64 / (queries.len() * 10) as f64
    }

    #[test]
    fn recall_at_ten_is_within_one_percent_of_brute_force() {
        let dimension = 64;
        let (quantized, queries) = corpus(30_000, dimension, 96);
        let index = IvfIndex::build(&quantized, dimension, &AtomicBool::new(false)).expect("index");
        assert_eq!(index.dimension(), dimension);
        assert_eq!(index.list_count(), 173);
        assert_eq!(
            index.lists.iter().map(Vec::len).sum::<usize>(),
            30_000,
            "every row is in exactly one partition"
        );
        let recall = recall(&index, &quantized, dimension, &queries);
        assert!(recall >= 0.99, "recall@10 {recall:.4} is below 0.99");
    }

    #[test]
    fn probing_reads_a_fraction_of_the_rows() {
        let dimension = 32;
        let (quantized, queries) = corpus(20_000, dimension, 64);
        let index = IvfIndex::build(&quantized, dimension, &AtomicBool::new(false)).expect("index");
        let mut read = 0_usize;
        let probed = index.probe(&queries[0], 84, |_| {
            read += 1;
            true
        });
        assert!(
            probed < index.list_count() / 4,
            "probed {probed} partitions"
        );
        assert!(read < 20_000 / 4, "read {read} rows");
    }

    #[test]
    fn a_narrow_scope_probes_until_it_has_enough_candidates() {
        let dimension = 32;
        let (quantized, queries) = corpus(20_000, dimension, 64);
        let index = IvfIndex::build(&quantized, dimension, &AtomicBool::new(false))
            .expect("index")
            .with_probe_fraction(0.01);
        // One row in fifty is visible.
        let mut visible = 0_usize;
        index.probe(&queries[1], 84, |slot| {
            let allowed = slot % 50 == 0;
            visible += usize::from(allowed);
            allowed
        });
        assert!(visible >= 84, "only {visible} visible candidates");
    }

    #[test]
    fn builds_are_deterministic_and_cancellable() {
        let dimension = 16;
        let (quantized, _) = corpus(5_000, dimension, 16);
        let first = IvfIndex::build(&quantized, dimension, &AtomicBool::new(false)).expect("first");
        let second =
            IvfIndex::build(&quantized, dimension, &AtomicBool::new(false)).expect("second");
        assert_eq!(first.lists, second.lists);
        assert_eq!(first.centroids, second.centroids);
        assert!(IvfIndex::build(&quantized, dimension, &AtomicBool::new(true)).is_none());
        assert!(
            IvfIndex::build(&quantized[..16 * 10], dimension, &AtomicBool::new(false)).is_none()
        );
        assert!(IvfIndex::build(&quantized[..17], dimension, &AtomicBool::new(false)).is_none());
    }
}
