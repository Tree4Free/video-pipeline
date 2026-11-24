//! Stream-Auswahl und Container-Regeln (Design-Doc 6.5).
//!
//! Entscheidet je Quellstream, ob er kopiert, umgewandelt, verworfen oder als
//! Begleitdatei abgelegt wird, und erzeugt die gemeinsamen Ausgabeargumente
//! für alle Backends (Mapping, Audio/Untertitel, `hvc1`, `faststart`).

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::plan::PlanWarning;
use crate::probe::{ProbeInfo, StreamKind};
use crate::profile::{AudioCodec, Container, EncoderConfig, ImageSubtitlePolicy};

/// Audio-Codecs, die unverändert in MP4 übernommen werden.
const MP4_COPY_AUDIO: &[&str] = &["aac", "opus"];

/// Text-Untertitel, die nach `mov_text` umgewandelt werden können.
const TEXT_SUBTITLES: &[&str] = &["subrip", "srt", "ass", "ssa", "webvtt", "mov_text", "text"];

/// Bild-Untertitel, die nicht in MP4 passen.
const IMAGE_SUBTITLES: &[&str] = &["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle", "xsub"];

/// Was mit einer Audiospur geschieht.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AudioAction {
    Copy {
        index: u32,
        codec: String,
    },
    Transcode {
        index: u32,
        from: String,
        to: AudioCodec,
        bitrate_kbps: u32,
    },
}

impl AudioAction {
    pub fn index(&self) -> u32 {
        match self {
            Self::Copy { index, .. } | Self::Transcode { index, .. } => *index,
        }
    }
}

/// Was mit einer Untertitelspur in der Ausgabedatei geschieht.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SubtitleAction {
    Copy { index: u32 },
    ToMovText { index: u32, from: String },
}

impl SubtitleAction {
    pub fn index(&self) -> u32 {
        match self {
            Self::Copy { index } | Self::ToMovText { index, .. } => *index,
        }
    }
}

/// Bild-Untertitel, der als Begleitdatei abgelegt wird.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sidecar {
    pub index: u32,
    pub codec: String,
    pub path: PathBuf,
}

/// Ergebnis der Stream-Auswahl.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamMap {
    /// Tatsächlicher Zielcontainer (ggf. nach MKV-Ausweichregel).
    pub container: Container,
    /// Absoluter Index des Haupt-Videostreams im Original.
    pub video_index: u32,
    pub audio: Vec<AudioAction>,
    pub subtitles: Vec<SubtitleAction>,
    /// Anhänge (z. B. Schriften), nur in MKV übernommen.
    pub attachments: Vec<u32>,
    pub sidecars: Vec<Sidecar>,
}

fn is_text_subtitle(codec: &str) -> bool {
    TEXT_SUBTITLES.contains(&codec)
}

fn is_image_subtitle(codec: &str) -> bool {
    IMAGE_SUBTITLES.contains(&codec)
}

/// Gründe, warum eine Quelle nicht verlustfrei in MP4 passt.
fn mp4_lossy_reasons(probe: &ProbeInfo) -> Vec<String> {
    let mut reasons = Vec::new();
    for s in probe.streams_of(StreamKind::Audio) {
        if !MP4_COPY_AUDIO.contains(&s.codec_name.as_str()) {
            reasons.push(format!("Audiospur {} ({})", s.index, s.codec_name));
        }
    }
    for s in probe.streams_of(StreamKind::Subtitle) {
        if !is_text_subtitle(&s.codec_name) {
            reasons.push(format!("Untertitel {} ({})", s.index, s.codec_name));
        }
    }
    reasons
}

