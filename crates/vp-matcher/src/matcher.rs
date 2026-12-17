//! Matcher core: candidate search in the [`FrameIndex`] and the full vPDQ comparison.
//!
//! A query runs in two stages:
//!
//! 1. **Candidate search:** an evenly spread sample of the new video's frames (see
//!    [`sample_indices`]) is searched with radius `distance_tolerance`. Every video hit by at
//!    least `candidate_min_hits` sample frames is a candidate.
//! 2. **Full comparison** against the candidates only: the share of the new video's frames
//!    found in the candidate (`query_match_pct`) and the other way round
//!    (`target_match_pct`). Both directions above `match_percent_duplicate` is a perceptual
//!    duplicate; one direction above `match_percent_partial` is a partial match (one video
//!    contains the other).
//!
//! An identical SHA-256 is an exact match and skips both stages. Frames below
//! `quality_tolerance` are ignored on both sides. All thresholds are query parameters, so
//! changing them needs no rebuild.
//!
//! The matcher is not thread-safe on purpose: the match job checks and adds videos strictly one
//! at a time, so two copies delivered at once are still detected.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use vp_core::VideoId;
use vp_core::events::MatchType;

use crate::index::{Code, FrameIndex, HASH_BITS, IndexError, IndexSpec, coverage};

/// Thresholds of a query.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    /// Two frames match if their hashes differ by at most this many bits.
    pub distance_tolerance: u32,
    /// Frames with a lower PDQ quality (0-100) are ignored.
    pub quality_tolerance: u8,
    /// Both directions at least this share (percent): perceptual duplicate.
    pub match_percent_duplicate: f64,
    /// One direction at least this share (percent): partial match.
    pub match_percent_partial: f64,
    /// Sample frames that must hit a video for it to become a candidate.
    pub candidate_min_hits: usize,
    /// Minimum sample size of the candidate search.
    pub sample_size: usize,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            distance_tolerance: 31,
            quality_tolerance: 50,
            match_percent_duplicate: 80.0,
            match_percent_partial: 80.0,
            candidate_min_hits: 8,
            sample_size: 64,
        }
    }
}

impl Thresholds {
    pub fn validate(&self) -> Result<(), String> {
        if self.distance_tolerance >= HASH_BITS {
            return Err("distance_tolerance must be below 256".into());
        }
        if self.candidate_min_hits < 1 {
            return Err("candidate_min_hits must be at least 1".into());
        }
        if self.sample_size < 1 {
            return Err("sample_size must be at least 1".into());
        }
        for (name, v) in [
            ("match_percent_duplicate", self.match_percent_duplicate),
            ("match_percent_partial", self.match_percent_partial),
        ] {
            if !(0.0..=100.0).contains(&v) {
                return Err(format!("{name} must be between 0 and 100"));
            }
        }
        Ok(())
    }
}

/// A match against an indexed video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Match {
    pub existing_id: VideoId,
    pub match_type: MatchType,
    pub query_match_pct: f64,
    pub target_match_pct: f64,
    /// Sample frames that hit the video (0 for exact matches).
    pub candidate_hits: usize,
}

/// The candidate search queries at least every `SAMPLE_STRIDE`-th frame ...
pub const SAMPLE_STRIDE: usize = 4;
/// ... but at most `SAMPLE_MAX` frames (a larger `sample_size` still wins).
pub const SAMPLE_MAX: usize = 1024;

/// Indices of the candidate sample for `n` usable frames; sorted and unique.
///
/// Size: `max(sample_size, min(ceil(n / SAMPLE_STRIDE), SAMPLE_MAX))`, at most `n`.
pub fn sample_indices(n: usize, sample_size: usize) -> Vec<usize> {
    let k = sample_size.max(n.div_ceil(SAMPLE_STRIDE).min(SAMPLE_MAX));
    if n <= k {
        return (0..n).collect();
    }
    let mut out: Vec<usize> = (0..k)
        .map(|i| ((i as f64) * ((n - 1) as f64) / ((k - 1) as f64)).round() as usize)
        .collect();
    out.dedup();
    out
}

#[derive(Debug, Clone)]
struct Entry {
    start: usize,
    count: usize,
    sha256: String,
}

/// Index statistics.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Stats {
    pub videos: usize,
    pub frames: usize,
    pub dead_frames: usize,
    pub memory_bytes: usize,
}

