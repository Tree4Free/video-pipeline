//! Manual comparison of two videos: the same vPDQ comparison the match job runs, with every
//! intermediate value, so thresholds can be tuned against a pair that should (or should not)
//! match.
//!
//! The comparison is exhaustive (every usable frame against every usable frame of the other
//! video). The match job's candidate search goes through the FAISS index instead, which with
//! `MultiHash` finds frames further apart than `nhash - 1` bits only likely, so its hit count
//! can be lower than the one computed here.

use serde::Serialize;
use vp_core::events::MatchType;

use crate::index::{Code, HASH_BITS, hamming};
use crate::matcher::{Thresholds, sample_indices};

/// One frame of a video as stored by the hasher.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameIn {
    pub timestamp_s: f64,
    pub quality: u8,
    pub hash: Code,
}

/// The closest frame of the other video.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Nearest {
    /// Index into the other video's frames.
    pub frame: usize,
    pub timestamp_s: f64,
    pub distance: u32,
}

/// One direction of the comparison: how much of this video is found in the other one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Side {
    pub frames: usize,
    /// Frames at or above the quality tolerance.
    pub usable: usize,
    /// Usable frames with a usable frame of the other video within the distance tolerance.
    pub covered: usize,
    /// `covered / usable` in percent (0 without usable frames).
    pub match_pct: f64,
    /// Size of the candidate sample if this video were the query.
    pub sample: usize,
    /// Sample frames with at least one usable frame of the other video within tolerance.
    pub sample_hits: usize,
    /// Per frame: the closest usable frame of the other video; `None` for unusable frames or
    /// when the other video has no usable frame.
    pub nearest: Vec<Option<Nearest>>,
    /// Usable frames per distance bucket of [`BUCKET_BITS`] bits; the last bucket holds
    /// everything from `BUCKETS * BUCKET_BITS` on.
    pub histogram: Vec<usize>,
    /// Median of `other timestamp - own timestamp` over the covered frames: where this video
    /// lies in the other one, if it is a part of it.
    pub offset_s: Option<f64>,
}

/// Width of a histogram bucket in bits.
pub const BUCKET_BITS: u32 = 8;
/// Histogram buckets (the last one is open-ended).
pub const BUCKETS: usize = 17;

/// Distance tolerances shown in the "what if" table.
pub const TOLERANCE_STEPS: [u32; 12] = [0, 8, 16, 24, 31, 40, 48, 56, 64, 72, 80, 96];

/// Coverage of both directions at one distance tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WhatIf {
    pub tolerance: u32,
    pub a_pct: f64,
    pub b_pct: f64,
    pub match_type: Option<MatchType>,
}

/// Why the pair is or is not reported.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum Verdict {
    /// Same SHA-256.
    Exact,
    /// The query video's sample did not hit the other video often enough, so the full
    /// comparison never ran.
    NotCandidate { hits: usize, needed: usize },
    /// Candidate, and the full comparison classifies it.
    Match(MatchType),
    /// Candidate, but neither direction reaches a threshold.
    BelowThresholds,
    /// One of the videos has no usable frames.
    NoUsableFrames,
}

/// Result of [`compare`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    pub a: Side,
    pub b: Side,
    /// Which side the match job used as the query (`true`: `a`).
    pub a_is_query: bool,
    pub verdict: Verdict,
    pub what_if: Vec<WhatIf>,
}

/// Compares two videos with the given thresholds. `a_is_query` says which one the match job
/// checked against the other (the one matched later); only the candidate stage depends on it.
pub fn compare(
    a: &[FrameIn],
    a_sha256: &str,
    b: &[FrameIn],
    b_sha256: &str,
    a_is_query: bool,
    t: &Thresholds,
) -> Comparison {
    let a_side = side(a, b, t);
    let b_side = side(b, a, t);
    let what_if = TOLERANCE_STEPS
        .iter()
        .map(|&tolerance| {
            let a_pct = pct_within(&a_side, tolerance);
            let b_pct = pct_within(&b_side, tolerance);
            WhatIf {
                tolerance,
                a_pct,
                b_pct,
                match_type: classify(a_pct, b_pct, t),
            }
        })
        .collect();
    let query = if a_is_query { &a_side } else { &b_side };
    let verdict = if !a_sha256.is_empty() && a_sha256.eq_ignore_ascii_case(b_sha256) {
        Verdict::Exact
    } else if a_side.usable == 0 || b_side.usable == 0 {
        Verdict::NoUsableFrames
    } else {
        let needed = t.candidate_min_hits.min(query.sample);
        if query.sample_hits < needed {
            Verdict::NotCandidate {
                hits: query.sample_hits,
                needed,
            }
        } else {
            match classify(a_side.match_pct, b_side.match_pct, t) {
                Some(m) => Verdict::Match(m),
                None => Verdict::BelowThresholds,
            }
        }
    };
    Comparison {
        a: a_side,
        b: b_side,
        a_is_query,
        verdict,
        what_if,
    }
}

/// Same rule as the match job.
fn classify(a_pct: f64, b_pct: f64, t: &Thresholds) -> Option<MatchType> {
    if a_pct >= t.match_percent_duplicate && b_pct >= t.match_percent_duplicate {
        Some(MatchType::Perceptual)
    } else if a_pct >= t.match_percent_partial || b_pct >= t.match_percent_partial {
        Some(MatchType::Partial)
    } else {
        None
    }
}