/// Baut die Stream-Auswahl für `probe` nach den Regeln aus 6.5.
///
/// `output` ist die geplante Ausgabedatei; daraus werden die Namen der
/// Begleitdateien abgeleitet. Liefert `None`, wenn kein Videostream existiert.
pub fn build_stream_map(
    probe: &ProbeInfo,
    config: &EncoderConfig,
    output_stem: &Path,
    warnings: &mut Vec<PlanWarning>,
) -> Option<StreamMap> {
    let video = probe.primary_video()?;

    let mut container = config.container;
    if container == Container::Mp4 && config.mkv_fallback {
        let reasons = mp4_lossy_reasons(probe);
        if !reasons.is_empty() {
            container = Container::Mkv;
            warnings.push(PlanWarning::ContainerFallbackMkv { reasons });
        }
    }

    for extra in probe
        .streams_of(StreamKind::Video)
        .filter(|s| s.index != video.index)
    {
        warnings.push(PlanWarning::VideoStreamDropped {
            index: extra.index,
            codec: extra.codec_name.clone(),
            attached_pic: extra.attached_pic,
        });
    }

    let mut audio = Vec::new();
    for s in probe.streams_of(StreamKind::Audio) {
        let copy = container == Container::Mkv || MP4_COPY_AUDIO.contains(&s.codec_name.as_str());
        if copy {
            audio.push(AudioAction::Copy {
                index: s.index,
                codec: s.codec_name.clone(),
            });
        } else {
            let channels = s.channels.unwrap_or(2).max(1);
            let action = AudioAction::Transcode {
                index: s.index,
                from: s.codec_name.clone(),
                to: config.audio_fallback_codec,
                bitrate_kbps: channels * config.audio_bitrate_per_channel_kbps,
            };
            warnings.push(PlanWarning::AudioTranscoded {
                index: s.index,
                from: s.codec_name.clone(),
                to: config.audio_fallback_codec.codec_name().to_string(),
            });
            audio.push(action);
        }
    }

    let mut subtitles = Vec::new();
    let mut sidecars = Vec::new();
    for s in probe.streams_of(StreamKind::Subtitle) {
        let codec = s.codec_name.as_str();
        if container == Container::Mkv {
            subtitles.push(SubtitleAction::Copy { index: s.index });
        } else if is_text_subtitle(codec) {
            subtitles.push(SubtitleAction::ToMovText {
                index: s.index,
                from: s.codec_name.clone(),
            });
        } else if is_image_subtitle(codec) {
            match config.image_subtitles {
                ImageSubtitlePolicy::Discard => {
                    warnings.push(PlanWarning::ImageSubtitleDiscarded {
                        index: s.index,
                        codec: s.codec_name.clone(),
                    });
                }
                ImageSubtitlePolicy::Sidecar => {
                    let path = sidecar_path(output_stem, s.index);
                    warnings.push(PlanWarning::ImageSubtitleSidecar {
                        index: s.index,
                        codec: s.codec_name.clone(),
                        path: path.clone(),
                    });
                    sidecars.push(Sidecar {
                        index: s.index,
                        codec: s.codec_name.clone(),
                        path,
                    });
                }
            }
        } else {
            warnings.push(PlanWarning::UnknownSubtitleDiscarded {
                index: s.index,
                codec: s.codec_name.clone(),
            });
        }
    }

    let attachments: Vec<u32> = probe
        .streams_of(StreamKind::Attachment)
        .map(|s| s.index)
        .collect();
    let attachments = if container == Container::Mkv {
        attachments
    } else {
        if !attachments.is_empty() {
            warnings.push(PlanWarning::AttachmentsDropped {
                count: attachments.len(),
            });
        }
        Vec::new()
    };

    Some(StreamMap {
        container,
        video_index: video.index,
        audio,
        subtitles,
        attachments,
        sidecars,
    })
}

fn sidecar_path(output_stem: &Path, index: u32) -> PathBuf {
    let mut name = output_stem.as_os_str().to_owned();
    name.push(format!(".s{index}.mks"));
    PathBuf::from(name)
}

/// Codec eines FFmpeg-Video-Encoders, soweit für die Container-Regeln nötig.
pub fn codec_of_encoder(vcodec: &str) -> String {
    let v = vcodec.to_ascii_lowercase();
    if v.contains("265") || v.contains("hevc") {
        "hevc".into()
    } else if v.contains("av1") {
        "av1".into()
    } else if v.contains("264") {
        "h264".into()
    } else {
        v
    }
}

/// Eingänge des abschließenden Mux-Aufrufs.
pub struct MuxInputs<'a> {
    /// Stream-Spezifikation des Videos, z. B. `0:3` oder `0:v:0`.
    pub video: String,
    /// Index des Eingangs mit dem Original (Audio, Untertitel, Metadaten).
    pub original_input: usize,
    /// Videoeinstellungen, z. B. `["-c:v", "copy"]`.
    pub video_codec_args: &'a [String],
    /// Codec des Ergebnisvideos (`hevc`, `av1`, …).
    pub output_codec: &'a str,
    /// Expliziter Tag aus dem Profil (`tag: hvc1`).
    pub tag: Option<&'a str>,
}

