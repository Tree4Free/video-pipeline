//! Hilfsfunktionen über dem gemeinsamen [`vp_common::probe::ProbeInfo`], die nur
//! die Planung braucht (Design-Doc 5.2, 6.5).

use vp_common::probe::ProbeInfo;

/// Geschätzte Gesamtzahl der Frames (für den Fortschritt von `SvtAv1EncApp`).
pub fn estimated_frames(probe: &ProbeInfo) -> Option<u64> {
    let fps = probe.fps?;
    (fps > 0.0 && probe.duration_s > 0.0).then(|| (fps * probe.duration_s).round() as u64)
}

/// Bitrate des Hauptvideos in bit/s: Gesamtbitrate minus die bekannten
/// Audiobitraten. `None`, wenn die Gesamtbitrate fehlt oder nichts übrig bleibt.
pub fn video_bit_rate(probe: &ProbeInfo) -> Option<u64> {
    let total = probe.bitrate?;
    let audio: u64 = probe.audio_streams.iter().filter_map(|a| a.bitrate).sum();
    total.checked_sub(audio).filter(|b| *b > 0)
}

/// Bits pro Pixel und Frame des Hauptvideos, falls berechenbar.
pub fn bits_per_pixel(probe: &ProbeInfo) -> Option<f64> {
    let pixels = f64::from(probe.width) * f64::from(probe.height) * probe.fps?;
    let br = video_bit_rate(probe)? as f64;
    (pixels > 0.0).then(|| br / pixels)
}

#[cfg(test)]
pub(crate) mod testing {
    use vp_common::probe::{AudioStream, HdrFormat, ProbeInfo, SubtitleKind, SubtitleStream};

    /// Minimale gültige Probe (Video, 25 fps, 10 s) für Tests.
    pub fn probe() -> ProbeInfo {
        ProbeInfo {
            container: "matroska,webm".into(),
            video_codec: "h264".into(),
            width: 1920,
            height: 1080,
            fps: Some(25.0),
            bit_depth: Some(8),
            hdr: HdrFormat::Sdr,
            duration_s: 10.0,
            size_bytes: 1_000_000,
            bitrate: None,
            audio_streams: vec![],
            subtitle_streams: vec![],
            cover_art: None,
            extra_video_streams: None,
            attachment_count: None,
            color: None,
            mastering_display: None,
            content_light: None,
            vfr: None,
        }
    }

    pub fn audio(codec: &str, channels: u32) -> AudioStream {
        AudioStream {
            codec: codec.into(),
            channels: Some(channels),
            bitrate: None,
            sample_rate: None,
            language: None,
        }
    }

    pub fn sub(codec: &str, kind: SubtitleKind) -> SubtitleStream {
        SubtitleStream {
            codec: codec.into(),
            kind,
            language: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn estimated_frames_from_fps_and_duration() {
        assert_eq!(estimated_frames(&probe()), Some(250));
        let mut p = probe();
        p.fps = None;
        assert_eq!(estimated_frames(&p), None);
        p.fps = Some(25.0);
        p.duration_s = 0.0;
        assert_eq!(estimated_frames(&p), None);
    }

    #[test]
    fn video_bit_rate_from_total_minus_audio() {
        let mut p = probe();
        p.bitrate = Some(2_200_000);
        p.audio_streams = vec![
            vp_common::probe::AudioStream {
                bitrate: Some(200_000),
                ..audio("aac", 2)
            },
            audio("dts", 6), // Bitrate unbekannt
        ];
        assert_eq!(video_bit_rate(&p), Some(2_000_000));
        p.bitrate = Some(100_000);
        assert_eq!(video_bit_rate(&p), None);
        p.bitrate = None;
        assert_eq!(video_bit_rate(&p), None);
    }

    #[test]
    fn bits_per_pixel_of_primary_video() {
        let mut p = probe();
        p.bitrate = Some(2_073_600 * 25 / 10); // 0,1 bit/Pixel
        let bpp = bits_per_pixel(&p).unwrap();
        assert!((bpp - 0.1).abs() < 1e-9, "{bpp}");
        p.width = 0;
        assert_eq!(bits_per_pixel(&p), None);
    }
}