fn pct_within(side: &Side, tolerance: u32) -> f64 {
    if side.usable == 0 {
        return 0.0;
    }
    let n = side
        .nearest
        .iter()
        .flatten()
        .filter(|n| n.distance <= tolerance)
        .count();
    100.0 * n as f64 / side.usable as f64
}

fn side(own: &[FrameIn], other: &[FrameIn], t: &Thresholds) -> Side {
    let usable_other: Vec<usize> = (0..other.len())
        .filter(|&i| other[i].quality >= t.quality_tolerance)
        .collect();
    let usable_own: Vec<usize> = (0..own.len())
        .filter(|&i| own[i].quality >= t.quality_tolerance)
        .collect();
    let mut nearest = vec![None; own.len()];
    let mut histogram = vec![0; BUCKETS];
    for &i in &usable_own {
        let best = usable_other
            .iter()
            .map(|&j| (hamming(&own[i].hash, &other[j].hash), j))
            .min();
        if let Some((distance, j)) = best {
            nearest[i] = Some(Nearest {
                frame: j,
                timestamp_s: other[j].timestamp_s,
                distance,
            });
            histogram[((distance / BUCKET_BITS) as usize).min(BUCKETS - 1)] += 1;
        }
    }
    let tol = t.distance_tolerance.min(HASH_BITS);
    let within = |i: usize| nearest[i].is_some_and(|n: Nearest| n.distance <= tol);
    let covered = usable_own.iter().filter(|&&i| within(i)).count();
    let sample = sample_indices(usable_own.len(), t.sample_size);
    let sample_hits = sample.iter().filter(|&&k| within(usable_own[k])).count();
    let mut offsets: Vec<f64> = usable_own
        .iter()
        .filter(|&&i| within(i))
        .filter_map(|&i| nearest[i].map(|n| n.timestamp_s - own[i].timestamp_s))
        .collect();
    offsets.sort_by(f64::total_cmp);
    let offset_s = (!offsets.is_empty()).then(|| offsets[offsets.len() / 2]);
    Side {
        frames: own.len(),
        usable: usable_own.len(),
        covered,
        match_pct: if usable_own.is_empty() {
            0.0
        } else {
            100.0 * covered as f64 / usable_own.len() as f64
        },
        sample: sample.len(),
        sample_hits,
        nearest,
        histogram,
        offset_s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    fn frames(rng: &mut StdRng, n: usize, start_s: f64) -> Vec<FrameIn> {
        (0..n)
            .map(|i| FrameIn {
                timestamp_s: start_s + i as f64,
                quality: 90,
                hash: rng.random(),
            })
            .collect()
    }

    fn flip(f: &[FrameIn], bits: usize, shift_s: f64) -> Vec<FrameIn> {
        f.iter()
            .map(|f| {
                let mut f = *f;
                for byte in f.hash.iter_mut().take(bits) {
                    *byte ^= 1;
                }
                f.timestamp_s += shift_s;
                f
            })
            .collect()
    }

    #[test]
    fn a_cut_part_is_partial_with_its_offset() {
        let mut rng = StdRng::seed_from_u64(1);
        let t = Thresholds::default();
        let long = frames(&mut rng, 200, 0.0);
        // Frames 50..90 of the long video, starting at 0 s in the clip.
        let clip = flip(&long[50..90], 5, -50.0);
        let c = compare(&clip, "c", &long, "l", true, &t);
        assert_eq!(c.verdict, Verdict::Match(MatchType::Partial));
        assert_eq!(c.a.covered, 40);
        assert_eq!(c.a.match_pct, 100.0);
        assert_eq!(c.b.covered, 40);
        assert_eq!(c.a.offset_s, Some(50.0));
        assert_eq!(c.b.offset_s, Some(-50.0));
        assert_eq!(c.a.histogram[0], 40);
        assert_eq!(c.a.nearest[0].unwrap().frame, 50);
        assert_eq!(c.a.nearest[0].unwrap().distance, 5);
        // Tolerance 0 finds nothing.
        assert_eq!(c.what_if[0].a_pct, 0.0);
        assert_eq!(c.what_if[0].match_type, None);
    }

    #[test]
    fn too_few_sample_hits_is_not_a_candidate() {
        let mut rng = StdRng::seed_from_u64(2);
        let t = Thresholds::default();
        // 64 frames: all of them are in the sample.
        let a = frames(&mut rng, 64, 0.0);
        let mut b = frames(&mut rng, 64, 0.0);
        // Five frames in common: below candidate_min_hits (8).
        b[..5].copy_from_slice(&a[..5]);
        let c = compare(&a, "a", &b, "b", true, &t);
        assert_eq!(c.verdict, Verdict::NotCandidate { hits: 5, needed: 8 });
        assert_eq!(c.a.covered, 5);
    }

    #[test]
    fn exact_and_unusable() {
        let mut rng = StdRng::seed_from_u64(3);
        let t = Thresholds::default();
        let a = frames(&mut rng, 10, 0.0);
        assert_eq!(
            compare(&a, "AB", &a, "ab", false, &t).verdict,
            Verdict::Exact
        );
        let mut dark = a.clone();
        for f in &mut dark {
            f.quality = 10;
        }
        let c = compare(&a, "a", &dark, "b", false, &t);
        assert_eq!(c.verdict, Verdict::NoUsableFrames);
        assert!(c.a.nearest.iter().all(Option::is_none));
        assert_eq!(c.b.usable, 0);
    }
}
