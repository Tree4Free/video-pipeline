//! Candidate index: all frame hashes of the indexed videos in a binary FAISS index.
//!
//! Entries are numbered consecutively from 0 in insertion order. The index keeps its own copy
//! of the codes and qualities so the full comparison can read the frames of a candidate without
//! asking FAISS. FAISS binary indexes cannot remove entries, so removed videos leave
//! tombstones (label `None`) until [`FrameIndex::compact`] rebuilds the index.

use faiss::index::BinaryIndexImpl;
use faiss::{Index, index_binary_factory};
use serde::{Deserialize, Serialize};
use vp_core::VideoId;

/// Bits of a PDQ hash.
pub const HASH_BITS: u32 = 256;
/// Bytes of a PDQ hash.
pub const HASH_BYTES: usize = 32;

/// A PDQ hash.
pub type Code = [u8; HASH_BYTES];

/// Type and parameters of the FAISS index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IndexSpec {
    /// `IndexBinaryMultiHash`: `nhash` sub-hashes of `bits_per_hash` bits each. A frame is
    /// found if at least one sub-hash matches exactly; up to a distance of `nhash - 1` this is
    /// guaranteed, above that likely.
    MultiHash { nhash: u32, bits_per_hash: u32 },
    /// `IndexBinaryFlat`: exhaustive search. Exact but slow for large libraries; for tests and
    /// small installations.
    Flat,
}

impl Default for IndexSpec {
    fn default() -> Self {
        IndexSpec::MultiHash {
            nhash: 16,
            bits_per_hash: 16,
        }
    }
}

impl IndexSpec {
    /// The FAISS index factory description.
    pub fn factory(&self) -> String {
        match self {
            IndexSpec::MultiHash {
                nhash,
                bits_per_hash,
            } => format!("BHash{nhash}x{bits_per_hash}"),
            IndexSpec::Flat => "BFlat".to_owned(),
        }
    }
}

/// Errors from FAISS.
#[derive(Debug, thiserror::Error)]
#[error("faiss: {0}")]
pub struct IndexError(#[from] faiss::error::Error);

/// Frame index with tombstones.
pub struct FrameIndex {
    spec: IndexSpec,
    faiss: BinaryIndexImpl,
    codes: Vec<Code>,
    qualities: Vec<u8>,
    labels: Vec<Option<VideoId>>,
    dead: usize,
}

impl std::fmt::Debug for FrameIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameIndex")
            .field("spec", &self.spec)
            .field("total", &self.codes.len())
            .field("dead", &self.dead)
            .finish_non_exhaustive()
    }
}

impl FrameIndex {
    pub fn new(spec: IndexSpec) -> Result<Self, IndexError> {
        Ok(Self {
            spec,
            faiss: index_binary_factory(HASH_BITS, spec.factory())?,
            codes: Vec::new(),
            qualities: Vec::new(),
            labels: Vec::new(),
            dead: 0,
        })
    }

    pub fn spec(&self) -> IndexSpec {
        self.spec
    }

    /// Entries including tombstones.
    pub fn total(&self) -> usize {
        self.codes.len()
    }

    /// Entries of removed videos that are still in the index.
    pub fn dead(&self) -> usize {
        self.dead
    }

    /// Share of tombstones.
    pub fn dead_ratio(&self) -> f64 {
        if self.codes.is_empty() {
            0.0
        } else {
            self.dead as f64 / self.codes.len() as f64
        }
    }

    /// Rough memory use in bytes: own copies plus the FAISS hash tables.
    pub fn memory_hint(&self) -> usize {
        let per_frame = HASH_BYTES + 1 + 16;
        let faiss = match self.spec {
            IndexSpec::MultiHash { nhash, .. } => HASH_BYTES + nhash as usize * 8,
            IndexSpec::Flat => HASH_BYTES,
        };
        self.codes.len() * (per_frame + faiss)
    }

    /// Appends frames of `video`; returns the first entry number.
    pub fn add(
        &mut self,
        video: VideoId,
        codes: &[Code],
        qualities: &[u8],
    ) -> Result<usize, IndexError> {
        assert_eq!(codes.len(), qualities.len(), "codes and qualities differ");
        let start = self.codes.len();
        if !codes.is_empty() {
            self.faiss.add(codes.as_flattened())?;
            self.codes.extend_from_slice(codes);
            self.qualities.extend_from_slice(qualities);
            self.labels
                .extend(std::iter::repeat_n(Some(video), codes.len()));
        }
        Ok(start)
    }

    /// Marks the entries `start..start + count` as removed.
    pub fn tombstone(&mut self, start: usize, count: usize) {
        for label in &mut self.labels[start..start + count] {
            if label.take().is_some() {
                self.dead += 1;
            }
        }
    }

    /// Codes and qualities of the entries `start..start + count`.
    pub fn frames(&self, start: usize, count: usize) -> (&[Code], &[u8]) {
        (
            &self.codes[start..start + count],
            &self.qualities[start..start + count],
        )
    }

