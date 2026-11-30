//! Stream-Auswahl und Container-Regeln (Design-Doc 6.5).
//!
//! Entscheidet je Quellstream, ob er kopiert, umgewandelt, verworfen oder als
//! Begleitdatei abgelegt wird, und erzeugt die gemeinsamen Ausgabeargumente
//! für alle Backends (Mapping, Audio/Untertitel, `hvc1`, `faststart`).
//!
//! Die gemeinsame `ProbeInfo` kennt keine absoluten Stream-Indizes. Gemappt
//! wird deshalb über relative Spezifizierer: Video `0:V:0` (großes `V` =
//! Videostreams ohne angehängtes Coverbild), Audio `0:a:N`, Untertitel `0:s:N`
//! (`N` = Position in `audio_streams` bzw. `subtitle_streams`, entspricht der
//! ffprobe-Reihenfolge) und Anhänge `0:t?` (nur MKV).

use std::path::{Path, PathBuf};

use serde::Serialize;
use vp_common::probe::{ProbeInfo, SubtitleKind};

use crate::config::{
    AudioCodec, AudioCodecExt, Container, EncoderConfig, EncoderConfigExt, ImageSubtitlePolicy,
};
use crate::plan::PlanWarning;

/// Stream-Spezifizierer des Hauptvideos im Eingang `input`: erster Videostream
/// ohne angehängtes Coverbild (großes `V`).
pub fn main_video_spec(input: usize) -> String {
    format!("{input}:V:0")
}

/// Was mit einer Audiospur geschieht. `index` ist die 0-basierte Position unter
/// den Audiospuren der Quelle (`0:a:<index>`).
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

/// Was mit einer Untertitelspur in der Ausgabedatei geschieht. `index` ist die
/// 0-basierte Position unter den Untertitelspuren der Quelle (`0:s:<index>`).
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

/// Bild-Untertitel, der als Begleitdatei abgelegt wird (`index` wie bei [`SubtitleAction`]).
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
    pub audio: Vec<AudioAction>,
    pub subtitles: Vec<SubtitleAction>,
    /// Anhänge (z. B. Schriften) werden übernommen (`-map 0:t?`), nur in MKV.
    pub attachments: bool,
    pub sidecars: Vec<Sidecar>,
}

/// Gründe, warum eine Quelle nicht verlustfrei in MP4 passt.
fn mp4_lossy_reasons(probe: &ProbeInfo, copy_codecs: &[String]) -> Vec<String> {
    let mut reasons = Vec::new();
    for (n, a) in probe.audio_streams.iter().enumerate() {
        if !copy_codecs.contains(&a.codec) {
            reasons.push(format!("Audiospur {n} ({})", a.codec));
        }
    }
    for (n, s) in probe.subtitle_streams.iter().enumerate() {
        if s.kind != SubtitleKind::Text {
            reasons.push(format!("Untertitel {n} ({})", s.codec));
        }
    }
    reasons
}

