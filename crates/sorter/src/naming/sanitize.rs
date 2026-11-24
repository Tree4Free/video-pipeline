//! Schritt 5 (Design-Doc 7.2): gültige Datei- und Ordnernamen.

use unicode_normalization::UnicodeNormalization;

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
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_forbidden(c: char) -> bool {
    FORBIDDEN_CHARS.contains(&c) || c.is_control()
}

fn trim_edges(s: &str) -> &str {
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