/// All indexed videos and their frames.
#[derive(Debug)]
pub struct Matcher {
    index: FrameIndex,
    videos: HashMap<VideoId, Entry>,
    by_sha256: HashMap<String, HashSet<VideoId>>,
    exceptions: HashSet<(VideoId, VideoId)>,
    /// Compact when the share of tombstones exceeds this.
    compact_ratio: f64,
}

fn pair(a: VideoId, b: VideoId) -> (VideoId, VideoId) {
    if a.0 <= b.0 { (a, b) } else { (b, a) }
}

impl Matcher {
    pub fn new(spec: IndexSpec, compact_ratio: f64) -> Result<Self, IndexError> {
        Ok(Self {
            index: FrameIndex::new(spec)?,
            videos: HashMap::new(),
            by_sha256: HashMap::new(),
            exceptions: HashSet::new(),
            compact_ratio,
        })
    }

    pub fn spec(&self) -> IndexSpec {
        self.index.spec()
    }

    pub fn contains(&self, video: VideoId) -> bool {
        self.videos.contains_key(&video)
    }

    pub fn stats(&self) -> Stats {
        Stats {
            videos: self.videos.len(),
            frames: self.index.total() - self.index.dead(),
            dead_frames: self.index.dead(),
            memory_bytes: self.index.memory_hint(),
        }
    }

    /// Adds a video. Idempotent: a video with the same SHA-256 and frame count is left alone
    /// (`false`); otherwise an existing entry is replaced.
    pub fn add(
        &mut self,
        video: VideoId,
        sha256: &str,
        codes: &[Code],
        qualities: &[u8],
    ) -> Result<bool, IndexError> {
        let sha256 = sha256.to_ascii_lowercase();
        if let Some(e) = self.videos.get(&video) {
            if e.count == codes.len() && e.sha256 == sha256 {
                return Ok(false);
            }
            self.remove(video)?;
        }
        let start = self.index.add(video, codes, qualities)?;
        self.videos.insert(
            video,
            Entry {
                start,
                count: codes.len(),
                sha256: sha256.clone(),
            },
        );
        self.by_sha256.entry(sha256).or_default().insert(video);
        Ok(true)
    }

    /// Removes a video (replaced, discarded or trashed). Idempotent.
    pub fn remove(&mut self, video: VideoId) -> Result<bool, IndexError> {
        let Some(e) = self.videos.remove(&video) else {
            return Ok(false);
        };
        self.index.tombstone(e.start, e.count);
        if let Some(ids) = self.by_sha256.get_mut(&e.sha256) {
            ids.remove(&video);
            if ids.is_empty() {
                self.by_sha256.remove(&e.sha256);
            }
        }
        if self.index.dead_ratio() > self.compact_ratio {
            self.compact()?;
        }
        Ok(true)
    }

    /// Rebuilds the FAISS index without tombstones. Query results do not change.
    pub fn compact(&mut self) -> Result<(), IndexError> {
        if self.index.dead() == 0 {
            return Ok(());
        }
        let ids: Vec<VideoId> = self.videos.keys().copied().collect();
        let ranges: Vec<(usize, usize)> = ids
            .iter()
            .map(|id| {
                let e = &self.videos[id];
                (e.start, e.count)
            })
            .collect();
        let starts = self.index.compact(&ranges)?;
        for (id, start) in ids.into_iter().zip(starts) {
            if let Some(e) = self.videos.get_mut(&id) {
                e.start = start;
            }
        }
        Ok(())
    }

    /// Marks a pair as "not a duplicate"; it is no longer reported.
    pub fn add_exception(&mut self, a: VideoId, b: VideoId) {
        self.exceptions.insert(pair(a, b));
    }

    pub fn remove_exception(&mut self, a: VideoId, b: VideoId) {
        self.exceptions.remove(&pair(a, b));
    }

    fn allowed(&self, me: Option<VideoId>, other: VideoId) -> bool {
        match me {
            None => true,
            Some(me) => other != me && !self.exceptions.contains(&pair(me, other)),
        }
    }

