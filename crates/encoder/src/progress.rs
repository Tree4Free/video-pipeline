//! Parser für Fortschrittsausgaben: FFmpeg `-progress pipe:1` und die
//! Statuszeilen von `SvtAv1EncApp` auf stderr.

use serde::Serialize;

/// Fortschritt innerhalb eines Schritts.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StepProgress {
    pub frames: Option<u64>,
    pub fps: Option<f64>,
    /// Bereits kodierte Medienzeit in Sekunden (FFmpeg).
    pub out_time_s: Option<f64>,
    /// Anteil 0.0–1.0, falls die Gesamtlänge bekannt ist.
    pub fraction: Option<f64>,
    /// Ende des Schritts gemeldet (`progress=end`).
    pub done: bool,
}

fn clamp_fraction(v: f64) -> Option<f64> {
    v.is_finite().then(|| v.clamp(0.0, 1.0))
}

/// Liest die Blöcke von `-progress pipe:1` zeilenweise. Ein Block endet mit
/// `progress=continue` bzw. `progress=end`; dann liefert [`Self::push_line`] einen Stand.
#[derive(Debug, Default)]
pub struct FfmpegProgressParser {
    duration_s: Option<f64>,
    current: StepProgress,
}

impl FfmpegProgressParser {
    pub fn new(duration_s: Option<f64>) -> Self {
        Self {
            duration_s: duration_s.filter(|d| *d > 0.0),
            current: StepProgress::default(),
        }
    }

    /// Ob `line` eine `key=value`-Zeile eines `-progress`-Blocks ist (feste
    /// Schlüsselliste), damit sie nicht im stderr-Auszug landet.
    pub fn is_progress_line(line: &str) -> bool {
        let Some((key, _)) = line.trim().split_once('=') else {
            return false;
        };
        matches!(
            key,
            "frame"
                | "fps"
                | "bitrate"
                | "total_size"
                | "out_time_us"
                | "out_time_ms"
                | "out_time"
                | "dup_frames"
                | "drop_frames"
                | "speed"
                | "progress"
        ) || (key.starts_with("stream_") && key.ends_with("_q"))
    }

    pub fn push_line(&mut self, line: &str) -> Option<StepProgress> {
        let (key, value) = line.trim().split_once('=')?;
        let value = value.trim();
        match key {
            "frame" => self.current.frames = value.parse().ok(),
            "fps" => self.current.fps = value.parse().ok(),
            // `out_time_ms` ist trotz des Namens ebenfalls in Mikrosekunden.
            "out_time_us" | "out_time_ms" => {
                if let Ok(us) = value.parse::<i64>() {
                    self.current.out_time_s = Some(us.max(0) as f64 / 1_000_000.0);
                }
            }
            "progress" => {
                let mut snapshot = self.current.clone();
                snapshot.done = value == "end";
                snapshot.fraction = if snapshot.done {
                    Some(1.0)
                } else {
                    match (snapshot.out_time_s, self.duration_s) {
                        (Some(t), Some(d)) => clamp_fraction(t / d),
                        _ => None,
                    }
                };
                return Some(snapshot);
            }
            _ => {}
        }
        None
    }
}

/// Liest Statuszeilen von `SvtAv1EncApp`, z. B.
/// `Encoding:  120/ 300 Frames @ 24.50 fps | 1234.56 kbps | Time: 0:00:05 [...]`
/// oder `Encoding:  120 Frames @ 24.50 fps | ...`. Die Zeilen werden mit `\r`
/// überschrieben; der Aufrufer trennt deshalb an `\r` und `\n`.
#[derive(Debug, Default)]
pub struct SvtAv1ProgressParser {
    total_frames: Option<u64>,
}

impl SvtAv1ProgressParser {
    pub fn new(total_frames: Option<u64>) -> Self {
        Self {
            total_frames: total_frames.filter(|t| *t > 0),
        }
    }

    pub fn push_line(&mut self, line: &str) -> Option<StepProgress> {
        // Only status lines start with `Encoding`; `Total Encoding Time: … ms` must not match.
        let rest = line.trim_start().strip_prefix("Encoding")?;
        let rest = rest.trim_start_matches(|c: char| !c.is_ascii_digit());
        let (frames, rest) = take_number(rest)?;
        let frames: u64 = frames.parse().ok()?;

        let mut total = self.total_frames;
        let rest = rest.trim_start();
        if let Some(after_slash) = rest.strip_prefix('/') {
            if let Some((t, _)) = take_number(after_slash.trim_start()) {
                total = t.parse().ok().filter(|t| *t > 0).or(total);
            }
        }

        let fps = line.find("fps").and_then(|pos| {
            line[..pos]
                .split_whitespace()
                .last()
                .and_then(|t| t.parse::<f64>().ok())
        });

        Some(StepProgress {
            frames: Some(frames),
            fps,
            out_time_s: None,
            fraction: total.and_then(|t| clamp_fraction(frames as f64 / t as f64)),
            done: false,
        })
    }
}

