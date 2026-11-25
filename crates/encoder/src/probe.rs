//! Probe-Daten, die die Planung braucht (Design-Doc 5.2, 8.2 `src_*`).
//!
//! Vorläufige, encoder-eigene Typen: Nach dem Merge von Issue #6
//! (`crates/common/src/probe.rs`) wird auf das gemeinsame `ProbeInfo`
//! umgestellt. Feldnamen orientieren sich an `ffprobe -show_format -show_streams`.

use serde::{Deserialize, Serialize};

/// Ergebnis der Probe einer Quelldatei.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProbeInfo {
    /// `format.format_name`, z. B. `matroska,webm`.
    pub format_name: String,
    /// Dauer in Sekunden.
    pub duration_s: Option<f64>,
    /// Gesamtbitrate in bit/s.
    pub bit_rate: Option<u64>,
    pub streams: Vec<ProbeStream>,
}

/// Art eines Streams (`codec_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
    Data,
    Attachment,
}

/// Ein Stream der Quelldatei.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeStream {
    /// Absoluter Stream-Index in der Datei (`stream.index`).
    pub index: u32,
    pub kind: StreamKind,
    /// `codec_name`, z. B. `h264`, `hevc`, `dts`, `hdmv_pgs_subtitle`.
    pub codec_name: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    /// Bildrate (aus `avg_frame_rate`).
    #[serde(default)]
    pub fps: Option<f64>,
    /// Bitrate des Streams in bit/s, falls bekannt.
    #[serde(default)]
    pub bit_rate: Option<u64>,
    #[serde(default)]
    pub channels: Option<u32>,
    /// `disposition.attached_pic` – Coverbild, kein eigentliches Video.
    #[serde(default)]
    pub attached_pic: bool,
}

impl ProbeStream {
    /// Hilfskonstruktor, v. a. für Tests.
    pub fn new(index: u32, kind: StreamKind, codec_name: impl Into<String>) -> Self {
        Self {
            index,
            kind,
            codec_name: codec_name.into(),
            width: None,
            height: None,
            fps: None,
            bit_rate: None,
            channels: None,
            attached_pic: false,
        }
    }
}

impl ProbeInfo {
    /// Der Haupt-Videostream: erster Videostream, der kein Coverbild ist.
    pub fn primary_video(&self) -> Option<&ProbeStream> {
        self.streams
            .iter()
            .find(|s| s.kind == StreamKind::Video && !s.attached_pic)
    }

    pub fn streams_of(&self, kind: StreamKind) -> impl Iterator<Item = &ProbeStream> {
        self.streams.iter().filter(move |s| s.kind == kind)
    }

    /// Geschätzte Gesamtzahl der Frames (für Fortschritt von `SvtAv1EncApp`).
    pub fn estimated_frames(&self) -> Option<u64> {
        let fps = self.primary_video()?.fps?;
        let duration = self.duration_s?;
        (fps > 0.0 && duration > 0.0).then(|| (fps * duration).round() as u64)
    }

    /// Bitrate des Haupt-Videostreams. Fehlt sie, wird sie aus der
    /// Gesamtbitrate minus der bekannten Audiobitraten geschätzt.
    pub fn video_bit_rate(&self) -> Option<u64> {
        let video = self.primary_video()?;
        if let Some(br) = video.bit_rate {
            return Some(br);
        }
        let total = self.bit_rate?;
        let audio: u64 = self
            .streams_of(StreamKind::Audio)
            .filter_map(|s| s.bit_rate)
            .sum();
        total.checked_sub(audio).filter(|b| *b > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(index: u32) -> ProbeStream {
        ProbeStream {
            width: Some(1920),
            height: Some(1080),
            fps: Some(25.0),
            ..ProbeStream::new(index, StreamKind::Video, "h264")
        }
    }

    #[test]
    fn primary_video_skips_cover_art() {
        let cover = ProbeStream {
            attached_pic: true,
            ..ProbeStream::new(0, StreamKind::Video, "mjpeg")
        };
        let probe = ProbeInfo {
            streams: vec![cover, video(1)],
            ..Default::default()
        };
        assert_eq!(probe.primary_video().unwrap().index, 1);
    }

    #[test]
    fn video_bit_rate_falls_back_to_format_minus_audio() {
        let audio = ProbeStream {
            bit_rate: Some(200_000),
            ..ProbeStream::new(1, StreamKind::Audio, "aac")
        };
        let probe = ProbeInfo {
            bit_rate: Some(2_200_000),
            duration_s: Some(10.0),
            streams: vec![video(0), audio],
            ..Default::default()
        };
        assert_eq!(probe.video_bit_rate(), Some(2_000_000));
        assert_eq!(probe.estimated_frames(), Some(250));
    }
}
