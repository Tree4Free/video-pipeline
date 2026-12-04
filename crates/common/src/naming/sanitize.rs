//! Schritt 5 (Design-Doc 7.2): gültige Datei- und Ordnernamen.

use unicode_normalization::{UnicodeNormalization, is_nfc};

/// Zeichen, die in Datei- oder Ordnernamen unzulässig sind (Design-Doc 7.2).
pub const FORBIDDEN_CHARS: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];

/// Ersatz für unzulässige Zeichen.
pub const REPLACEMENT: char = '_';

/// Höchstlänge eines Pfadbestandteils in Bytes (UTF-8).
///
/// ZFS, APFS und SMB erlauben 255 Bytes. Die Reserve deckt das
/// Kollisions-Suffix ` (NNN)` und eine Endung wie `.mp4.part` ab.
pub const MAX_COMPONENT_BYTES: usize = 200;

/// Platzhalter, falls nach der Bereinigung nichts übrig bleibt.
pub const EMPTY_PLACEHOLDER: &str = "_";

/// Unter Windows reservierte Gerätenamen (relevant für SMB-Clients).
pub(crate) const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub(crate) fn is_forbidden(c: char) -> bool {
    FORBIDDEN_CHARS.contains(&c) || c.is_control()
}

pub(crate) fn trim_edges(s: &str) -> &str {
    s.trim_matches(|c: char| c == '.' || c.is_whitespace())
}

/// Kürzt auf höchstens `max` Bytes, an einer Zeichengrenze.
fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Macht aus einem beliebigen Text einen gültigen Pfadbestandteil
/// (Ordner- oder Dateiname ohne Endung).
///
/// - NFC, unzulässige Zeichen und Steuerzeichen → `_`
/// - führende/abschließende Punkte und Leerzeichen entfernen (Mac, SMB)
/// - auf `max_bytes` kürzen (an einer Zeichengrenze), danach erneut trimmen
/// - nie leer, nie `.`/`..`, keine reservierten Windows-Gerätenamen
pub fn sanitize_component(raw: &str, max_bytes: usize) -> String {
    let replaced: String = raw
        .nfc()
        .map(|c| if is_forbidden(c) { REPLACEMENT } else { c })
        .collect();
    let max_bytes = max_bytes.max(1);
    let mut name = trim_edges(truncate_bytes(trim_edges(&replaced), max_bytes)).to_string();

    // Erst nach dem Kürzen prüfen, sonst könnte das Kürzen einen reservierten
    // Namen erzeugen („CONTEXT“ → „CON“).
    let stem = name.split('.').next().unwrap_or_default();
    if RESERVED_NAMES.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        name.insert(0, REPLACEMENT);
        name = trim_edges(truncate_bytes(&name, max_bytes)).to_string();
    }

    if name.is_empty() {
        EMPTY_PLACEHOLDER.to_string()
    } else {
        name
    }
}

/// Dateiname aus Stamm und Endung; die Endung zählt zur Längengrenze.
pub fn sanitize_file_name(stem: &str, extension: &str) -> String {
    let ext = sanitize_extension(extension);
    let budget = MAX_COMPONENT_BYTES.saturating_sub(ext.len() + 1).max(1);
    let stem = sanitize_component(stem, budget);
    if ext.is_empty() {
        stem
    } else {
        format!("{stem}.{ext}")
    }
}

/// Endung ohne Punkt, nur ASCII-alphanumerisch.
fn sanitize_extension(ext: &str) -> String {
    ext.trim_start_matches('.')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(10)
        .collect()
}

/// Reason why a user-chosen file stem is not a valid file name as it stands.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileNameError {
    #[error("name is empty")]
    Empty,
    #[error("name is not in Unicode NFC")]
    NotNfc,
    #[error("name contains the forbidden character {0:?}")]
    ForbiddenChar(char),
    #[error("name contains a control character")]
    ControlChar,
    #[error("name must not start or end with a dot or whitespace")]
    Edge,
    #[error("{0} is a reserved device name")]
    Reserved(String),
    #[error("name is {bytes} bytes long including the extension (max {max})")]
    TooLong { bytes: usize, max: usize },
}

