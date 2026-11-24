//! Qualitätsvergleich bei Duplikaten (Design-Doc 5.7).
//!
//! [`compare`] ist eine reine Funktion: Sie vergleicht die Metadaten eines neu eingelieferten
//! Videos mit den **Quell-Metadaten** (`src_*`-Felder, Design-Doc 8.2) des Bestandsvideos und
//! liefert ein [`Comparison`], das als JSON in `duplicates.comparison` gespeichert wird.
//!
//! Die Kriterien werden lexikografisch in der konfigurierten Reihenfolge ausgewertet: Das erste
//! Kriterium, bei dem sich die beiden Videos (über die jeweilige Toleranz hinaus) unterscheiden,
//! entscheidet. Kriterien, die nicht in [`QualityConfig::order`] stehen, werden nicht ausgewertet.
//! Fehlen Werte auf einer Seite, ist das Kriterium `unknown` und entscheidet nicht. Entscheidet
//! kein Kriterium, gilt das neue Video als *nicht* besser (der Bestand bleibt).

// Wird erst mit der Duplikat-Entscheidung (#24) aus `main` aufgerufen.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Eingabe für den Vergleich, angelehnt an die `src_*`-Felder aus Design-Doc 8.2.
///
/// Bewusst ein eigenes, kleines Struct: Es wird später auf das ffprobe-Metadatenmodell (#6)
/// bzw. auf eine `videos`-Zeile abgebildet. Alle Felder sind optional, weil ffprobe nicht immer
/// alles liefert.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoQuality {
    /// `src_width`
    pub width: Option<u32>,
    /// `src_height`
    pub height: Option<u32>,
    /// `duration_s`, in Sekunden
    pub duration_s: Option<f64>,
    /// `src_fps`
    pub fps: Option<f64>,
    /// `src_bit_depth`, z. B. 8 oder 10
    pub bit_depth: Option<u32>,
    /// `src_hdr`, z. B. `hdr10`, `hlg`, `dolby_vision`; `None`, leer, `sdr` oder `none` = SDR
    pub hdr: Option<String>,
    /// `src_video_codec`, ffprobe-Codecname, z. B. `h264`, `hevc`, `av1`
    pub video_codec: Option<String>,
    /// Video-Bitrate in Bit/s; ersatzweise die Gesamtbitrate `src_bitrate`
    pub video_bitrate: Option<u64>,
    /// Kanäle der besten Audiospur
    pub audio_channels: Option<u32>,
    /// Bitrate der besten Audiospur in Bit/s
    pub audio_bitrate: Option<u64>,
}

/// Ein Vergleichskriterium aus Design-Doc 5.7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Criterion {
    /// Pixelanzahl (Breite × Höhe)
    Resolution,
    /// Dauer; bei Ausschnitten entscheidend
    Duration,
    /// HDR vor SDR, danach Farbtiefe in Bit
    ColorDepth,
    /// Bit pro Pixel und Frame, normiert auf H.264 über den Codec-Effizienzfaktor
    EffectiveQuality,
    /// Audio-Kanäle, danach Audio-Bitrate
    Audio,
}

impl Criterion {
    /// Standardreihenfolge nach Design-Doc 5.7.
    pub const DEFAULT_ORDER: [Criterion; 5] = [
        Criterion::Resolution,
        Criterion::Duration,
        Criterion::ColorDepth,
        Criterion::EffectiveQuality,
        Criterion::Audio,
    ];
}