/// Ausgabeargumente (alles nach den `-i`-Eingängen) inkl. Ausgabedatei.
pub fn output_args(map: &StreamMap, mux: &MuxInputs<'_>, output: &Path) -> Vec<String> {
    let orig = mux.original_input;
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&["-map", &mux.video]);
    for action in &map.audio {
        push(&["-map", &format!("{orig}:{}", action.index())]);
    }
    for action in &map.subtitles {
        push(&["-map", &format!("{orig}:{}", action.index())]);
    }
    for index in &map.attachments {
        push(&["-map", &format!("{orig}:{index}")]);
    }
    push(&["-map_metadata", &orig.to_string()]);
    push(&["-map_chapters", &orig.to_string()]);

    a.extend(mux.video_codec_args.iter().cloned());

    if map.container == Container::Mp4 {
        let tag = mux
            .tag
            .or_else(|| (mux.output_codec == "hevc").then_some("hvc1"));
        if let Some(tag) = tag {
            a.extend(["-tag:v".to_string(), tag.to_string()]);
        }
    }

    for (n, action) in map.audio.iter().enumerate() {
        match action {
            AudioAction::Copy { .. } => {
                a.extend([format!("-c:a:{n}"), "copy".into()]);
            }
            AudioAction::Transcode {
                to, bitrate_kbps, ..
            } => {
                a.extend([
                    format!("-c:a:{n}"),
                    to.ffmpeg_encoder().into(),
                    format!("-b:a:{n}"),
                    format!("{bitrate_kbps}k"),
                ]);
            }
        }
    }
    for (n, action) in map.subtitles.iter().enumerate() {
        let codec = match action {
            SubtitleAction::Copy { .. } => "copy",
            SubtitleAction::ToMovText { .. } => "mov_text",
        };
        a.extend([format!("-c:s:{n}"), codec.into()]);
    }
    if !map.attachments.is_empty() {
        a.extend(["-c:t".into(), "copy".into()]);
    }

    if map.container == Container::Mp4 {
        a.extend(["-movflags".into(), "+faststart".into()]);
    }
    a.push(output.to_string_lossy().into_owned());
    a
}

