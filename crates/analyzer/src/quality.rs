//! Qualitätsvergleich bei Duplikaten (Design-Doc 5.7).
//!
//! [`compare`] ist eine reine Funktion: Sie vergleicht die Metadaten eines neu eingelieferten
//! Videos mit den **Quell-Metadaten** (`src_*`-Felder, Design-Doc 8.2) des Bestandsvideos und
//! liefert ein [`Comparison`], das als JSON in `duplicates.comparison` gespeichert wird.
//!
//! Bewertung nach `quality_comparison` in `schemas/config/analyzer.schema.json`: Jedes aktive
//! Kriterium ergibt +1 (neues Video besser), −1 (schlechter) oder 0 (gleich bzw. unbekannt). Die
//! Summe aus Vorzeichen × Gewicht entscheidet; das neue Video ist besser, wenn sie größer als 0
//! ist. Ist jedes Gewicht größer als die Summe aller kleineren (Standard 16/8/4/2/1), entspricht
//! das einem strikten Vergleich in absteigender Gewichtsreihenfolge. Die Listenreihenfolge
//! bestimmt nur die Anzeige.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use vp_common::generated::{
    CatalogVideoGetResponseV1Media, CatalogVideoGetResponseV1MediaHdr, QualityComparison,
    QualityComparisonCriteriaItem, QualityComparisonCriteriaItemResult, QualityComparisonCriterion,
};
use vp_common::probe::{HdrFormat, ProbeInfo};

/// Zwei Dauern gelten als gleich, wenn sie höchstens so viele Sekunden auseinander liegen.
pub const DURATION_TOLERANCE_S: f64 = 2.0;
/// Relative Toleranz (10 %), innerhalb derer die effektive Qualität als gleich gilt.
pub const EFFECTIVE_QUALITY_TOLERANCE: f64 = 0.1;
/// Relative Toleranz (10 %), innerhalb derer Audio-Bitraten als gleich gelten.
pub const AUDIO_BITRATE_TOLERANCE: f64 = 0.1;
/// Effizienzfaktor für Codecs, die nicht in [`QualityConfig::codec_efficiency`] stehen.
pub const UNKNOWN_CODEC_EFFICIENCY: f64 = 1.0;

/// Eingabe für den Vergleich, angelehnt an die `src_*`-Felder aus Design-Doc 8.2.
///
/// Für ein neues Video entsteht sie per `From<&ProbeInfo>`; für das Bestandsvideo wird sie aus den
/// `src_*`-Spalten der `videos`-Zeile befüllt. Alle Felder sind optional, weil nicht jede Quelle
/// alles liefert; fehlende Werte machen das betroffene Kriterium `unknown`.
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
    pub bit_depth: Option<u8>,
    /// `src_hdr`; `None` gilt als SDR
    pub hdr: Option<HdrFormat>,
    /// `src_video_codec`, ffprobe-`codec_name`, z. B. `h264`, `hevc`, `av1`
    pub video_codec: Option<String>,
    /// `src_bitrate` (Gesamtbitrate in Bit/s)
    pub bitrate: Option<u64>,
    /// Kanäle der besten Audiospur
    pub audio_channels: Option<u32>,
    /// Bitrate der besten Audiospur in Bit/s
    pub audio_bitrate: Option<u64>,
    /// `src_video_bitrate`: Gesamtbitrate minus bekannte Audiobitraten
    pub video_bitrate: Option<u64>,
}

impl From<&ProbeInfo> for VideoQuality {
    fn from(probe: &ProbeInfo) -> Self {
        // Beste Audiospur: meiste Kanäle, dann höchste Bitrate.
        let best_audio = probe.best_audio_stream();
        Self {
            width: Some(probe.width),
            height: Some(probe.height),
            duration_s: Some(probe.duration_s),
            fps: probe.fps,
            bit_depth: probe.bit_depth,
            hdr: Some(probe.hdr),
            video_codec: Some(probe.video_codec.clone()),
            bitrate: probe.bitrate,
            audio_channels: best_audio.and_then(|a| a.channels),
            audio_bitrate: best_audio.and_then(|a| a.bitrate),
            video_bitrate: probe.video_bit_rate(),
        }
    }
}