/// Einstellungen für den Qualitätsvergleich (Teil der Analyzer-Konfiguration, Design-Doc 4.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityConfig {
    /// Reihenfolge der Kriterien; nicht aufgeführte Kriterien werden ignoriert.
    pub order: Vec<Criterion>,
    /// Absolute Toleranz in Sekunden, unterhalb derer zwei Dauern als gleich gelten.
    pub duration_tolerance_s: f64,
    /// Relative Toleranz (0.1 = 10 %) für die effektive Qualität.
    pub effective_quality_tolerance: f64,
    /// Relative Toleranz (0.1 = 10 %) für die Audio-Bitrate.
    pub audio_bitrate_tolerance: f64,
    /// Codec-Effizienzfaktoren: benötigte Bitrate relativ zu H.264 für gleiche Bildqualität.
    ///
    /// Schlüssel sind ffprobe-Codecnamen (klein geschrieben; gängige Aliasse wie `h265`, `avc1`
    /// oder `av01` werden normalisiert). Startwerte – grobe Faustwerte, mit dem Testset zu
    /// kalibrieren:
    ///
    /// | Codec | Faktor | Bedeutung |
    /// |---|---|---|
    /// | `h264` | 1.0 | Referenz |
    /// | `hevc` | 0.6 | braucht ca. 60 % der H.264-Bitrate |
    /// | `vp9`  | 0.6 | etwa wie HEVC |
    /// | `av1`  | 0.5 | braucht ca. 50 % der H.264-Bitrate |
    ///
    /// Die effektive Qualität ist `bitrate / (Breite × Höhe × fps) / Faktor`.
    pub codec_efficiency: BTreeMap<String, f64>,
    /// Faktor für Codecs, die nicht in `codec_efficiency` stehen oder unbekannt sind.
    pub default_codec_efficiency: f64,
}

impl Default for QualityConfig {
    fn default() -> Self {
        Self {
            order: Criterion::DEFAULT_ORDER.to_vec(),
            duration_tolerance_s: 2.0,
            effective_quality_tolerance: 0.1,
            audio_bitrate_tolerance: 0.1,
            codec_efficiency: [("h264", 1.0), ("hevc", 0.6), ("vp9", 0.6), ("av1", 0.5)]
                .into_iter()
                .map(|(codec, factor)| (codec.to_owned(), factor))
                .collect(),
            default_codec_efficiency: 1.0,
        }
    }
}

/// Fehler in einer [`QualityConfig`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum QualityConfigError {
    #[error("Kriterium {0:?} kommt in der Reihenfolge mehrfach vor")]
    DuplicateCriterion(Criterion),
    #[error("{name} muss eine endliche, nicht negative Zahl sein (ist {value})")]
    InvalidTolerance { name: &'static str, value: f64 },
    #[error("Codec-Effizienzfaktor für {codec} muss endlich und größer als 0 sein (ist {value})")]
    InvalidCodecEfficiency { codec: String, value: f64 },
}

impl QualityConfig {
    /// Prüft die Konfiguration, bevor sie übernommen wird.
    pub fn validate(&self) -> Result<(), QualityConfigError> {
        for (i, criterion) in self.order.iter().enumerate() {
            if self.order[..i].contains(criterion) {
                return Err(QualityConfigError::DuplicateCriterion(*criterion));
            }
        }
        for (name, value) in [
            ("duration_tolerance_s", self.duration_tolerance_s),
            (
                "effective_quality_tolerance",
                self.effective_quality_tolerance,
            ),
            ("audio_bitrate_tolerance", self.audio_bitrate_tolerance),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(QualityConfigError::InvalidTolerance { name, value });
            }
        }
        let factors = self
            .codec_efficiency
            .iter()
            .map(|(codec, value)| (codec.as_str(), *value))
            .chain([("<default>", self.default_codec_efficiency)]);
        for (codec, value) in factors {
            if !is_valid_factor(value) {
                return Err(QualityConfigError::InvalidCodecEfficiency {
                    codec: codec.to_owned(),
                    value,
                });
            }
        }
        Ok(())
    }

    /// Effizienzfaktor für einen (ggf. unnormalisierten) Codecnamen.
    fn efficiency(&self, codec: Option<&str>) -> (Option<String>, f64) {
        let Some(codec) = codec else {
            return (None, self.default_codec_efficiency);
        };
        let normalized = normalize_codec(codec);
        let factor = self
            .codec_efficiency
            .iter()
            .find(|(key, _)| normalize_codec(key) == normalized)
            .map_or(self.default_codec_efficiency, |(_, factor)| *factor);
        (Some(normalized), factor)
    }
}