/// Argumente für das Ablegen von Bild-Untertiteln als Begleitdateien.
pub fn sidecar_args(sidecars: &[Sidecar]) -> Vec<String> {
    let mut a = Vec::new();
    for s in sidecars {
        a.extend([
            "-map".to_string(),
            format!("0:{}", s.index),
            "-c".into(),
            "copy".into(),
            s.path.to_string_lossy().into_owned(),
        ]);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::ProbeStream;

    fn probe(streams: Vec<ProbeStream>) -> ProbeInfo {
        ProbeInfo {
            format_name: "matroska,webm".into(),
            duration_s: Some(3.0),
            bit_rate: None,
            streams,
        }
    }

    fn audio(index: u32, codec: &str, channels: u32) -> ProbeStream {
        ProbeStream {
            channels: Some(channels),
            ..ProbeStream::new(index, StreamKind::Audio, codec)
        }
    }

    fn sub(index: u32, codec: &str) -> ProbeStream {
        ProbeStream::new(index, StreamKind::Subtitle, codec)
    }

    fn video(index: u32) -> ProbeStream {
        ProbeStream::new(index, StreamKind::Video, "h264")
    }

    #[test]
    fn audio_aac_opus_copied_others_transcoded() {
        let p = probe(vec![
            video(0),
            audio(1, "aac", 2),
            audio(2, "opus", 2),
            audio(3, "dts", 6),
            audio(4, "truehd", 8),
            audio(5, "pcm_s16le", 2),
        ]);
        let mut w = Vec::new();
        let map =
            build_stream_map(&p, &EncoderConfig::default(), Path::new("/w/out"), &mut w).unwrap();
        let kinds: Vec<_> = map
            .audio
            .iter()
            .map(|a| match a {
                AudioAction::Copy { .. } => "copy".to_string(),
                AudioAction::Transcode { bitrate_kbps, .. } => format!("aac@{bitrate_kbps}"),
            })
            .collect();
        assert_eq!(kinds, ["copy", "copy", "aac@480", "aac@640", "aac@160"]);
        assert_eq!(w.len(), 3);
        assert!(
            w.iter()
                .all(|w| matches!(w, PlanWarning::AudioTranscoded { .. }))
        );
    }

    #[test]
    fn opus_fallback_is_configurable() {
        let p = probe(vec![video(0), audio(1, "dts", 2)]);
        let cfg = EncoderConfig {
            audio_fallback_codec: AudioCodec::Opus,
            ..Default::default()
        };
        let map = build_stream_map(&p, &cfg, Path::new("/w/out"), &mut Vec::new()).unwrap();
        let args = output_args(
            &map,
            &MuxInputs {
                video: "0:0".into(),
                original_input: 0,
                video_codec_args: &["-c:v".into(), "copy".into()],
                output_codec: "h264",
                tag: None,
            },
            Path::new("/w/out.mp4"),
        );
        assert!(args.windows(2).any(|w| w == ["-c:a:0", "libopus"]));
    }

    #[test]
    fn text_subtitles_to_mov_text_image_subtitles_warned() {
        let p = probe(vec![
            video(0),
            sub(1, "subrip"),
            sub(2, "ass"),
            sub(3, "hdmv_pgs_subtitle"),
            sub(4, "dvd_subtitle"),
            sub(5, "eia_608"),
        ]);
        let mut w = Vec::new();
        let map =
            build_stream_map(&p, &EncoderConfig::default(), Path::new("/w/out"), &mut w).unwrap();
        assert_eq!(
            map.subtitles,
            vec![
                SubtitleAction::ToMovText {
                    index: 1,
                    from: "subrip".into()
                },
                SubtitleAction::ToMovText {
                    index: 2,
                    from: "ass".into()
                },
            ]
        );
        assert_eq!(
            w,
            vec![
                PlanWarning::ImageSubtitleDiscarded {
                    index: 3,
                    codec: "hdmv_pgs_subtitle".into()
                },
                PlanWarning::ImageSubtitleDiscarded {
                    index: 4,
                    codec: "dvd_subtitle".into()
                },
                PlanWarning::UnknownSubtitleDiscarded {
                    index: 5,
                    codec: "eia_608".into()
                },
            ]
        );
        assert!(map.sidecars.is_empty());
    }

    #[test]
    fn image_subtitles_as_sidecar() {
        let p = probe(vec![video(0), sub(3, "hdmv_pgs_subtitle")]);
        let cfg = EncoderConfig {
            image_subtitles: ImageSubtitlePolicy::Sidecar,
            ..Default::default()
        };
        let mut w = Vec::new();
        let map = build_stream_map(&p, &cfg, Path::new("/w/out"), &mut w).unwrap();
        assert_eq!(map.sidecars[0].path, PathBuf::from("/w/out.s3.mks"));
        assert!(matches!(w[0], PlanWarning::ImageSubtitleSidecar { .. }));
        assert_eq!(
            sidecar_args(&map.sidecars),
            ["-map", "0:3", "-c", "copy", "/w/out.s3.mks"]
        );
    }

    #[test]
    fn mkv_fallback_only_when_enabled_and_needed() {
        let lossy = probe(vec![
            video(0),
            audio(1, "dts", 6),
            sub(2, "hdmv_pgs_subtitle"),
        ]);
        let clean = probe(vec![video(0), audio(1, "aac", 2), sub(2, "subrip")]);
        let on = EncoderConfig {
            mkv_fallback: true,
            ..Default::default()
        };
        let stem = Path::new("/w/out");

        let off = build_stream_map(&lossy, &EncoderConfig::default(), stem, &mut Vec::new());
        assert_eq!(off.unwrap().container, Container::Mp4);

        let mut w = Vec::new();
        let map = build_stream_map(&lossy, &on, stem, &mut w).unwrap();
        assert_eq!(map.container, Container::Mkv);
        assert!(matches!(map.audio[0], AudioAction::Copy { .. }));
        assert_eq!(map.subtitles, vec![SubtitleAction::Copy { index: 2 }]);
        assert!(matches!(w[0], PlanWarning::ContainerFallbackMkv { .. }));

        let map = build_stream_map(&clean, &on, stem, &mut Vec::new()).unwrap();
        assert_eq!(map.container, Container::Mp4);
    }

    #[test]
    fn hvc1_tag_for_hevc_in_mp4_only() {
        let p = probe(vec![video(0)]);
        let mut map = build_stream_map(
            &p,
            &EncoderConfig::default(),
            Path::new("/w/out"),
            &mut Vec::new(),
        )
        .unwrap();
        let copy = ["-c:v".to_string(), "copy".to_string()];
        let mux = MuxInputs {
            video: "0:0".into(),
            original_input: 0,
            video_codec_args: &copy,
            output_codec: "hevc",
            tag: None,
        };
        let args = output_args(&map, &mux, Path::new("/w/out.mp4"));
        assert!(args.windows(2).any(|w| w == ["-tag:v", "hvc1"]));
        assert!(args.windows(2).any(|w| w == ["-movflags", "+faststart"]));

        map.container = Container::Mkv;
        let args = output_args(&map, &mux, Path::new("/w/out.mkv"));
        assert!(!args.iter().any(|a| a == "-tag:v" || a == "-movflags"));
    }

    #[test]
    fn attachments_only_kept_in_mkv() {
        let p = probe(vec![
            video(0),
            ProbeStream::new(1, StreamKind::Attachment, "ttf"),
        ]);
        let mut w = Vec::new();
        let map =
            build_stream_map(&p, &EncoderConfig::default(), Path::new("/w/out"), &mut w).unwrap();
        assert!(map.attachments.is_empty());
        assert_eq!(w, vec![PlanWarning::AttachmentsDropped { count: 1 }]);
    }

    #[test]
    fn encoder_codec_names() {
        assert_eq!(codec_of_encoder("libx265"), "hevc");
        assert_eq!(codec_of_encoder("hevc_videotoolbox"), "hevc");
        assert_eq!(codec_of_encoder("hevc_qsv"), "hevc");
        assert_eq!(codec_of_encoder("libsvtav1"), "av1");
    }
}