    /// Looks for duplicates of a video without adding it. `video` is the id of the queried
    /// video: it never matches itself and the exceptions apply. Sorted by the better
    /// direction, best first.
    pub fn query(
        &mut self,
        video: Option<VideoId>,
        sha256: &str,
        codes: &[Code],
        qualities: &[u8],
        t: &Thresholds,
    ) -> Result<Vec<Match>, IndexError> {
        let sha256 = sha256.to_ascii_lowercase();
        if let Some(ids) = self.by_sha256.get(&sha256) {
            let mut exact: Vec<VideoId> = ids
                .iter()
                .copied()
                .filter(|&id| self.allowed(video, id))
                .collect();
            if !exact.is_empty() {
                exact.sort();
                return Ok(exact
                    .into_iter()
                    .map(|existing_id| Match {
                        existing_id,
                        match_type: MatchType::Exact,
                        query_match_pct: 100.0,
                        target_match_pct: 100.0,
                        candidate_hits: 0,
                    })
                    .collect());
            }
        }

        let query = usable(codes, qualities, t.quality_tolerance);
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let sample: Vec<Code> = sample_indices(query.len(), t.sample_size)
            .into_iter()
            .map(|i| query[i])
            .collect();
        // Per video, the sample frames with at least one hit.
        let mut seen: HashSet<(usize, VideoId)> = HashSet::new();
        let mut hits: HashMap<VideoId, usize> = HashMap::new();
        self.index.search(&sample, t.distance_tolerance, |q, v| {
            if seen.insert((q, v)) {
                *hits.entry(v).or_default() += 1;
            }
        })?;
        // Very short videos have fewer sample frames than candidate_min_hits.
        let needed = t.candidate_min_hits.min(sample.len());

        let mut matches = Vec::new();
        for (candidate, count) in hits {
            if count < needed || !self.allowed(video, candidate) {
                continue;
            }
            let Some(e) = self.videos.get(&candidate) else {
                continue;
            };
            let (tc, tq) = self.index.frames(e.start, e.count);
            let target = usable(tc, tq, t.quality_tolerance);
            if target.is_empty() {
                continue;
            }
            let tol = t.distance_tolerance;
            let query_pct = 100.0 * coverage(&query, &target, tol) as f64 / query.len() as f64;
            let target_pct = 100.0 * coverage(&target, &query, tol) as f64 / target.len() as f64;
            if let Some(match_type) = classify(query_pct, target_pct, t) {
                matches.push(Match {
                    existing_id: candidate,
                    match_type,
                    query_match_pct: query_pct,
                    target_match_pct: target_pct,
                    candidate_hits: count,
                });
            }
        }
        matches.sort_by(|a, b| {
            let best = |m: &Match| m.query_match_pct.max(m.target_match_pct);
            best(b)
                .total_cmp(&best(a))
                .then(a.existing_id.cmp(&b.existing_id))
        });
        Ok(matches)
    }

    /// Checks a video and then adds it (the sequential match step).
    pub fn query_and_add(
        &mut self,
        video: VideoId,
        sha256: &str,
        codes: &[Code],
        qualities: &[u8],
        t: &Thresholds,
    ) -> Result<Vec<Match>, IndexError> {
        let matches = self.query(Some(video), sha256, codes, qualities, t)?;
        self.add(video, sha256, codes, qualities)?;
        Ok(matches)
    }
}

fn usable(codes: &[Code], qualities: &[u8], min_quality: u8) -> Vec<Code> {
    codes
        .iter()
        .zip(qualities)
        .filter(|(_, q)| **q >= min_quality)
        .map(|(c, _)| *c)
        .collect()
}