fn is_valid_factor(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// Normalisiert gängige Codec-Aliasse auf ffprobe-Codecnamen.
fn normalize_codec(codec: &str) -> String {
    let lower = codec.trim().to_ascii_lowercase();
    match lower.as_str() {
        "avc" | "avc1" | "h.264" | "x264" => "h264".to_owned(),
        "h265" | "h.265" | "hvc1" | "hev1" | "x265" => "hevc".to_owned(),
        "vp09" => "vp9".to_owned(),
        "av01" | "libaom-av1" | "libsvtav1" => "av1".to_owned(),
        _ => lower,
    }
}

/// Ergebnis eines einzelnen Kriteriums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    NewBetter,
    ExistingBetter,
    /// Gleich bzw. innerhalb der Toleranz
    Equal,
    /// Mindestens eine Seite hat keine verwertbaren Werte
    Unknown,
}

/// Für die UI aufbereitete Werte einer Seite; nur die zum Kriterium gehörenden Felder sind gesetzt.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CriterionValues {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixels: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec_efficiency: Option<f64>,
    /// Bit pro Pixel und Frame, ungewichtet
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits_per_pixel_frame: Option<f64>,
    /// `bits_per_pixel_frame / codec_efficiency` (H.264-Äquivalent)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_quality: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_bitrate: Option<u64>,
}

/// Ergebnis eines Kriteriums inkl. der verglichenen Werte beider Seiten.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CriterionResult {
    pub criterion: Criterion,
    pub outcome: Outcome,
    pub new: CriterionValues,
    pub existing: CriterionValues,
}

/// Gesamtergebnis; wird als JSON in `duplicates.comparison` gespeichert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// `true`, wenn das neue Video nach der konfigurierten Reihenfolge vorne liegt.
    pub new_is_better: bool,
    /// Das Kriterium, das entschieden hat; `None`, wenn alle gleich oder unbekannt waren.
    pub decided_by: Option<Criterion>,
    /// Alle ausgewerteten Kriterien in der konfigurierten Reihenfolge.
    pub criteria: Vec<CriterionResult>,
}

/// Vergleicht ein neues Video mit den Quell-Metadaten des Bestandsvideos (Design-Doc 5.7).
pub fn compare(new: &VideoQuality, existing: &VideoQuality, config: &QualityConfig) -> Comparison {
    let criteria: Vec<CriterionResult> = config
        .order
        .iter()
        .map(|&criterion| evaluate(criterion, new, existing, config))
        .collect();
    let decisive = criteria
        .iter()
        .find(|r| matches!(r.outcome, Outcome::NewBetter | Outcome::ExistingBetter));
    Comparison {
        new_is_better: decisive.is_some_and(|r| r.outcome == Outcome::NewBetter),
        decided_by: decisive.map(|r| r.criterion),
        criteria,
    }
}

fn evaluate(
    criterion: Criterion,
    new: &VideoQuality,
    existing: &VideoQuality,
    config: &QualityConfig,
) -> CriterionResult {
    let (outcome, new_values, existing_values) = match criterion {
        Criterion::Resolution => {
            let (n, e) = (resolution_values(new), resolution_values(existing));
            (compare_ord(n.pixels, e.pixels), n, e)
        }
        Criterion::Duration => {
            let (n, e) = (duration_values(new), duration_values(existing));
            let outcome = compare_abs(n.duration_s, e.duration_s, config.duration_tolerance_s);
            (outcome, n, e)
        }
        Criterion::ColorDepth => {
            let (n, e) = (color_values(new), color_values(existing));
            let outcome = match compare_ord(n.hdr, e.hdr) {
                Outcome::Equal => compare_ord(n.bit_depth, e.bit_depth),
                other => other,
            };
            (outcome, n, e)
        }
        Criterion::EffectiveQuality => {
            let n = effective_quality_values(new, config);
            let e = effective_quality_values(existing, config);
            let outcome = compare_rel(
                n.effective_quality,
                e.effective_quality,
                config.effective_quality_tolerance,
            );
            (outcome, n, e)
        }
        Criterion::Audio => {
            let (n, e) = (audio_values(new), audio_values(existing));
            let outcome = match compare_ord(n.audio_channels, e.audio_channels) {
                Outcome::Equal | Outcome::Unknown => compare_rel(
                    n.audio_bitrate.map(|b| b as f64),
                    e.audio_bitrate.map(|b| b as f64),
                    config.audio_bitrate_tolerance,
                ),
                other => other,
            };
            (outcome, n, e)
        }
    };
    CriterionResult {
        criterion,
        outcome,
        new: new_values,
        existing: existing_values,
    }
}

