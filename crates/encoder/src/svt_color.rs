//! Colour and HDR10 arguments for `SvtAv1EncApp` (design doc 6.3).
//!
//! The y4m pipe carries no colour primaries, transfer or mastering-display data,
//! so they are passed from the probe as explicit arguments. Pure functions, no I/O.

use vp_common::probe::{HdrFormat, ProbeInfo};

use crate::plan::PlanWarning;

/// ISO/IEC 23091-4 (H.273) code for an ffprobe `color_primaries` name.
pub fn primaries_code(name: &str) -> Option<u8> {
    Some(match name {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "film" => 8,
        "bt2020" => 9,
        "smpte428" => 10,
        "smpte431" => 11,
        "smpte432" => 12,
        "jedec-p22" => 22,
        _ => return None,
    })
}

/// H.273 code for an ffprobe `color_transfer` name.
pub fn transfer_code(name: &str) -> Option<u8> {
    Some(match name {
        "bt709" => 1,
        "gamma22" => 4,
        "gamma28" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "linear" => 8,
        "log100" => 9,
        "log316" => 10,
        "iec61966-2-4" => 11,
        "bt1361e" => 12,
        "iec61966-2-1" => 13,
        "bt2020-10" => 14,
        "bt2020-12" => 15,
        "smpte2084" => 16,
        "smpte428" => 17,
        "arib-std-b67" => 18,
        _ => return None,
    })
}

/// H.273 code for an ffprobe `color_space` (matrix) name.
pub fn matrix_code(name: &str) -> Option<u8> {
    Some(match name {
        "gbr" => 0,
        "bt709" => 1,
        "fcc" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "ycgco" => 8,
        "bt2020nc" => 9,
        "bt2020c" => 10,
        "smpte2085" => 11,
        "chroma-derived-nc" => 12,
        "chroma-derived-c" => 13,
        "ictcp" => 14,
        _ => return None,
    })
}

/// `--color-range` value: `tv` = 0 (studio), `pc` = 1 (full).
pub fn range_code(name: &str) -> Option<u8> {
    match name {
        "tv" => Some(0),
        "pc" => Some(1),
        _ => None,
    }
}

/// Colour, mastering-display and content-light arguments for `SvtAv1EncApp`.
/// Unknown names and missing metadata are skipped, never guessed.
pub fn svt_color_args(probe: &ProbeInfo) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if let Some(color) = &probe.color {
        let mut push = |opt: &str, code: Option<u8>| {
            if let Some(code) = code {
                args.extend([opt.to_string(), code.to_string()]);
            }
        };
        push(
            "--color-primaries",
            color.primaries.as_deref().and_then(primaries_code),
        );
        push(
            "--transfer-characteristics",
            color.transfer.as_deref().and_then(transfer_code),
        );
        push(
            "--matrix-coefficients",
            color.matrix.as_deref().and_then(matrix_code),
        );
        push("--color-range", color.range.as_deref().and_then(range_code));
    }
    if let Some(m) = &probe.mastering_display {
        args.extend([
            "--mastering-display".into(),
            format!(
                "G({:.4},{:.4})B({:.4},{:.4})R({:.4},{:.4})WP({:.4},{:.4})L({:.4},{:.4})",
                m.green_x,
                m.green_y,
                m.blue_x,
                m.blue_y,
                m.red_x,
                m.red_y,
                m.white_x,
                m.white_y,
                m.max_luminance,
                m.min_luminance
            ),
        ]);
    }
    if let Some(c) = &probe.content_light {
        args.extend([
            "--content-light".into(),
            format!("{},{}", c.max_cll, c.max_fall),
        ]);
    }
    args
}