/// Quell-Metadaten des Bestandsvideos aus der Antwort von `vp.catalog.video.get`.
///
/// Fehlt `hdr`, gilt das Video als SDR (siehe [`VideoQuality::hdr`]). Fehlen Audio-Kennzahlen oder
/// die Video-Bitrate (Zeilen vor #234 ohne Rebuild), wird das Audio-Kriterium `unknown` und die
/// effektive Qualität fällt auf die Gesamtbitrate zurück.
pub fn quality_from_media(
    media: &CatalogVideoGetResponseV1Media,
    duration_s: Option<f64>,
) -> VideoQuality {
    use CatalogVideoGetResponseV1MediaHdr as H;
    VideoQuality {
        width: media.width.and_then(|v| u32::try_from(v.get()).ok()),
        height: media.height.and_then(|v| u32::try_from(v.get()).ok()),
        duration_s,
        fps: media.fps,
        bit_depth: media.bit_depth.and_then(|v| u8::try_from(v.get()).ok()),
        hdr: media.hdr.map(|h| match h {
            H::Sdr => HdrFormat::Sdr,
            H::Hdr10 => HdrFormat::Hdr10,
            H::Hdr10plus => HdrFormat::Hdr10Plus,
            H::Hlg => HdrFormat::Hlg,
            H::DolbyVision => HdrFormat::DolbyVision,
        }),
        video_codec: media.video_codec.as_ref().map(|c| c.to_string()),
        bitrate: media.bitrate,
        audio_channels: media
            .audio_channels
            .and_then(|c| u32::try_from(c.get()).ok()),
        audio_bitrate: media.audio_bitrate,
        video_bitrate: media.video_bitrate,
    }
}

/// Ein Vergleichskriterium (`$defs/QualityCriterion/criterion` im Analyzer-Config-Schema).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Criterion {
    /// Pixelanzahl (Breite × Höhe)
    Resolution,
    /// Dauer; bei Ausschnitten entscheidend
    Duration,
    /// HDR vor SDR, danach Farbtiefe in Bit
    ColorDepthHdr,
    /// Bit pro Pixel und Frame × Codec-Effizienzfaktor
    EffectiveQuality,
    /// Audio-Kanäle, danach Audio-Bitrate
    Audio,
}

/// Ein Eintrag in `quality_comparison.criteria`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionConfig {
    pub criterion: Criterion,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_weight() -> f64 {
    1.0
}

fn default_enabled() -> bool {
    true
}

/// `quality_comparison` aus der Analyzer-Konfiguration (Design-Doc 4.5).
///
/// Felder und Startwerte entsprechen `schemas/config/analyzer.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QualityConfig {
    /// Kriterien mit Gewicht (Anzeigereihenfolge = Listenreihenfolge); nicht aufgeführte oder deaktivierte zählen nicht.
    pub criteria: Vec<CriterionConfig>,
    /// Faktor je Videocodec (ffprobe-`codec_name`): effektive Qualität = Bit pro Pixel und Frame ×
    /// Faktor. Ein höherer Faktor heißt: Der Codec erreicht mit gleicher Bitrate mehr Qualität.
    ///
    /// Startwerte (laut Schema, Kalibrierung in M3; unbekannte Codecs zählen mit 1,0):
    ///
    /// | Codec | Faktor |
    /// |---|---|
    /// | `mpeg2video` | 0.5 |
    /// | `mpeg4` | 0.7 |
    /// | `h264` | 1.0 (Referenz) |
    /// | `vp9` | 1.4 |
    /// | `hevc` | 1.5 |
    /// | `av1` | 1.8 |
    pub codec_efficiency: BTreeMap<String, f64>,
}

impl Default for QualityConfig {
    fn default() -> Self {
        let criteria = [
            (Criterion::Resolution, 16.0),
            (Criterion::Duration, 8.0),
            (Criterion::ColorDepthHdr, 4.0),
            (Criterion::EffectiveQuality, 2.0),
            (Criterion::Audio, 1.0),
        ]
        .into_iter()
        .map(|(criterion, weight)| CriterionConfig {
            criterion,
            weight,
            enabled: true,
        })
        .collect();
        let codec_efficiency = [
            ("mpeg2video", 0.5),
            ("mpeg4", 0.7),
            ("h264", 1.0),
            ("vp9", 1.4),
            ("hevc", 1.5),
            ("av1", 1.8),
        ]
        .into_iter()
        .map(|(codec, factor)| (codec.to_owned(), factor))
        .collect();
        Self {
            criteria,
            codec_efficiency,
        }
    }
}

/// Fehler in einer [`QualityConfig`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum QualityConfigError {
    #[error("Kriterium {0:?} kommt mehrfach vor")]
    DuplicateCriterion(Criterion),
    #[error("Gewicht für {criterion:?} muss endlich und mindestens 0 sein (ist {value})")]
    InvalidWeight { criterion: Criterion, value: f64 },
    #[error("Codec-Effizienzfaktor für {codec} muss endlich und größer als 0 sein (ist {value})")]
    InvalidCodecEfficiency { codec: String, value: f64 },
}

impl QualityConfig {
    /// Prüft die Konfiguration über das hinaus, was serde erzwingt (wie im Schema).
    pub fn validate(&self) -> Result<(), QualityConfigError> {
        for (i, entry) in self.criteria.iter().enumerate() {
            if self.criteria[..i]
                .iter()
                .any(|e| e.criterion == entry.criterion)
            {
                return Err(QualityConfigError::DuplicateCriterion(entry.criterion));
            }
            if !entry.weight.is_finite() || entry.weight < 0.0 {
                return Err(QualityConfigError::InvalidWeight {
                    criterion: entry.criterion,
                    value: entry.weight,
                });
            }
        }
        for (codec, &value) in &self.codec_efficiency {
            if !is_valid_factor(value) {
                return Err(QualityConfigError::InvalidCodecEfficiency {
                    codec: codec.clone(),
                    value,
                });
            }
        }
        Ok(())
    }