fn resolution_values(v: &VideoQuality) -> CriterionValues {
    CriterionValues {
        width: v.width,
        height: v.height,
        pixels: pixels(v),
        ..Default::default()
    }
}

fn duration_values(v: &VideoQuality) -> CriterionValues {
    CriterionValues {
        duration_s: v.duration_s.filter(|d| d.is_finite() && *d >= 0.0),
        ..Default::default()
    }
}

fn color_values(v: &VideoQuality) -> CriterionValues {
    CriterionValues {
        hdr: Some(is_hdr(v.hdr.as_deref())),
        bit_depth: v.bit_depth.filter(|d| *d > 0),
        ..Default::default()
    }
}

fn effective_quality_values(v: &VideoQuality, config: &QualityConfig) -> CriterionValues {
    let (codec, factor) = config.efficiency(v.video_codec.as_deref());
    let bits_per_pixel_frame = match (v.video_bitrate, pixels(v), v.fps) {
        (Some(bitrate), Some(pixels), Some(fps)) if bitrate > 0 && fps.is_finite() && fps > 0.0 => {
            Some(bitrate as f64 / (pixels as f64 * fps))
        }
        _ => None,
    };
    let factor = is_valid_factor(factor).then_some(factor);
    CriterionValues {
        video_codec: codec,
        codec_efficiency: factor,
        bits_per_pixel_frame,
        effective_quality: bits_per_pixel_frame.zip(factor).map(|(bpp, f)| bpp / f),
        ..Default::default()
    }
}

fn audio_values(v: &VideoQuality) -> CriterionValues {
    CriterionValues {
        audio_channels: v.audio_channels,
        audio_bitrate: v.audio_bitrate.filter(|b| *b > 0),
        ..Default::default()
    }
}

fn pixels(v: &VideoQuality) -> Option<u64> {
    match (v.width, v.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(u64::from(w) * u64::from(h)),
        _ => None,
    }
}

fn is_hdr(hdr: Option<&str>) -> bool {
    hdr.map(|s| s.trim().to_ascii_lowercase())
        .is_some_and(|s| !matches!(s.as_str(), "" | "sdr" | "none"))
}

fn compare_ord<T: Ord>(new: Option<T>, existing: Option<T>) -> Outcome {
    match (new, existing) {
        (Some(n), Some(e)) => match n.cmp(&e) {
            std::cmp::Ordering::Greater => Outcome::NewBetter,
            std::cmp::Ordering::Less => Outcome::ExistingBetter,
            std::cmp::Ordering::Equal => Outcome::Equal,
        },
        _ => Outcome::Unknown,
    }
}

/// Vergleich mit absoluter Toleranz.
fn compare_abs(new: Option<f64>, existing: Option<f64>, tolerance: f64) -> Outcome {
    match (new, existing) {
        (Some(n), Some(e)) if n > e + tolerance => Outcome::NewBetter,
        (Some(n), Some(e)) if e > n + tolerance => Outcome::ExistingBetter,
        (Some(_), Some(_)) => Outcome::Equal,
        _ => Outcome::Unknown,
    }
}