fn classify(query_pct: f64, target_pct: f64, t: &Thresholds) -> Option<MatchType> {
    if query_pct >= t.match_percent_duplicate && target_pct >= t.match_percent_duplicate {
        Some(MatchType::Perceptual)
    } else if query_pct >= t.match_percent_partial || target_pct >= t.match_percent_partial {
        Some(MatchType::Partial)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    fn random_codes(rng: &mut StdRng, n: usize) -> Vec<Code> {
        (0..n).map(|_| rng.random()).collect()
    }

    /// Flips `bits` random bits of each code.
    fn noisy(rng: &mut StdRng, codes: &[Code], bits: usize) -> Vec<Code> {
        codes
            .iter()
            .map(|c| {
                let mut c = *c;
                for _ in 0..bits {
                    let b = rng.random_range(0..256);
                    c[b / 8] ^= 1 << (b % 8);
                }
                c
            })
            .collect()
    }

    fn q(n: usize) -> Vec<u8> {
        vec![90; n]
    }

    fn matcher() -> Matcher {
        Matcher::new(IndexSpec::default(), 0.25).unwrap()
    }

    #[test]
    fn sample_grows_with_length() {
        assert_eq!(sample_indices(10, 64), (0..10).collect::<Vec<_>>());
        let s = sample_indices(1000, 64);
        assert_eq!(s.len(), 250);
        assert_eq!((s[0], *s.last().unwrap()), (0, 999));
        assert_eq!(sample_indices(100_000, 64).len(), SAMPLE_MAX);
        assert_eq!(sample_indices(100_000, 2000).len(), 2000);
    }

    #[test]
    fn finds_exact_perceptual_and_partial() {
        let mut rng = StdRng::seed_from_u64(7);
        let t = Thresholds::default();
        let mut m = matcher();
        let a = random_codes(&mut rng, 200);
        let other = random_codes(&mut rng, 200);
        assert!(m.add(VideoId(1), "AA", &a, &q(200)).unwrap());
        assert!(!m.add(VideoId(1), "aa", &a, &q(200)).unwrap());
        m.add(VideoId(2), "bb", &other, &q(200)).unwrap();

        // Same SHA-256.
        let r = m.query(Some(VideoId(9)), "aa", &[], &[], &t).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].match_type, MatchType::Exact);

        // Re-encode: every frame a few bits off.
        let copy = noisy(&mut rng, &a, 6);
        let r = m.query(Some(VideoId(3)), "cc", &copy, &q(200), &t).unwrap();
        assert_eq!(r.len(), 1, "{r:?}");
        assert_eq!(r[0].existing_id, VideoId(1));
        assert_eq!(r[0].match_type, MatchType::Perceptual);
        assert!(r[0].query_match_pct > 99.0);

        // Excerpt: the first quarter of a.
        let part = noisy(&mut rng, &a[..50], 4);
        let r = m.query(Some(VideoId(4)), "dd", &part, &q(50), &t).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].match_type, MatchType::Partial);
        assert!(r[0].query_match_pct > 99.0 && r[0].target_match_pct < 30.0);

        // Unrelated video.
        let fresh = random_codes(&mut rng, 200);
        assert!(
            m.query(Some(VideoId(5)), "ee", &fresh, &q(200), &t)
                .unwrap()
                .is_empty()
        );

        // Low-quality frames are ignored.
        let r = m
            .query(Some(VideoId(6)), "ff", &copy, &[10; 200], &t)
            .unwrap();
        assert!(r.is_empty());
    }

    #[test]
    fn sequential_copies_and_exceptions() {
        let mut rng = StdRng::seed_from_u64(11);
        let t = Thresholds::default();
        let mut m = matcher();
        let a = random_codes(&mut rng, 100);
        assert!(
            m.query_and_add(VideoId(1), "x1", &a, &q(100), &t)
                .unwrap()
                .is_empty()
        );
        let b = noisy(&mut rng, &a, 3);
        let r = m.query_and_add(VideoId(2), "x2", &b, &q(100), &t).unwrap();
        assert_eq!(r[0].existing_id, VideoId(1));
        // A video never matches itself, also when it is checked again.
        let r = m.query(Some(VideoId(2)), "x2", &b, &q(100), &t).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].existing_id, VideoId(1));
        m.add_exception(VideoId(2), VideoId(1));
        assert!(
            m.query(Some(VideoId(1)), "x1", &a, &q(100), &t)
                .unwrap()
                .is_empty()
        );
        m.remove_exception(VideoId(1), VideoId(2));
        assert_eq!(
            m.query(Some(VideoId(1)), "x1", &a, &q(100), &t)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn remove_and_compact_keep_results() {
        let mut rng = StdRng::seed_from_u64(3);
        let t = Thresholds::default();
        let mut m = Matcher::new(IndexSpec::default(), 0.9).unwrap();
        let videos: Vec<Vec<Code>> = (0..5).map(|_| random_codes(&mut rng, 80)).collect();
        for (i, codes) in videos.iter().enumerate() {
            m.add(VideoId(i as i64 + 1), &format!("s{i}"), codes, &q(80))
                .unwrap();
        }
        assert!(m.remove(VideoId(2)).unwrap());
        assert!(!m.remove(VideoId(2)).unwrap());
        assert_eq!(m.stats().dead_frames, 80);
        let probe = noisy(&mut rng, &videos[3], 5);
        let before = m.query(None, "zz", &probe, &q(80), &t).unwrap();
        m.compact().unwrap();
        assert_eq!(m.stats().dead_frames, 0);
        assert_eq!(m.stats().frames, 4 * 80);
        let after = m.query(None, "zz", &probe, &q(80), &t).unwrap();
        assert_eq!(before, after);
        assert_eq!(after[0].existing_id, VideoId(4));
        // The removed video is gone, also by SHA-256.
        let gone = noisy(&mut rng, &videos[1], 5);
        assert!(m.query(None, "s1", &gone, &q(80), &t).unwrap().is_empty());
    }
}