    /// For each query code, the live videos with at least one entry within `tolerance` bits.
    /// Calls `hit(query_index, video)` once per pair, possibly more than once per video if it
    /// is not deduplicated by the caller.
    pub fn search(
        &mut self,
        queries: &[Code],
        tolerance: u32,
        mut hit: impl FnMut(usize, VideoId),
    ) -> Result<(), IndexError> {
        if queries.is_empty() || self.codes.is_empty() {
            return Ok(());
        }
        // FAISS returns entries with a distance strictly below the radius.
        let radius = (tolerance + 1) as i32;
        let result = self.faiss.range_search(queries.as_flattened(), radius)?;
        let lims = result.lims();
        let labels = result.labels();
        for q in 0..queries.len() {
            for idx in &labels[lims[q]..lims[q + 1]] {
                if let Some(entry) = idx.get()
                    && let Some(Some(video)) = self.labels.get(entry as usize)
                {
                    hit(q, *video);
                }
            }
        }
        Ok(())
    }

    /// Rebuilds the index without tombstones. `ranges` lists the live `(start, count)` ranges
    /// in any order; returns their new start entries in the same order.
    pub fn compact(&mut self, ranges: &[(usize, usize)]) -> Result<Vec<usize>, IndexError> {
        let mut fresh = FrameIndex::new(self.spec)?;
        let mut order: Vec<usize> = (0..ranges.len()).collect();
        order.sort_by_key(|&i| ranges[i].0);
        let mut starts = vec![0; ranges.len()];
        for i in order {
            let (start, count) = ranges[i];
            let video = self.labels[start..start + count]
                .iter()
                .flatten()
                .next()
                .copied();
            starts[i] = fresh.codes.len();
            if let Some(video) = video {
                let (codes, qualities) = self.frames(start, count);
                fresh.add(video, codes, qualities)?;
            }
        }
        *self = fresh;
        Ok(starts)
    }
}

/// Hamming distance of two PDQ hashes.
pub fn hamming(a: &Code, b: &Code) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Number of codes in `query` with at least one code in `target` within `tolerance` bits.
pub fn coverage(query: &[Code], target: &[Code], tolerance: u32) -> usize {
    let target: Vec<[u64; 4]> = target.iter().map(words).collect();
    query
        .iter()
        .filter(|q| {
            let q = words(q);
            target.iter().any(|t| {
                (q[0] ^ t[0]).count_ones()
                    + (q[1] ^ t[1]).count_ones()
                    + (q[2] ^ t[2]).count_ones()
                    + (q[3] ^ t[3]).count_ones()
                    <= tolerance
            })
        })
        .count()
}

fn words(c: &Code) -> [u64; 4] {
    let mut out = [0u64; 4];
    let (chunks, _) = c.as_chunks::<8>();
    for (o, chunk) in out.iter_mut().zip(chunks) {
        *o = u64::from_le_bytes(*chunk);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(bits: &[usize]) -> Code {
        let mut c = [0u8; 32];
        for &b in bits {
            c[b / 8] |= 1 << (b % 8);
        }
        c
    }

    #[test]
    fn coverage_counts_within_tolerance() {
        let a = code(&[]);
        let b = code(&[1, 2, 3]);
        let far = code(&(0..100).collect::<Vec<_>>());
        assert_eq!(hamming(&a, &b), 3);
        assert_eq!(coverage(&[a, far], &[b], 3), 1);
        assert_eq!(coverage(&[a, far], &[b], 2), 0);
        assert_eq!(coverage(&[], &[b], 3), 0);
    }

    #[test]
    fn search_skips_tombstones_and_compacts() {
        for spec in [IndexSpec::default(), IndexSpec::Flat] {
            let mut idx = FrameIndex::new(spec).unwrap();
            let a = code(&[0]);
            let b = code(&[200, 201]);
            idx.add(VideoId(1), &[a, a], &[90, 90]).unwrap();
            let start2 = idx.add(VideoId(2), &[b], &[80]).unwrap();
            assert_eq!(start2, 2);
            let mut hits = Vec::new();
            idx.search(&[code(&[0, 1]), b], 2, |q, v| hits.push((q, v)))
                .unwrap();
            hits.sort();
            assert_eq!(
                hits,
                vec![(0, VideoId(1)), (0, VideoId(1)), (1, VideoId(2))],
                "{spec:?}"
            );
            idx.tombstone(0, 2);
            assert_eq!(idx.dead(), 2);
            let mut hits = Vec::new();
            idx.search(&[a], 2, |q, v| hits.push((q, v))).unwrap();
            assert!(hits.is_empty());
            let starts = idx.compact(&[(2, 1)]).unwrap();
            assert_eq!(starts, vec![0]);
            assert_eq!(idx.total(), 1);
            assert_eq!(idx.dead(), 0);
            assert_eq!(idx.frames(0, 1), (&[b][..], &[80u8][..]));
        }
    }
}