/// Strictly checks a user-chosen file stem (without extension) against the
/// rules of design doc 7.2 step 5, without sanitizing it.
///
/// `Ok` exactly if `sanitize_file_name(stem, extension)` leaves the name
/// unchanged. Callers normalize to NFC themselves beforehand. `extension`
/// is given without the dot.
pub fn check_file_stem(stem: &str, extension: &str) -> Result<(), FileNameError> {
    if stem.is_empty() {
        return Err(FileNameError::Empty);
    }
    if !is_nfc(stem) {
        return Err(FileNameError::NotNfc);
    }
    for c in stem.chars() {
        if FORBIDDEN_CHARS.contains(&c) {
            return Err(FileNameError::ForbiddenChar(c));
        }
        if c.is_control() {
            return Err(FileNameError::ControlChar);
        }
    }
    if trim_edges(stem).len() != stem.len() {
        return if trim_edges(stem).is_empty() {
            Err(FileNameError::Empty)
        } else {
            Err(FileNameError::Edge)
        };
    }
    let first = stem.split('.').next().unwrap_or_default();
    if RESERVED_NAMES.iter().any(|r| r.eq_ignore_ascii_case(first)) {
        return Err(FileNameError::Reserved(first.to_string()));
    }
    let bytes = stem.len() + 1 + extension.len();
    if bytes > MAX_COMPONENT_BYTES {
        return Err(FileNameError::TooLong {
            bytes,
            max: MAX_COMPONENT_BYTES,
        });
    }
    // Safety net: the sanitizer is the single source of truth.
    if sanitize_file_name(stem, extension) != format!("{stem}.{extension}") {
        return Err(FileNameError::Edge);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_component_rules() {
        let cases = [
            ("a/b\\c:d*e?f\"g<h>i|j", "a_b_c_d_e_f_g_h_i_j"),
            ("  . Name .  ", "Name"),
            ("...", EMPTY_PLACEHOLDER),
            ("", EMPTY_PLACEHOLDER),
            (" ", EMPTY_PLACEHOLDER),
            ("..", EMPTY_PLACEHOLDER),
            ("Zeile\nUmbruch\u{7}", "Zeile_Umbruch_"),
            ("aux", "_aux"),
            ("COM1.txt", "_COM1.txt"),
            ("Console", "Console"),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                sanitize_component(raw, MAX_COMPONENT_BYTES),
                expected,
                "{raw:?}"
            );
        }
        // Trailing dots after truncation are removed again.
        assert_eq!(sanitize_component("abc.def", 4), "abc");
        // Reserved names are detected after truncation as well.
        assert_eq!(sanitize_component("CONTEXT", 3), "_CO");
        assert_eq!(sanitize_file_name("...", "mp4"), "_.mp4");
    }

    #[test]
    fn check_file_stem_variants() {
        let long = "a".repeat(MAX_COMPONENT_BYTES - 4);
        assert_eq!(long.len() + 4, MAX_COMPONENT_BYTES);
        let cases: Vec<(String, Result<(), FileNameError>)> = vec![
            ("".into(), Err(FileNameError::Empty)),
            ("a/b".into(), Err(FileNameError::ForbiddenChar('/'))),
            ("a:b".into(), Err(FileNameError::ForbiddenChar(':'))),
            ("a\u{7}b".into(), Err(FileNameError::ControlChar)),
            (" a".into(), Err(FileNameError::Edge)),
            ("a.".into(), Err(FileNameError::Edge)),
            ("CON".into(), Err(FileNameError::Reserved("CON".into()))),
            (
                "con.backup".into(),
                Err(FileNameError::Reserved("con".into())),
            ),
            (
                format!("{long}a"),
                Err(FileNameError::TooLong {
                    bytes: MAX_COMPONENT_BYTES + 1,
                    max: MAX_COMPONENT_BYTES,
                }),
            ),
            ("Mu\u{308}ller".into(), Err(FileNameError::NotNfc)),
            ("Müller - Live (2019)".into(), Ok(())),
            ("Ölfrisch v1.2-final".into(), Ok(())),
            (long.clone(), Ok(())),
            ("Console".into(), Ok(())),
        ];
        for (stem, expected) in &cases {
            assert_eq!(check_file_stem(stem, "mp4"), *expected, "{stem:?}");
        }
    }

    #[test]
    fn check_file_stem_is_equivalent_to_sanitizer() {
        let long = "a".repeat(MAX_COMPONENT_BYTES);
        let samples = [
            "",
            " ",
            "a",
            "a b",
            "a/b",
            "a:b",
            "a\u{7}",
            " a",
            "a ",
            ".a",
            "a.",
            "...",
            "CON",
            "con.backup",
            "Console",
            "Mu\u{308}ller",
            "Müller",
            "Ölfrisch",
            "a.b-c",
            "x|y",
            "x?y",
            "\t",
            long.as_str(),
            "ab\u{200B}",
        ];
        for stem in samples {
            for ext in ["mp4", "mkv"] {
                assert_eq!(
                    check_file_stem(stem, ext).is_ok(),
                    sanitize_file_name(stem, ext) == format!("{stem}.{ext}"),
                    "{stem:?}.{ext}"
                );
            }
        }
    }
}