/// Baut die Stream-Auswahl für `probe` nach den Regeln aus 6.5.
///
/// `output_stem` ist die geplante Ausgabedatei ohne Endung; daraus werden die
/// Namen der Begleitdateien abgeleitet.
pub fn build_stream_map(
    probe: &ProbeInfo,
    config: &EncoderConfig,
    output_stem: &Path,
    warnings: &mut Vec<PlanWarning>,
) -> StreamMap {
    let copy_codecs = config.audio_copy_codecs();

    let mut container = config.container;
    if container == Container::Mp4 && config.mkv_fallback {
        let reasons = mp4_lossy_reasons(probe, &copy_codecs);
        if !reasons.is_empty() {
            container = Container::Mkv;
            warnings.push(PlanWarning::ContainerFallbackMkv { reasons });
        }
    }

    // `None` (older events) means unknown: no warning.
    if container == Container::Mp4 && probe.cover_art == Some(true) {
        warnings.push(PlanWarning::CoverArtDiscarded);
    }
    // Only `0:V:0` is mapped, so extra video streams are dropped in every container.
    if let Some(count) = probe.extra_video_streams.filter(|&n| n > 0) {
        warnings.push(PlanWarning::ExtraVideoStreamsDiscarded { count });
    }
    if container == Container::Mp4 {
        if let Some(count) = probe.attachment_count.filter(|&n| n > 0) {
            warnings.push(PlanWarning::AttachmentsDiscarded { count });
        }
    }

    let transcode_to = config.audio_transcode_codec();
    let mut audio = Vec::new();
    for (n, s) in probe.audio_streams.iter().enumerate() {
        let index = n as u32;
        if container == Container::Mkv || copy_codecs.contains(&s.codec) {
            audio.push(AudioAction::Copy {
                index,
                codec: s.codec.clone(),
            });
        } else {
            let channels = s.channels.unwrap_or(2).max(1);
            warnings.push(PlanWarning::AudioTranscoded {
                index,
                from: s.codec.clone(),
                to: transcode_to.codec_name().to_string(),
            });
            audio.push(AudioAction::Transcode {
                index,
                from: s.codec.clone(),
                to: transcode_to,
                bitrate_kbps: channels * config.audio_bitrate_per_channel_kbps(),
            });
        }
    }

    let mut subtitles = Vec::new();
    let mut sidecars = Vec::new();
    for (n, s) in probe.subtitle_streams.iter().enumerate() {
        let index = n as u32;
        if container == Container::Mkv {
            subtitles.push(SubtitleAction::Copy { index });
        } else if s.kind == SubtitleKind::Text {
            subtitles.push(SubtitleAction::ToMovText {
                index,
                from: s.codec.clone(),
            });
        } else {
            match config.image_subtitles() {
                ImageSubtitlePolicy::Drop => {
                    warnings.push(PlanWarning::ImageSubtitleDiscarded {
                        index,
                        codec: s.codec.clone(),
                    });
                }
                ImageSubtitlePolicy::Sidecar => {
                    let path = sidecar_path(output_stem, index);
                    warnings.push(PlanWarning::ImageSubtitleSidecar {
                        index,
                        codec: s.codec.clone(),
                        path: path.clone(),
                    });
                    sidecars.push(Sidecar {
                        index,
                        codec: s.codec.clone(),
                        path,
                    });
                }
            }
        }
    }

    StreamMap {
        container,
        audio,
        subtitles,
        attachments: container == Container::Mkv,
        sidecars,
    }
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
    /// Stream-Spezifikation des Videos, z. B. `0:V:0` ([`main_video_spec`]) oder `0:v:0` (IVF).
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
        push(&["-map", &format!("{orig}:a:{}", action.index())]);
    }
    for action in &map.subtitles {
        push(&["-map", &format!("{orig}:s:{}", action.index())]);
    }
    if map.attachments {
        push(&["-map", &format!("{orig}:t?")]);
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
    if map.attachments {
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
            format!("0:s:{}", s.index),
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
    use crate::probe_ext::testing::{audio, probe, sub};
    use vp_common::generated::{AudioConfig, SubtitleConfig};

    const STEM: &str = "/w/out";

    fn map_of(p: &ProbeInfo, cfg: &EncoderConfig) -> (StreamMap, Vec<PlanWarning>) {
        let mut w = Vec::new();
        let m = build_stream_map(p, cfg, Path::new(STEM), &mut w);
        (m, w)
    }

    fn with_audio(audio: AudioConfig) -> EncoderConfig {
        EncoderConfig {
            audio: Some(audio),
            ..Default::default()
        }
    }

    fn mux_args(map: &StreamMap, codec: &str) -> Vec<String> {
        output_args(
            map,
            &MuxInputs {
                video: main_video_spec(0),
                original_input: 0,
                video_codec_args: &["-c:v".into(), "copy".into()],
                output_codec: codec,
                tag: None,
            },
            Path::new("/w/out.mp4"),
        )
    }

    #[test]
    fn audio_aac_opus_copied_others_transcoded() {
        let mut p = probe();
        p.audio_streams = vec![
            audio("aac", 2),
            audio("opus", 2),
            audio("dts", 6),
            audio("truehd", 8),
            audio("pcm_s16le", 2),
        ];
        let (map, w) = map_of(&p, &EncoderConfig::default());
        let kinds: Vec<_> = map
            .audio
            .iter()
            .map(|a| match a {
                AudioAction::Copy { .. } => "copy".to_string(),
                AudioAction::Transcode { bitrate_kbps, .. } => format!("aac@{bitrate_kbps}"),
            })
            .collect();
        assert_eq!(kinds, ["copy", "copy", "aac@576", "aac@768", "aac@192"]);
        assert_eq!(w.len(), 3);
        assert!(
            w.iter()
                .all(|w| matches!(w, PlanWarning::AudioTranscoded { .. }))
        );
    }

    #[test]
    fn audio_copy_list_from_config() {
        let mut p = probe();
        p.audio_streams = vec![audio("aac", 2), audio("ac3", 6)];
        let cfg = with_audio(AudioConfig {
            copy_codecs: vec!["ac3".parse().unwrap()],
            ..Default::default()
        });
        let (map, _) = map_of(&p, &cfg);
        assert!(matches!(map.audio[0], AudioAction::Transcode { .. }));
        assert!(matches!(map.audio[1], AudioAction::Copy { .. }));
    }

    #[test]
    fn opus_fallback_is_configurable() {
        let mut p = probe();
        p.audio_streams = vec![audio("dts", 2)];
        let cfg = with_audio(AudioConfig {
            transcode_codec: AudioCodec::Opus,
            ..Default::default()
        });
        let (map, _) = map_of(&p, &cfg);
        let args = mux_args(&map, "h264");
        assert!(args.windows(2).any(|w| w == ["-c:a:0", "libopus"]));
        assert!(args.windows(2).any(|w| w == ["-map", "0:a:0"]));
    }

    #[test]
    fn video_uses_capital_v_to_skip_cover() {
        let (map, _) = map_of(&probe(), &EncoderConfig::default());
        let args = mux_args(&map, "h264");
        assert_eq!(&args[..2], ["-map", "0:V:0"]);
        assert_eq!(main_video_spec(1), "1:V:0");
    }

    #[test]
    fn text_subtitles_to_mov_text_image_subtitles_warned() {
        let mut p = probe();
        p.subtitle_streams = vec![
            sub("subrip", SubtitleKind::Text),
            sub("ass", SubtitleKind::Text),
            sub("hdmv_pgs_subtitle", SubtitleKind::Image),
            sub("dvd_subtitle", SubtitleKind::Image),
        ];
        let cfg = EncoderConfig {
            subtitles: Some(SubtitleConfig {
                image_subtitles: ImageSubtitlePolicy::Drop,
            }),
            ..Default::default()
        };
        let (map, w) = map_of(&p, &cfg);
        assert_eq!(
            map.subtitles,
            vec![
                SubtitleAction::ToMovText {
                    index: 0,
                    from: "subrip".into()
                },
                SubtitleAction::ToMovText {
                    index: 1,
                    from: "ass".into()
                },
            ]
        );
        assert_eq!(
            w,
            vec![
                PlanWarning::ImageSubtitleDiscarded {
                    index: 2,
                    codec: "hdmv_pgs_subtitle".into()
                },
                PlanWarning::ImageSubtitleDiscarded {
                    index: 3,
                    codec: "dvd_subtitle".into()
                },
            ]
        );
        assert!(map.sidecars.is_empty());
        let args = mux_args(&map, "h264");
        assert!(args.windows(2).any(|w| w == ["-map", "0:s:1"]));
        assert!(args.windows(2).any(|w| w == ["-c:s:0", "mov_text"]));
        assert!(!args.windows(2).any(|w| w == ["-map", "0:s:2"]));
    }

    #[test]
    fn image_subtitles_as_sidecar_by_default() {
        let mut p = probe();
        p.subtitle_streams = vec![
            sub("subrip", SubtitleKind::Text),
            sub("hdmv_pgs_subtitle", SubtitleKind::Image),
        ];
        let (map, w) = map_of(&p, &EncoderConfig::default());
        assert_eq!(map.sidecars[0].path, PathBuf::from("/w/out.s1.mks"));
        assert!(matches!(w[0], PlanWarning::ImageSubtitleSidecar { .. }));
        assert_eq!(
            sidecar_args(&map.sidecars),
            ["-map", "0:s:1", "-c", "copy", "/w/out.s1.mks"]
        );
    }

    #[test]
    fn mkv_fallback_only_when_enabled_and_needed() {
        let mut lossy = probe();
        lossy.audio_streams = vec![audio("dts", 6)];
        lossy.subtitle_streams = vec![sub("hdmv_pgs_subtitle", SubtitleKind::Image)];
        let mut clean = probe();
        clean.audio_streams = vec![audio("aac", 2)];
        clean.subtitle_streams = vec![sub("subrip", SubtitleKind::Text)];
        let on = EncoderConfig {
            mkv_fallback: true,
            ..Default::default()
        };

        let (off, _) = map_of(&lossy, &EncoderConfig::default());
        assert_eq!(off.container, Container::Mp4);

        let (map, w) = map_of(&lossy, &on);
        assert_eq!(map.container, Container::Mkv);
        assert!(matches!(map.audio[0], AudioAction::Copy { .. }));
        assert_eq!(map.subtitles, vec![SubtitleAction::Copy { index: 0 }]);
        assert!(matches!(w[0], PlanWarning::ContainerFallbackMkv { .. }));

        let (map, _) = map_of(&clean, &on);
        assert_eq!(map.container, Container::Mp4);
    }

    #[test]
    fn hvc1_tag_for_hevc_in_mp4_only() {
        let (mut map, _) = map_of(&probe(), &EncoderConfig::default());
        let copy = ["-c:v".to_string(), "copy".to_string()];
        let mux = MuxInputs {
            video: main_video_spec(0),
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
    fn mkv_maps_attachments_optionally() {
        let (mp4, _) = map_of(&probe(), &EncoderConfig::default());
        assert!(!mp4.attachments);
        let args = mux_args(&mp4, "h264");
        assert!(!args.iter().any(|a| a == "0:t?" || a == "-c:t"));

        let cfg = EncoderConfig {
            container: Container::Mkv,
            ..Default::default()
        };
        let (mkv, _) = map_of(&probe(), &cfg);
        assert!(mkv.attachments);
        let args = mux_args(&mkv, "h264");
        assert!(args.windows(2).any(|w| w == ["-map", "0:t?"]));
        assert!(args.windows(2).any(|w| w == ["-c:t", "copy"]));
    }

    #[test]
    fn encoder_codec_names() {
        assert_eq!(codec_of_encoder("libx265"), "hevc");
        assert_eq!(codec_of_encoder("hevc_videotoolbox"), "hevc");
        assert_eq!(codec_of_encoder("hevc_qsv"), "hevc");
        assert_eq!(codec_of_encoder("libsvtav1"), "av1");
    }

    fn cfg_mp4() -> EncoderConfig {
        EncoderConfig {
            container: Container::Mp4,
            ..Default::default()
        }
    }

    fn cfg_mkv() -> EncoderConfig {
        EncoderConfig {
            container: Container::Mkv,
            ..Default::default()
        }
    }

    fn stream_warnings(w: &[PlanWarning]) -> Vec<&PlanWarning> {
        w.iter()
            .filter(|w| {
                matches!(
                    w,
                    PlanWarning::CoverArtDiscarded
                        | PlanWarning::ExtraVideoStreamsDiscarded { .. }
                        | PlanWarning::AttachmentsDiscarded { .. }
                )
            })
            .collect()
    }

    #[test]
    fn mp4_warns_about_cover_extra_video_and_attachments() {
        let mut p = probe();
        p.cover_art = Some(true);
        p.extra_video_streams = Some(2);
        p.attachment_count = Some(3);
        let (_, w) = map_of(&p, &cfg_mp4());
        assert_eq!(
            stream_warnings(&w),
            vec![
                &PlanWarning::CoverArtDiscarded,
                &PlanWarning::ExtraVideoStreamsDiscarded { count: 2 },
                &PlanWarning::AttachmentsDiscarded { count: 3 },
            ]
        );
    }

    #[test]
    fn mkv_warns_only_about_extra_video() {
        let mut p = probe();
        p.cover_art = Some(true);
        p.extra_video_streams = Some(1);
        p.attachment_count = Some(2);
        let (_, w) = map_of(&p, &cfg_mkv());
        assert_eq!(
            stream_warnings(&w),
            vec![&PlanWarning::ExtraVideoStreamsDiscarded { count: 1 }]
        );
    }

    #[test]
    fn no_stream_warnings_when_unknown_or_zero() {
        let (_, w) = map_of(&probe(), &cfg_mp4());
        assert!(stream_warnings(&w).is_empty());
        let mut p = probe();
        p.cover_art = Some(false);
        p.extra_video_streams = Some(0);
        p.attachment_count = Some(0);
        let (_, w) = map_of(&p, &cfg_mp4());
        assert!(stream_warnings(&w).is_empty());
    }
}