    fn efficiency(&self, codec: &str) -> f64 {
        self.codec_efficiency
            .get(&normalize_codec(codec))
            .copied()
            .unwrap_or(UNKNOWN_CODEC_EFFICIENCY)
    }
}

fn is_valid_factor(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// Normalisiert gängige Codec-Aliasse auf ffprobe-`codec_name`.
fn normalize_codec(codec: &str) -> String {
    let lower = codec.trim().to_ascii_lowercase();
    match lower.as_str() {
        "avc" | "avc1" | "h.264" => "h264".to_owned(),
        "h265" | "h.265" | "hvc1" | "hev1" => "hevc".to_owned(),
        "vp09" => "vp9".to_owned(),
        "av01" => "av1".to_owned(),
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

impl Outcome {
    fn sign(self) -> f64 {
        match self {
            Outcome::NewBetter => 1.0,
            Outcome::ExistingBetter => -1.0,
            Outcome::Equal | Outcome::Unknown => 0.0,
        }
    }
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
    pub bit_depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec_efficiency: Option<f64>,
    /// Bit pro Pixel und Frame, ungewichtet
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bits_per_pixel_frame: Option<f64>,
    /// `bits_per_pixel_frame × codec_efficiency`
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
    pub weight: f64,
    pub outcome: Outcome,
    pub new: CriterionValues,
    pub existing: CriterionValues,
}

/// Gesamtergebnis; wird als JSON in `duplicates.comparison` gespeichert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    /// `true`, wenn `score > 0`.
    pub new_is_better: bool,
    /// Summe aus Vorzeichen × Gewicht über alle ausgewerteten Kriterien.
    pub score: f64,
    /// Alle aktiven Kriterien in der konfigurierten Reihenfolge.
    pub criteria: Vec<CriterionResult>,
}

impl From<&Comparison> for QualityComparison {
    /// Abbildung auf `defs/quality-comparison`. Je Kriterium wird eine Kennzahl gemeldet:
    /// Pixelzahl, Sekunden, Bittiefe (ein HDR-Unterschied zeigt sich nur in `result`),
    /// effektive Qualität bzw. Audio-Kanäle. Fehlt ein Wert, steht `0`; ein `unknown`-Ergebnis
    /// wird als `equal` gemeldet (das Schema kennt nur drei Ergebnisse).
    fn from(cmp: &Comparison) -> Self {
        let criteria: Vec<QualityComparisonCriteriaItem> = cmp
            .criteria
            .iter()
            .map(|r| {
                let (criterion, new_value, existing_value) = match r.criterion {
                    Criterion::Resolution => (
                        QualityComparisonCriterion::Resolution,
                        r.new.pixels.map(|v| v as f64),
                        r.existing.pixels.map(|v| v as f64),
                    ),
                    Criterion::Duration => (
                        QualityComparisonCriterion::Duration,
                        r.new.duration_s,
                        r.existing.duration_s,
                    ),
                    Criterion::ColorDepthHdr => (
                        QualityComparisonCriterion::ColorDepth,
                        r.new.bit_depth.map(f64::from),
                        r.existing.bit_depth.map(f64::from),
                    ),
                    Criterion::EffectiveQuality => (
                        QualityComparisonCriterion::EffectiveQuality,
                        r.new.effective_quality,
                        r.existing.effective_quality,
                    ),
                    Criterion::Audio => (
                        QualityComparisonCriterion::Audio,
                        r.new.audio_channels.map(f64::from),
                        r.existing.audio_channels.map(f64::from),
                    ),
                };
                QualityComparisonCriteriaItem {
                    criterion,
                    new_value: new_value.unwrap_or(0.0),
                    existing_value: existing_value.unwrap_or(0.0),
                    weight: Some(r.weight),
                    result: match r.outcome {
                        Outcome::NewBetter => QualityComparisonCriteriaItemResult::NewBetter,
                        Outcome::ExistingBetter => {
                            QualityComparisonCriteriaItemResult::ExistingBetter
                        }
                        Outcome::Equal | Outcome::Unknown => {
                            QualityComparisonCriteriaItemResult::Equal
                        }
                    },
                }
            })
            .collect();
        let decisive_criterion = cmp
            .criteria
            .iter()
            .zip(&criteria)
            .find(|(r, _)| matches!(r.outcome, Outcome::NewBetter | Outcome::ExistingBetter))
            .map(|(_, c)| c.criterion);
        QualityComparison {
            new_is_better: cmp.new_is_better,
            decisive_criterion,
            criteria,
        }
    }
}

/// Vergleicht ein neues Video mit den Quell-Metadaten des Bestandsvideos (Design-Doc 5.7).
pub fn compare(new: &VideoQuality, existing: &VideoQuality, config: &QualityConfig) -> Comparison {
    let criteria: Vec<CriterionResult> = config
        .criteria
        .iter()
        .filter(|entry| entry.enabled)
        .map(|entry| evaluate(entry, new, existing, config))
        .collect();
    let score: f64 = criteria.iter().map(|r| r.outcome.sign() * r.weight).sum();
    Comparison {
        new_is_better: score > 0.0,
        score,
        criteria,
    }
}

fn evaluate(
    entry: &CriterionConfig,
    new: &VideoQuality,
    existing: &VideoQuality,
    config: &QualityConfig,
) -> CriterionResult {
    let (outcome, new_values, existing_values) = match entry.criterion {
        Criterion::Resolution => {
            let (n, e) = (resolution_values(new), resolution_values(existing));
            (compare_ord(n.pixels, e.pixels), n, e)
        }
        Criterion::Duration => {
            let (n, e) = (duration_values(new), duration_values(existing));
            let outcome = compare_abs(n.duration_s, e.duration_s, DURATION_TOLERANCE_S);
            (outcome, n, e)
        }
        Criterion::ColorDepthHdr => {
            let (n, e) = (color_values(new), color_values(existing));
            let outcome = match compare_ord(n.hdr, e.hdr) {
                Outcome::Equal => compare_ord(n.bit_depth, e.bit_depth),
                other => other,
            };
            (outcome, n, e)
        }
        Criterion::EffectiveQuality => {
            // Both sides use the same basis; mixed bases would not be comparable.
            let basis = if new.video_bitrate.is_some() && existing.video_bitrate.is_some() {
                BitrateBasis::Video
            } else {
                BitrateBasis::Total
            };
            tracing::debug!(basis = ?basis, "effective quality bitrate basis");
            let n = effective_quality_values(new, config, basis);
            let e = effective_quality_values(existing, config, basis);
            let outcome = compare_rel(
                n.effective_quality,
                e.effective_quality,
                EFFECTIVE_QUALITY_TOLERANCE,
            );
            (outcome, n, e)
        }
        Criterion::Audio => {
            let (n, e) = (audio_values(new), audio_values(existing));
            let outcome = match compare_ord(n.audio_channels, e.audio_channels) {
                Outcome::Equal | Outcome::Unknown => compare_rel(
                    n.audio_bitrate.map(|b| b as f64),
                    e.audio_bitrate.map(|b| b as f64),
                    AUDIO_BITRATE_TOLERANCE,
                ),
                other => other,
            };
            (outcome, n, e)
        }
    };
    CriterionResult {
        criterion: entry.criterion,
        weight: entry.weight,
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
        hdr: Some(v.hdr.is_some_and(|h| h != HdrFormat::Sdr)),
        bit_depth: v.bit_depth.filter(|d| *d > 0),
        ..Default::default()
    }
}

/// Bitrate used for the effective-quality criterion (only logged, not part of the result schema).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitrateBasis {
    /// `src_video_bitrate`; only when both sides have it
    Video,
    /// `src_bitrate` (total bitrate)
    Total,
}

fn effective_quality_values(
    v: &VideoQuality,
    config: &QualityConfig,
    basis: BitrateBasis,
) -> CriterionValues {
    let bitrate = match basis {
        BitrateBasis::Video => v.video_bitrate,
        BitrateBasis::Total => v.bitrate,
    };
    let factor = v
        .video_codec
        .as_deref()
        .map(|c| config.efficiency(c))
        .filter(|f| is_valid_factor(*f));
    let bits_per_pixel_frame = match (bitrate, pixels(v), v.fps) {
        (Some(bitrate), Some(pixels), Some(fps)) if bitrate > 0 && fps.is_finite() && fps > 0.0 => {
            Some(bitrate as f64 / (pixels as f64 * fps))
        }
        _ => None,
    };
    CriterionValues {
        video_codec: v.video_codec.as_deref().map(normalize_codec),
        codec_efficiency: factor,
        bits_per_pixel_frame,
        effective_quality: bits_per_pixel_frame.zip(factor).map(|(bpp, f)| bpp * f),
        ..Default::default()
    }
}

fn audio_values(v: &VideoQuality) -> CriterionValues {
    CriterionValues {
        audio_channels: v.audio_channels.filter(|c| *c > 0),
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
    use vp_common::probe::AudioStream;

    /// 1080p30, 60 s, 8 Bit SDR, H.264 mit 8 Mbit/s, Stereo 192 kbit/s.
    fn base() -> VideoQuality {
        VideoQuality {
            width: Some(1920),
            height: Some(1080),
            duration_s: Some(60.0),
            fps: Some(30.0),
            bit_depth: Some(8),
            hdr: Some(HdrFormat::Sdr),
            video_codec: Some("h264".into()),
            bitrate: Some(8_000_000),
            audio_channels: Some(2),
            audio_bitrate: Some(192_000),
            video_bitrate: None,
        }
    }

    fn only(criterion: Criterion) -> QualityConfig {
        QualityConfig {
            criteria: vec![CriterionConfig {
                criterion,
                weight: 1.0,
                enabled: true,
            }],
            ..Default::default()
        }
    }

    fn weighted(entries: &[(Criterion, f64)]) -> QualityConfig {
        QualityConfig {
            criteria: entries
                .iter()
                .map(|&(criterion, weight)| CriterionConfig {
                    criterion,
                    weight,
                    enabled: true,
                })
                .collect(),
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
        assert_eq!(cmp.score, 0.0);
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
        assert_eq!(cmp.criteria[0].new.pixels, Some(3840 * 2160));

        let cmp = compare(&base(), &new, &only(Criterion::Resolution));
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.score, -1.0);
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
        let cmp = compare(&ten_bit, &base(), &only(Criterion::ColorDepthHdr));
        assert_eq!(outcome(&cmp, Criterion::ColorDepthHdr), Outcome::NewBetter);

        // HDR schlägt SDR bei gleicher Bittiefe und auch SDR mit höherer Bittiefe.
        let hdr = VideoQuality {
            hdr: Some(HdrFormat::Hdr10),
            bit_depth: Some(10),
            ..base()
        };
        let sdr_12 = VideoQuality {
            bit_depth: Some(12),
            ..base()
        };
        let cmp = compare(&hdr, &ten_bit, &only(Criterion::ColorDepthHdr));
        assert_eq!(outcome(&cmp, Criterion::ColorDepthHdr), Outcome::NewBetter);
        let cmp = compare(&sdr_12, &hdr, &only(Criterion::ColorDepthHdr));
        assert_eq!(
            outcome(&cmp, Criterion::ColorDepthHdr),
            Outcome::ExistingBetter
        );
    }

    #[test]
    fn effective_quality_weighs_codec_efficiency() {
        // HEVC mit 6 Mbit/s × 1,5 entspricht 9 Mbit/s H.264 und schlägt damit 8 Mbit/s H.264.
        let hevc = VideoQuality {
            video_codec: Some("hevc".into()),
            bitrate: Some(6_000_000),
            ..base()
        };
        let cmp = compare(&hevc, &base(), &only(Criterion::EffectiveQuality));
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::NewBetter
        );
        let values = &cmp.criteria[0].new;
        assert_eq!(values.codec_efficiency, Some(1.5));
        let bpp = 6_000_000.0 / (1920.0 * 1080.0 * 30.0);
        assert!((values.bits_per_pixel_frame.unwrap() - bpp).abs() < 1e-12);
        assert!((values.effective_quality.unwrap() - bpp * 1.5).abs() < 1e-12);

        // Ohne Gewichtung wäre H.264 vorne.
        let mut unweighted = only(Criterion::EffectiveQuality);
        unweighted.codec_efficiency.insert("hevc".into(), 1.0);
        let cmp = compare(&hevc, &base(), &unweighted);
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::ExistingBetter
        );

        // Innerhalb der Toleranz gleich: AV1 4,5 Mbit/s × 1,8 = 8,1 Mbit/s H.264-Äquivalent.
        let av1 = VideoQuality {
            video_codec: Some("av01".into()),
            bitrate: Some(4_500_000),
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
    fn unknown_codec_counts_as_one() {
        let new = VideoQuality {
            video_codec: Some("theora".into()),
            ..base()
        };
        let cmp = compare(&new, &base(), &only(Criterion::EffectiveQuality));
        assert_eq!(cmp.criteria[0].new.codec_efficiency, Some(1.0));
        assert_eq!(outcome(&cmp, Criterion::EffectiveQuality), Outcome::Equal);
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
    fn missing_values_are_unknown_and_do_not_count() {
        let cmp = compare(&VideoQuality::default(), &base(), &QualityConfig::default());
        for criterion in [
            Criterion::Resolution,
            Criterion::Duration,
            Criterion::ColorDepthHdr,
            Criterion::EffectiveQuality,
            Criterion::Audio,
        ] {
            assert_eq!(outcome(&cmp, criterion), Outcome::Unknown, "{criterion:?}");
        }
        assert_eq!(cmp.score, 0.0);
        assert!(!cmp.new_is_better);
    }

    #[test]
    fn unknown_criterion_lets_lower_one_decide() {
        let new = VideoQuality {
            width: None,
            duration_s: Some(120.0),
            ..base()
        };
        let cmp = compare(&new, &base(), &QualityConfig::default());
        assert_eq!(outcome(&cmp, Criterion::Resolution), Outcome::Unknown);
        assert_eq!(outcome(&cmp, Criterion::Duration), Outcome::NewBetter);
        assert!(cmp.new_is_better);
    }

    // --- Reihenfolge und Gewichte ---

    #[test]
    fn higher_criterion_beats_lower_ones() {
        // Neu: höhere Auflösung, aber in allen anderen Kriterien schlechter.
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            duration_s: Some(30.0),
            bitrate: Some(2_000_000),
            audio_channels: Some(1),
            ..base()
        };
        let existing = VideoQuality {
            bit_depth: Some(10),
            hdr: Some(HdrFormat::Hdr10),
            audio_channels: Some(6),
            ..base()
        };
        let cmp = compare(&new, &existing, &QualityConfig::default());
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
        assert_eq!(cmp.score, 16.0 - 8.0 - 4.0 - 2.0 - 1.0);
        assert!(cmp.new_is_better);
    }

    #[test]
    fn each_criterion_beats_all_following_ones() {
        // Für jede Position i: neu ist bei Kriterium i besser, bei allen späteren schlechter.
        let better: [fn(&mut VideoQuality); 5] = [
            |v| v.width = Some(3840),
            |v| v.duration_s = Some(90.0),
            |v| v.bit_depth = Some(10),
            |v| v.bitrate = Some(16_000_000),
            |v| v.audio_channels = Some(6),
        ];
        let worse: [fn(&mut VideoQuality); 5] = [
            |v| v.width = Some(1280),
            |v| v.duration_s = Some(30.0),
            |v| v.bit_depth = Some(6),
            |v| v.bitrate = Some(2_000_000),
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
            assert_eq!(cmp.criteria[i].outcome, Outcome::NewBetter, "position {i}");
            assert!(cmp.new_is_better, "position {i}: score {}", cmp.score);

            // Gegenprobe: neu bei i schlechter, bei allen späteren besser.
            let mut new = base();
            worse[i](&mut new);
            for apply in &better[i + 1..] {
                apply(&mut new);
            }
            assert!(
                !compare(&new, &base(), &config).new_is_better,
                "position {i}"
            );
        }
    }

    #[test]
    fn partial_clip_longer_duration_decides_at_same_resolution() {
        // Ausschnitt-Fall: Bestand ist ein 45-s-Ausschnitt mit besserer Farbtiefe und Bitrate,
        // das neue Video ist das vollständige 5-Minuten-Video in gleicher Auflösung.
        let full = VideoQuality {
            duration_s: Some(300.0),
            bitrate: Some(4_000_000),
            ..base()
        };
        let clip = VideoQuality {
            duration_s: Some(45.0),
            bit_depth: Some(10),
            bitrate: Some(12_000_000),
            ..base()
        };
        let cmp = compare(&full, &clip, &QualityConfig::default());
        assert_eq!(outcome(&cmp, Criterion::Resolution), Outcome::Equal);
        assert_eq!(outcome(&cmp, Criterion::Duration), Outcome::NewBetter);
        assert!(cmp.new_is_better);

        // Umgekehrt: Der Ausschnitt ist nicht besser als das vollständige Bestandsvideo.
        assert!(!compare(&clip, &full, &QualityConfig::default()).new_is_better);
    }

    #[test]
    fn configured_order_changes_result() {
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            audio_channels: Some(1),
            ..base()
        };
        assert!(compare(&new, &base(), &QualityConfig::default()).new_is_better);

        let audio_first = weighted(&[(Criterion::Audio, 2.0), (Criterion::Resolution, 1.0)]);
        let cmp = compare(&new, &base(), &audio_first);
        assert!(!cmp.new_is_better);
        assert_eq!(cmp.score, -1.0);
        let order: Vec<_> = cmp.criteria.iter().map(|r| r.criterion).collect();
        assert_eq!(order, [Criterion::Audio, Criterion::Resolution]);
    }

    #[test]
    fn equal_weights_add_up() {
        // Gleiche Gewichte: zwei schlechtere Kriterien überstimmen ein besseres.
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            duration_s: Some(30.0),
            audio_channels: Some(1),
            ..base()
        };
        let config = weighted(&[
            (Criterion::Resolution, 1.0),
            (Criterion::Duration, 1.0),
            (Criterion::Audio, 1.0),
        ]);
        let cmp = compare(&new, &base(), &config);
        assert_eq!(cmp.score, -1.0);
        assert!(!cmp.new_is_better);
    }

    #[test]
    fn disabled_criterion_is_skipped() {
        let new = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            audio_channels: Some(1),
            ..base()
        };
        let mut config = QualityConfig::default();
        config.criteria[0].enabled = false;
        let cmp = compare(&new, &base(), &config);
        assert!(
            cmp.criteria
                .iter()
                .all(|r| r.criterion != Criterion::Resolution)
        );
        assert!(!cmp.new_is_better);
    }

    #[test]
    fn configured_order_from_json_changes_result() {
        let config: QualityConfig = serde_json::from_str(
            r#"{"criteria": [{"criterion": "duration", "weight": 2},
                             {"criterion": "resolution"}]}"#,
        )
        .unwrap();
        config.validate().unwrap();
        assert_eq!(config.criteria[1].weight, 1.0);
        assert!(config.criteria[1].enabled);
        assert_eq!(
            config.codec_efficiency,
            QualityConfig::default().codec_efficiency
        );

        let shorter_4k = VideoQuality {
            width: Some(3840),
            height: Some(2160),
            duration_s: Some(30.0),
            ..base()
        };
        assert!(!compare(&shorter_4k, &base(), &config).new_is_better);
        assert!(compare(&shorter_4k, &base(), &QualityConfig::default()).new_is_better);
    }

    // --- Konfiguration, Abbildung und Serialisierung ---

    #[test]
    fn default_config_matches_schema_defaults() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../schemas/config/analyzer.schema.json"))
                .unwrap();
        let defaults = &schema["properties"]["quality_comparison"]["properties"];
        let from_schema = QualityConfig {
            criteria: serde_json::from_value(defaults["criteria"]["default"].clone()).unwrap(),
            codec_efficiency: serde_json::from_value(
                defaults["codec_efficiency"]["default"].clone(),
            )
            .unwrap(),
        };
        assert_eq!(QualityConfig::default(), from_schema);
        QualityConfig::default().validate().unwrap();
        // Leeres Objekt (Schema-Default `{}`) ergibt die Standardwerte.
        let empty: QualityConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, QualityConfig::default());
    }

    #[test]
    fn invalid_config_is_rejected() {
        let duplicate = weighted(&[(Criterion::Duration, 1.0), (Criterion::Duration, 2.0)]);
        assert_eq!(
            duplicate.validate(),
            Err(QualityConfigError::DuplicateCriterion(Criterion::Duration))
        );

        let negative = weighted(&[(Criterion::Audio, -1.0)]);
        assert!(matches!(
            negative.validate(),
            Err(QualityConfigError::InvalidWeight { .. })
        ));

        let mut zero_factor = QualityConfig::default();
        zero_factor.codec_efficiency.insert("av1".into(), 0.0);
        assert!(matches!(
            zero_factor.validate(),
            Err(QualityConfigError::InvalidCodecEfficiency { .. })
        ));

        assert!(serde_json::from_str::<QualityConfig>(r#"{"order": []}"#).is_err());
    }

    #[test]
    fn invalid_factor_makes_effective_quality_unknown() {
        let mut config = only(Criterion::EffectiveQuality);
        config.codec_efficiency.insert("h264".into(), 0.0);
        let cmp = compare(&base(), &base(), &config);
        assert_eq!(outcome(&cmp, Criterion::EffectiveQuality), Outcome::Unknown);
    }

    #[test]
    fn from_probe_info_picks_best_audio_stream() {
        let audio = |channels, bitrate| AudioStream {
            codec: "aac".into(),
            channels: Some(channels),
            bitrate: Some(bitrate),
            sample_rate: None,
            language: None,
        };
        let probe = ProbeInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            video_codec: "hevc".into(),
            width: 3840,
            height: 2160,
            fps: Some(25.0),
            bit_depth: Some(10),
            hdr: HdrFormat::Hlg,
            duration_s: 12.5,
            size_bytes: 1_000_000,
            bitrate: Some(640_000),
            audio_streams: vec![audio(2, 256_000), audio(6, 384_000), audio(6, 448_000)],
            subtitle_streams: vec![],
            cover_art: None,
            extra_video_streams: None,
            attachment_count: None,
            color: None,
            mastering_display: None,
            content_light: None,
            vfr: None,
        };
        let q = VideoQuality::from(&probe);
        assert_eq!(q.width, Some(3840));
        assert_eq!(q.hdr, Some(HdrFormat::Hlg));
        assert_eq!(q.video_codec.as_deref(), Some("hevc"));
        assert_eq!(q.bitrate, Some(640_000));
        assert_eq!(
            (q.audio_channels, q.audio_bitrate),
            (Some(6), Some(448_000))
        );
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
        assert_eq!(json["score"], 8.0);
        assert_eq!(json["criteria"][0]["criterion"], "resolution");
        assert_eq!(json["criteria"][0]["outcome"], "equal");
        assert_eq!(json["criteria"][1]["outcome"], "new_better");
        assert_eq!(json["criteria"][1]["new"]["duration_s"], 120.0);
        assert_eq!(json["criteria"][2]["criterion"], "color_depth_hdr");
        // Nur die zum Kriterium gehörenden Werte werden geschrieben.
        assert!(json["criteria"][1]["new"].get("width").is_none());

        let back: Comparison = serde_json::from_value(json).unwrap();
        assert_eq!(back, cmp);
    }

    #[test]
    fn schema_comparison_maps_values_and_decisive_criterion() {
        let mut new = base();
        new.height = Some(2160);
        new.width = Some(3840);
        let cmp = compare(&new, &base(), &QualityConfig::default());
        let q = QualityComparison::from(&cmp);
        assert!(q.new_is_better);
        assert_eq!(
            q.decisive_criterion,
            Some(QualityComparisonCriterion::Resolution)
        );
        assert_eq!(q.criteria.len(), cmp.criteria.len());
        assert_eq!(q.criteria[0].new_value, 3840.0 * 2160.0);
        assert_eq!(
            q.criteria[0].result,
            QualityComparisonCriteriaItemResult::NewBetter
        );
        assert_eq!(q.criteria[0].weight, Some(16.0));
    }

    #[test]
    fn schema_comparison_unknown_is_equal_without_decisive_criterion() {
        let cmp = compare(&VideoQuality::default(), &base(), &QualityConfig::default());
        let q = QualityComparison::from(&cmp);
        assert_eq!(q.decisive_criterion, None);
        assert!(
            q.criteria
                .iter()
                .all(|c| c.result == QualityComparisonCriteriaItemResult::Equal)
        );
    }

    fn media(extra: serde_json::Value) -> CatalogVideoGetResponseV1Media {
        let mut v = serde_json::json!({
            "audio_codecs": [],
            "width": 1920,
            "height": 1080,
            "fps": 30.0,
            "bit_depth": 8,
            "hdr": "sdr",
            "video_codec": "h264",
            "bitrate": 8_000_000u64,
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn audio_from_catalog_media() {
        let new = VideoQuality {
            audio_channels: Some(6),
            audio_bitrate: Some(192_000),
            ..base()
        };
        let existing = quality_from_media(
            &media(serde_json::json!({"audio_channels": 2, "audio_bitrate": 192_000})),
            Some(60.0),
        );
        assert_eq!(existing.audio_channels, Some(2));
        assert_eq!(existing.audio_bitrate, Some(192_000));
        let cmp = compare(&new, &existing, &only(Criterion::Audio));
        assert_eq!(outcome(&cmp, Criterion::Audio), Outcome::NewBetter);

        // Regression: rows without audio fields stay unknown.
        let legacy = quality_from_media(&media(serde_json::json!({})), Some(60.0));
        assert_eq!((legacy.audio_channels, legacy.audio_bitrate), (None, None));
        let cmp = compare(&new, &legacy, &only(Criterion::Audio));
        assert_eq!(outcome(&cmp, Criterion::Audio), Outcome::Unknown);
    }

    #[test]
    fn quality_from_media_ignores_oversized_audio_channels() {
        let q = quality_from_media(
            &media(serde_json::json!({"audio_channels": 4_294_967_296u64})),
            None,
        );
        assert_eq!(q.audio_channels, None);
    }

    #[test]
    fn effective_quality_uses_video_bitrate_when_both_known() {
        let bpp = |bitrate: f64| bitrate / (1920.0 * 1080.0 * 30.0);
        let config = only(Criterion::EffectiveQuality);
        let factor = config.efficiency("h264");

        // Both sides know the video bitrate: values are computed from it.
        let new = VideoQuality {
            video_bitrate: Some(6_000_000),
            ..base()
        };
        let existing = VideoQuality {
            video_bitrate: Some(7_808_000),
            ..base()
        };
        let cmp = compare(&new, &existing, &config);
        let values = &cmp.criteria[0];
        assert!((values.new.bits_per_pixel_frame.unwrap() - bpp(6_000_000.0)).abs() < 1e-12);
        assert!(
            (values.existing.effective_quality.unwrap() - bpp(7_808_000.0) * factor).abs() < 1e-12
        );

        // Only one side knows it: both use the total bitrate.
        let cmp = compare(&new, &base(), &config);
        let values = &cmp.criteria[0];
        assert!((values.new.bits_per_pixel_frame.unwrap() - bpp(8_000_000.0)).abs() < 1e-12);
        assert!((values.existing.bits_per_pixel_frame.unwrap() - bpp(8_000_000.0)).abs() < 1e-12);
        assert_eq!(outcome(&cmp, Criterion::EffectiveQuality), Outcome::Equal);

        // Same total bitrate, but the new video spends much more on audio:
        // the basis flips the result from equal to existing_better.
        let total_only = compare(
            &VideoQuality {
                audio_bitrate: Some(2_000_000),
                ..base()
            },
            &base(),
            &config,
        );
        assert_eq!(
            outcome(&total_only, Criterion::EffectiveQuality),
            Outcome::Equal
        );
        let cmp = compare(&new, &existing, &config);
        assert_eq!(
            outcome(&cmp, Criterion::EffectiveQuality),
            Outcome::ExistingBetter
        );
    }

    #[test]
    fn from_probe_info_sets_video_bitrate() {
        let audio = |bitrate| AudioStream {
            codec: "aac".into(),
            channels: Some(2),
            bitrate: Some(bitrate),
            sample_rate: None,
            language: None,
        };
        let probe = ProbeInfo {
            container: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            video_codec: "h264".into(),
            width: 1920,
            height: 1080,
            fps: Some(30.0),
            bit_depth: Some(8),
            hdr: HdrFormat::Sdr,
            duration_s: 60.0,
            size_bytes: 1_000_000,
            bitrate: Some(5_000_000),
            audio_streams: vec![audio(128_000), audio(192_000)],
            subtitle_streams: vec![],
            cover_art: None,
            extra_video_streams: None,
            attachment_count: None,
            color: None,
            mastering_display: None,
            content_light: None,
            vfr: None,
        };
        let q = VideoQuality::from(&probe);
        assert_eq!(q.video_bitrate, probe.video_bit_rate());
        assert_eq!(q.video_bitrate, Some(4_680_000));
    }
}
