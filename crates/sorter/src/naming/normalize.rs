//! Schritt 1 (Design-Doc 7.2): Normalisieren und Text-Faltung für Vergleiche.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::config::MatchConfig;

/// Längste Endung (ohne Punkt), die als Dateiendung erkannt wird.
const MAX_EXTENSION_CHARS: usize = 5;

/// Entfernt eine Dateiendung (`.mp4`, `.mkv`, …), falls vorhanden.
///
/// Als Endung gilt nur ein letzter Punkt mit 1–5 alphanumerischen ASCII-Zeichen
/// (mindestens ein Buchstabe) dahinter und nicht-leerem Rest davor, damit z. B.
/// „Vol. 2“ und „Vol.2“ erhalten bleiben.
pub fn strip_extension(name: &str) -> &str {
    match name.rfind('.') {
        Some(pos) if pos > 0 => {
            let ext = &name[pos + 1..];
            if (1..=MAX_EXTENSION_CHARS).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                && ext.bytes().any(|b| b.is_ascii_alphabetic())
            {
                &name[..pos]
            } else {
                name
            }
        }
        _ => name,
    }
}

/// NFC und Bereinigung von Leerraum, ohne Unterstriche zu ersetzen.
pub fn nfc_collapse(s: &str) -> String {
    collapse_whitespace(&s.nfc().collect::<String>())
}

/// Normalisiert einen Dateinamen (Design-Doc 7.2 Schritt 1): Endung entfernen,
/// Unterstriche zu Leerzeichen, Mehrfach-Leerzeichen zusammenfassen, Ränder
/// trimmen, Unicode nach NFC.
pub fn normalize_file_name(file_name: &str) -> String {
    let stem = strip_extension(file_name);
    let nfc: String = stem.nfc().collect();
    collapse_whitespace(&nfc.replace('_', " "))
}

/// Fasst jede Folge von Leerraum (auch Tabs, geschützte Leerzeichen) zu einem
/// Leerzeichen zusammen und trimmt die Ränder.
pub fn collapse_whitespace(s: &str) -> String {
    s.split(char::is_whitespace)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Faltet ein einzelnes Zeichen für Vergleiche: optional ohne Akzente
/// (NFD, Kombinationszeichen entfernen; ß → ss) und klein geschrieben.
fn fold_char(c: char, cfg: MatchConfig, out: &mut String) {
    let mut push = |c: char| {
        if cfg.case_insensitive {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    };
    if cfg.ignore_accents {
        if c == 'ß' || c == 'ẞ' {
            push('s');
            push('s');
            return;
        }
        for d in std::iter::once(c).nfd() {
            if !is_combining_mark(d) {
                push(d);
            }
        }
    } else {
        push(c);
    }
}

/// Faltet einen Text für Vergleiche (siehe [`fold_char`]).
pub fn fold(s: &str, cfg: MatchConfig) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.nfc() {
        fold_char(c, cfg, &mut out);
    }
    out
}

/// Gefalteter Text mit Rückabbildung auf die Originalpositionen.
pub struct Folded {
    pub text: String,
    /// Für jedes Originalzeichen: (Byte-Ende im Original, Byte-Ende im gefalteten Text).
    pub boundaries: Vec<(usize, usize)>,
}

impl Folded {
    pub fn new(s: &str, cfg: MatchConfig) -> Self {
        let mut text = String::with_capacity(s.len());
        let mut boundaries = Vec::with_capacity(s.len());
        for (i, c) in s.char_indices() {
            fold_char(c, cfg, &mut text);
            boundaries.push((i + c.len_utf8(), text.len()));
        }
        Self { text, boundaries }
    }

    /// Originale Byte-Position, an der ein gefalteter Präfix der Länge
    /// `folded_len` endet – nur wenn er genau auf einer Zeichengrenze endet.
    pub fn original_end(&self, folded_len: usize) -> Option<usize> {
        self.boundaries
            .iter()
            .find(|(_, f)| *f == folded_len)
            .map(|(o, _)| *o)
    }
}