/// Vergleich mit relativer Toleranz bezogen auf den kleineren Wert.
fn compare_rel(new: Option<f64>, existing: Option<f64>, tolerance: f64) -> Outcome {
    match (new, existing) {
        (Some(n), Some(e)) if n > e * (1.0 + tolerance) => Outcome::NewBetter,
        (Some(n), Some(e)) if e > n * (1.0 + tolerance) => Outcome::ExistingBetter,
        (Some(_), Some(_)) => Outcome::Equal,
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1080p, 60 s, 8 Bit SDR, H.264 mit 8 Mbit/s, Stereo 192 kbit/s.
    fn base() -> VideoQuality {
        VideoQuality {
            width: Some(1920),
            height: Some(1080),
            duration_s: Some(60.0),
            fps: Some(30.0),
            bit_depth: Some(8),
            hdr: None,
            video_codec: Some("h264".into()),
            video_bitrate: Some(8_000_000),
            audio_channels: Some(2),
            audio_bitrate: Some(192_000),
        }
    }

    fn only(criterion: Criterion) -> QualityConfig {
        QualityConfig {
            order: vec![criterion],
            ..Default::default()
        }
    }

    fn outcome(cmp: &Comparison, criterion: Criterion) -> Outcome {
        cmp.criteria
            .iter()
            .find(|r| r.criterion == criterion)
            .map(|r| r.outcome)
            .expect("criterion evaluated")
    }

    #[test]
    fn identical_videos_keep_existing() {
        let cmp = compare(&base(), &base(), &QualityConfig::default());
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.decided_by, None);
        assert_eq!(cmp.criteria.len(), 5);
        assert!(cmp.criteria.iter().all(|r| r.outcome == Outcome::Equal));
    }

    // --- Einzelkriterien ---

    #[test]
    fn resolution_higher_wins() {
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            ..base()
        };
        let cmp = compare(&new, &base(), &only(Criterion::Resolution));
        assert!(cmp.new_is_better);
        assert_eq!(cmp.decided_by, Some(Criterion::Resolution));
        assert_eq!(cmp.criteria[0].new.pixels, Some(3840 * 2160));

        let cmp = compare(&base(), &new, &only(Criterion::Resolution));
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.decided_by, Some(Criterion::Resolution));
    }

    #[test]
    fn duration_longer_wins_beyond_tolerance() {
        let longer = VideoQuality {
            duration_s: Some(65.0),
            ..base()
        };
        let cmp = compare(&longer, &base(), &only(Criterion::Duration));
        assert_eq!(outcome(&cmp, Criterion::Duration), Outcome::NewBetter);
        assert!(cmp.new_is_better);

        let cmp = compare(&base(), &longer, &only(Criterion::Duration));
        assert_eq!(outcome(&cmp, Criterion::Duration), Outcome::ExistingBetter);

        let barely = VideoQuality {
            duration_s: Some(61.5),
            ..base()
        };
        let cmp = compare(&barely, &base(), &only(Criterion::Duration));
        assert_eq!(outcome(&cmp, Criterion::Duration), Outcome::Equal);
    }

    #[test]
    fn color_depth_hdr_beats_sdr_and_higher_bit_depth_wins() {
        let ten_bit = VideoQuality {
            bit_depth: Some(10),
            ..base()
        };
        let cmp = compare(&ten_bit, &base(), &only(Criterion::ColorDepth));
        assert_eq!(outcome(&cmp, Criterion::ColorDepth), Outcome::NewBetter);

        // HDR mit 10 Bit schlägt SDR mit 10 Bit; HDR schlägt auch eine höhere Bittiefe ohne HDR.
        let hdr = VideoQuality {
            hdr: Some("hdr10".into()),
            bit_depth: Some(10),
            ..base()
        };
        let sdr_12 = VideoQuality {
            hdr: Some("sdr".into()),
            bit_depth: Some(12),
            ..base()
        };
        let cmp = compare(&hdr, &ten_bit, &only(Criterion::ColorDepth));
        assert_eq!(outcome(&cmp, Criterion::ColorDepth), Outcome::NewBetter);
        let cmp = compare(&sdr_12, &hdr, &only(Criterion::ColorDepth));
        assert_eq!(
            outcome(&cmp, Criterion::ColorDepth),
            Outcome::ExistingBetter
        );
    }

    #[test]
    fn effective_quality_weighs_codec_efficiency() {
        // HEVC mit 6 Mbit/s entspricht 10 Mbit/s H.264 und schlägt damit 8 Mbit/s H.264.
        let hevc = VideoQuality {
            video_codec: Some("hevc".into()),
            video_bitrate: Some(6_000_000),
            ..base()
        };
        let cmp = compare(&hevc, &base(), &only(Criterion::EffectiveQuality));
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::NewBetter
        );
        let values = &cmp.criteria[0].new;
        assert_eq!(values.codec_efficiency, Some(0.6));
        let bpp = 6_000_000.0 / (1920.0 * 1080.0 * 30.0);
        assert!((values.bits_per_pixel_frame.unwrap() - bpp).abs() < 1e-12);
        assert!((values.effective_quality.unwrap() - bpp / 0.6).abs() < 1e-12);

        // Ohne Gewichtung (alle Faktoren 1.0) wäre H.264 vorne.
        let mut unweighted = only(Criterion::EffectiveQuality);
        unweighted.codec_efficiency.insert("hevc".into(), 1.0);
        let cmp = compare(&hevc, &base(), &unweighted);
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::ExistingBetter
        );

        // Innerhalb der Toleranz (10 %) gleich: AV1 4,2 Mbit/s ≈ 8,4 Mbit/s H.264.
        let av1 = VideoQuality {
            video_codec: Some("av01".into()),
            video_bitrate: Some(4_200_000),
            ..base()
        };
        let cmp = compare(&av1, &base(), &only(Criterion::EffectiveQuality));
        assert_eq!(outcome(&cmp, Criterion::EffectiveQuality), Outcome::Equal);
        assert_eq!(cmp.criteria[0].new.video_codec.as_deref(), Some("av1"));
    }

    #[test]
    fn effective_quality_is_per_pixel_and_frame() {
        // Gleiche Bitrate, aber doppelte Framerate → halbe Bit pro Pixel und Frame.
        let fps60 = VideoQuality {
            fps: Some(60.0),
            ..base()
        };
        let cmp = compare(&fps60, &base(), &only(Criterion::EffectiveQuality));
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::ExistingBetter
        );
    }

    #[test]
    fn unknown_codec_uses_default_efficiency() {
        let config = QualityConfig {
            default_codec_efficiency: 2.0,
            ..only(Criterion::EffectiveQuality)
        };
        let new = VideoQuality {
            video_codec: Some("mpeg2video".into()),
            ..base()
        };
        let cmp = compare(&new, &base(), &config);
        assert_eq!(cmp.criteria[0].new.codec_efficiency, Some(2.0));
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::ExistingBetter
        );
    }

    #[test]
    fn audio_channels_first_then_bitrate() {
        let surround = VideoQuality {
            audio_channels: Some(6),
            audio_bitrate: Some(128_000),
            ..base()
        };
        let cmp = compare(&surround, &base(), &only(Criterion::Audio));
        assert_eq!(outcome(&cmp, Criterion::Audio), Outcome::NewBetter);

        let better_bitrate = VideoQuality {
            audio_bitrate: Some(320_000),
            ..base()
        };
        let cmp = compare(&better_bitrate, &base(), &only(Criterion::Audio));
        assert_eq!(outcome(&cmp, Criterion::Audio), Outcome::NewBetter);

        let cmp = compare(&base(), &better_bitrate, &only(Criterion::Audio));
        assert_eq!(outcome(&cmp, Criterion::Audio), Outcome::ExistingBetter);
    }

    #[test]
    fn missing_values_are_unknown_and_do_not_decide() {
        let unknown = VideoQuality::default();
        let cmp = compare(&unknown, &base(), &QualityConfig::default());
        for criterion in [
            Criterion::Resolution,
            Criterion::Duration,
            Criterion::EffectiveQuality,
            Criterion::Audio,
        ] {
            assert_eq!(outcome(&cmp, criterion), Outcome::Unknown, "{criterion:?}");
        }
        // Fehlendes HDR-Feld gilt als SDR; ohne Bittiefe ist der Rest unbekannt.
        assert_eq!(outcome(&cmp, Criterion::ColorDepth), Outcome::Unknown);
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.decided_by, None);
    }

    #[test]
    fn unknown_criterion_is_skipped_for_next_one() {
        let new = VideoQuality {
            width: None,
            duration_s: Some(120.0),
            ..base()
        };
        let cmp = compare(&new, &base(), &QualityConfig::default());
        assert_eq!(outcome(&cmp, Criterion::Resolution), Outcome::Unknown);
        assert_eq!(cmp.decided_by, Some(Criterion::Duration));
        assert!(cmp.new_is_better);
    }

    // --- Reihenfolge ---

    #[test]
    fn higher_criterion_beats_lower_ones() {
        // Neu: höhere Auflösung, aber in allen anderen Kriterien schlechter.
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            duration_s: Some(30.0),
            bit_depth: Some(8),
            video_bitrate: Some(2_000_000),
            audio_channels: Some(1),
            audio_bitrate: Some(64_000),
            ..base()
        };
        let existing = VideoQuality {
            bit_depth: Some(10),
            hdr: Some("hdr10".into()),
            audio_channels: Some(6),
            ..base()
        };
        let cmp = compare(&new, &existing, &QualityConfig::default());
        assert!(cmp.new_is_better);
        assert_eq!(cmp.decided_by, Some(Criterion::Resolution));
        let outcomes: Vec<_> = cmp.criteria.iter().map(|r| r.outcome).collect();
        assert_eq!(
            outcomes,
            [
                Outcome::NewBetter,
                Outcome::ExistingBetter,
                Outcome::ExistingBetter,
                Outcome::ExistingBetter,
                Outcome::ExistingBetter,
            ]
        );
    }

    #[test]
    fn each_criterion_beats_all_following_ones() {
        // Für jede Position i: neu ist bei Kriterium i besser, bei allen späteren schlechter.
        let better: [fn(&mut VideoQuality); 5] = [
            |v| v.width = Some(3840),
            |v| v.duration_s = Some(90.0),
            |v| v.bit_depth = Some(10),
            |v| v.video_bitrate = Some(16_000_000),
            |v| v.audio_channels = Some(6),
        ];
        let worse: [fn(&mut VideoQuality); 5] = [
            |v| v.width = Some(1280),
            |v| v.duration_s = Some(30.0),
            |v| v.bit_depth = Some(6),
            |v| v.video_bitrate = Some(2_000_000),
            |v| v.audio_channels = Some(1),
        ];
        let config = QualityConfig::default();
        for i in 0..5 {
            let mut new = base();
            better[i](&mut new);
            for apply in &worse[i + 1..] {
                apply(&mut new);
            }
            let cmp = compare(&new, &base(), &config);
            assert_eq!(cmp.decided_by, Some(config.order[i]), "position {i}");
            assert!(cmp.new_is_better, "position {i}");
        }
    }

    #[test]
    fn partial_clip_longer_duration_decides_at_same_resolution() {
        // Ausschnitt-Fall: Bestand ist ein 45-s-Ausschnitt mit besserer Farbtiefe und Bitrate,
        // das neue Video ist das vollständige 5-Minuten-Video in gleicher Auflösung.
        let full = VideoQuality {
            duration_s: Some(300.0),
            video_bitrate: Some(4_000_000),
            ..base()
        };
        let clip = VideoQuality {
            duration_s: Some(45.0),
            bit_depth: Some(10),
            video_bitrate: Some(12_000_000),
            ..base()
        };
        let cmp = compare(&full, &clip, &QualityConfig::default());
        assert_eq!(outcome(&cmp, Criterion::Resolution), Outcome::Equal);
        assert_eq!(cmp.decided_by, Some(Criterion::Duration));
        assert!(cmp.new_is_better);

        // Umgekehrt: Der Ausschnitt ist nicht besser als das vollständige Bestandsvideo.
        let cmp = compare(&clip, &full, &QualityConfig::default());
        assert_eq!(cmp.decided_by, Some(Criterion::Duration));
        assert!(!cmp.new_is_better);
    }

    #[test]
    fn configured_order_changes_result() {
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            audio_channels: Some(1),
            ..base()
        };
        let cmp = compare(&new, &base(), &QualityConfig::default());
        assert!(cmp.new_is_better);
        assert_eq!(cmp.decided_by, Some(Criterion::Resolution));

        let audio_first = QualityConfig {
            order: vec![Criterion::Audio, Criterion::Resolution],
            ..Default::default()
        };
        let cmp = compare(&new, &base(), &audio_first);
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.decided_by, Some(Criterion::Audio));
        let order: Vec<_> = cmp.criteria.iter().map(|r| r.criterion).collect();
        assert_eq!(order, [Criterion::Audio, Criterion::Resolution]);

        // Aus der Reihenfolge entferntes Kriterium wird nicht ausgewertet.
        let no_resolution = QualityConfig {
            order: vec![Criterion::Duration, Criterion::Audio],
            ..Default::default()
        };
        let cmp = compare(&new, &base(), &no_resolution);
        assert_eq!(cmp.decided_by, Some(Criterion::Audio));
        assert!(
            cmp.criteria
                .iter()
                .all(|r| r.criterion != Criterion::Resolution)
        );
    }

    #[test]
    fn configured_order_from_json_changes_result() {
        let config: QualityConfig =
            serde_json::from_str(r#"{"order": ["duration", "resolution"]}"#).unwrap();
        assert_eq!(
            config.codec_efficiency,
            QualityConfig::default().codec_efficiency
        );
        config.validate().unwrap();

        let shorter_4k = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            duration_s: Some(30.0),
            ..base()
        };
        let cmp = compare(&shorter_4k, &base(), &config);
        assert_eq!(cmp.decided_by, Some(Criterion::Duration));
        assert!(!cmp.new_is_better);
        assert!(compare(&shorter_4k, &base(), &QualityConfig::default()).new_is_better);
    }

    // --- Konfiguration und Serialisierung ---

    #[test]
    fn default_config_is_valid() {
        let config = QualityConfig::default();
        config.validate().unwrap();
        assert_eq!(config.order, Criterion::DEFAULT_ORDER);
        assert_eq!(config.codec_efficiency["h264"], 1.0);
        assert_eq!(config.codec_efficiency["hevc"], 0.6);
        assert_eq!(config.codec_efficiency["vp9"], 0.6);
        assert_eq!(config.codec_efficiency["av1"], 0.5);
    }

    #[test]
    fn invalid_config_is_rejected() {
        let duplicate = QualityConfig {
            order: vec![Criterion::Duration, Criterion::Duration],
            ..Default::default()
        };
        assert_eq!(
            duplicate.validate(),
            Err(QualityConfigError::DuplicateCriterion(Criterion::Duration))
        );

        let mut zero_factor = QualityConfig::default();
        zero_factor.codec_efficiency.insert("av1".into(), 0.0);
        assert!(matches!(
            zero_factor.validate(),
            Err(QualityConfigError::InvalidCodecEfficiency { .. })
        ));

        let negative_tolerance = QualityConfig {
            duration_tolerance_s: -1.0,
            ..Default::default()
        };
        assert!(matches!(
            negative_tolerance.validate(),
            Err(QualityConfigError::InvalidTolerance {
                name: "duration_tolerance_s",
                ..
            })
        ));
    }

    #[test]
    fn invalid_factor_makes_effective_quality_unknown() {
        let mut config = only(Criterion::EffectiveQuality);
        config.codec_efficiency.insert("h264".into(), 0.0);
        let cmp = compare(&base(), &base(), &config);
        assert_eq!(outcome(&cmp, Criterion::EffectiveQuality), Outcome::Unknown);
    }

    #[test]
    fn comparison_serializes_to_json_for_duplicates_table() {
        let new = VideoQuality {
            duration_s: Some(120.0),
            ..base()
        };
        let cmp = compare(&new, &base(), &QualityConfig::default());
        let json = serde_json::to_value(&cmp).unwrap();
        assert_eq!(json["new_is_better"], true);
        assert_eq!(json["decided_by"], "duration");
        assert_eq!(json["criteria"][0]["criterion"], "resolution");
        assert_eq!(json["criteria"][0]["outcome"], "equal");
        assert_eq!(json["criteria"][1]["new"]["duration_s"], 120.0);
        // Nur die zum Kriterium gehörenden Werte werden geschrieben.
        assert!(json["criteria"][1]["new"].get("width").is_none());

        let back: Comparison = serde_json::from_value(json).unwrap();
        assert_eq!(back, cmp);
    }
}