/// Warnings for HDR information that the pipe cannot carry over.
pub fn hdr_warnings(probe: &ProbeInfo) -> Vec<PlanWarning> {
    match probe.hdr {
        HdrFormat::Hdr10 if probe.mastering_display.is_none() || probe.content_light.is_none() => {
            vec![PlanWarning::HdrMetadataIncomplete]
        }
        HdrFormat::Hdr10Plus => vec![PlanWarning::HdrDynamicMetadataDropped {
            format: "hdr10plus".into(),
        }],
        HdrFormat::DolbyVision => vec![PlanWarning::HdrDynamicMetadataDropped {
            format: "dolby_vision".into(),
        }],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe_ext::testing::probe;
    use vp_common::probe::{ColorInfo, ContentLight, MasteringDisplay};

    fn color(p: &str, t: &str, m: &str, r: &str) -> ColorInfo {
        ColorInfo {
            primaries: Some(p.into()),
            transfer: Some(t.into()),
            matrix: Some(m.into()),
            range: Some(r.into()),
        }
    }

    fn hdr10() -> ProbeInfo {
        ProbeInfo {
            hdr: HdrFormat::Hdr10,
            color: Some(color("bt2020", "smpte2084", "bt2020nc", "tv")),
            mastering_display: Some(MasteringDisplay {
                red_x: 0.708,
                red_y: 0.292,
                green_x: 0.17,
                green_y: 0.797,
                blue_x: 0.131,
                blue_y: 0.046,
                white_x: 0.3127,
                white_y: 0.329,
                min_luminance: 0.005,
                max_luminance: 1000.0,
            }),
            content_light: Some(ContentLight {
                max_cll: 1000,
                max_fall: 400,
            }),
            ..probe()
        }
    }

    #[test]
    fn code_tables_sample_and_unknown() {
        assert_eq!(primaries_code("bt2020"), Some(9));
        assert_eq!(primaries_code("smpte432"), Some(12));
        assert_eq!(transfer_code("smpte2084"), Some(16));
        assert_eq!(transfer_code("arib-std-b67"), Some(18));
        assert_eq!(matrix_code("bt2020nc"), Some(9));
        assert_eq!(matrix_code("gbr"), Some(0));
        assert_eq!(range_code("tv"), Some(0));
        assert_eq!(range_code("pc"), Some(1));
        for f in [primaries_code, transfer_code, matrix_code, range_code] {
            assert_eq!(f("nonsense"), None);
        }
    }

    #[test]
    fn hdr10_args() {
        assert_eq!(
            svt_color_args(&hdr10()).join(" "),
            "--color-primaries 9 --transfer-characteristics 16 --matrix-coefficients 9 \
             --color-range 0 --mastering-display \
             G(0.1700,0.7970)B(0.1310,0.0460)R(0.7080,0.2920)WP(0.3127,0.3290)L(1000.0000,0.0050) \
             --content-light 1000,400"
        );
    }

    #[test]
    fn sdr_bt709_has_only_color_args() {
        let p = ProbeInfo {
            color: Some(color("bt709", "bt709", "bt709", "tv")),
            ..probe()
        };
        assert_eq!(
            svt_color_args(&p).join(" "),
            "--color-primaries 1 --transfer-characteristics 1 --matrix-coefficients 1 --color-range 0"
        );
    }

    #[test]
    fn unknown_or_missing_color_gives_no_args() {
        assert!(svt_color_args(&probe()).is_empty());
        let p = ProbeInfo {
            color: Some(color("weird", "weird", "weird", "weird")),
            ..probe()
        };
        assert!(svt_color_args(&p).is_empty());
    }

    #[test]
    fn warnings_per_hdr_format() {
        assert!(hdr_warnings(&hdr10()).is_empty());
        let incomplete = ProbeInfo {
            mastering_display: None,
            ..hdr10()
        };
        assert_eq!(
            hdr_warnings(&incomplete),
            vec![PlanWarning::HdrMetadataIncomplete]
        );
        let plus = ProbeInfo {
            hdr: HdrFormat::Hdr10Plus,
            ..hdr10()
        };
        assert_eq!(
            hdr_warnings(&plus),
            vec![PlanWarning::HdrDynamicMetadataDropped {
                format: "hdr10plus".into()
            }]
        );
        let dv = ProbeInfo {
            hdr: HdrFormat::DolbyVision,
            ..hdr10()
        };
        assert!(matches!(
            hdr_warnings(&dv)[..],
            [PlanWarning::HdrDynamicMetadataDropped { .. }]
        ));
        assert!(hdr_warnings(&probe()).is_empty());
    }
}