fn take_number(s: &str) -> Option<(&str, &str)> {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    (end > 0).then(|| s.split_at(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_progress_blocks() {
        let mut p = FfmpegProgressParser::new(Some(10.0));
        let block = "frame=125\nfps=50.0\nbitrate=1000kbits/s\nout_time_us=5000000\nout_time=00:00:05.000000\nspeed=2x\n";
        for line in block.lines() {
            assert_eq!(p.push_line(line), None);
        }
        let s = p.push_line("progress=continue").unwrap();
        assert_eq!(s.frames, Some(125));
        assert_eq!(s.fps, Some(50.0));
        assert_eq!(s.out_time_s, Some(5.0));
        assert_eq!(s.fraction, Some(0.5));
        assert!(!s.done);

        let end = p.push_line("progress=end").unwrap();
        assert!(end.done);
        assert_eq!(end.fraction, Some(1.0));
    }

    #[test]
    fn ffmpeg_progress_without_duration_and_negative_time() {
        let mut p = FfmpegProgressParser::new(None);
        p.push_line("out_time_us=-9223372036854775807");
        p.push_line("out_time_ms=N/A");
        let s = p.push_line("progress=continue").unwrap();
        assert_eq!(s.out_time_s, Some(0.0));
        assert_eq!(s.fraction, None);
        assert_eq!(p.push_line("garbage"), None);
    }

    #[test]
    fn ffmpeg_progress_fraction_is_clamped() {
        let mut p = FfmpegProgressParser::new(Some(1.0));
        p.push_line("out_time_us=2000000");
        assert_eq!(
            p.push_line("progress=continue").unwrap().fraction,
            Some(1.0)
        );
    }

    #[test]
    fn svt_progress_with_total() {
        let mut p = SvtAv1ProgressParser::new(None);
        let s = p
            .push_line(
                "Encoding:  120/ 300 Frames @ 24.50 fps | 1234.56 kbps | Time: 0:00:05 [0:00:07]",
            )
            .unwrap();
        assert_eq!(s.frames, Some(120));
        assert_eq!(s.fps, Some(24.5));
        assert_eq!(s.fraction, Some(0.4));
    }

    #[test]
    fn svt_progress_uses_estimated_total() {
        let mut p = SvtAv1ProgressParser::new(Some(200));
        let s = p
            .push_line("Encoding:   50 Frames @ 10.00 fps | 800.00 kbps")
            .unwrap();
        assert_eq!(s.frames, Some(50));
        assert_eq!(s.fraction, Some(0.25));
    }

    #[test]
    fn svt_progress_real_essential_lines() {
        // Real output of SvtAv1EncApp (Essential) fed via stdin on the Mac Mini.
        let mut p = SvtAv1ProgressParser::new(Some(5400));
        assert_eq!(p.push_line("Encoding"), None);
        let s1 = p
            .push_line(
                "Encoding:    1 Frames @ 3.75 fps | 127.51 kb/s | Size: 0.09 MB | Time: 0:00:00",
            )
            .unwrap();
        assert_eq!(s1.frames, Some(1));
        assert_eq!(s1.fps, Some(3.75));
        assert_eq!(s1.fraction, Some(1.0 / 5400.0));
        let s2 = p
            .push_line(
                "Encoding:    2 Frames @ 6.01 fps | 130.03 kb/s | Size: 0.10 MB | Time: 0:00:00",
            )
            .unwrap();
        assert_eq!(s2.frames, Some(2));
        assert_eq!(s2.fps, Some(6.01));
        assert_eq!(s2.fraction, Some(2.0 / 5400.0));
        assert_eq!(p.push_line("Total Encoding Time:\t125272 ms"), None);
    }

    #[test]
    fn ffmpeg_is_progress_line() {
        for l in [
            "frame=125",
            "fps=50.0",
            "stream_0_0_q=-0.0",
            "bitrate=N/A",
            "total_size=N/A",
            "out_time_us=5000000",
            "out_time_ms=5000000",
            "out_time=00:00:05.000000",
            "dup_frames=0",
            "drop_frames=0",
            "speed=2x",
            "progress=continue",
        ] {
            assert!(FfmpegProgressParser::is_progress_line(l), "{l}");
        }
        for l in [
            "Error while decoding stream #0:0: Invalid data",
            "[vist#0:0/h264 @ 0x1] decode=failed",
            "stream_0=bad",
            "",
        ] {
            assert!(!FfmpegProgressParser::is_progress_line(l), "{l}");
        }
    }

    #[test]
    fn svt_progress_ignores_other_lines() {
        let mut p = SvtAv1ProgressParser::new(Some(200));
        assert_eq!(
            p.push_line("Svt[info]: SVT [version]:\tSVT-AV1-Essential"),
            None
        );
        assert_eq!(p.push_line("Encoding: "), None);
        assert_eq!(p.push_line(""), None);
    }
}
