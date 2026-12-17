//! Normalization and text folding for comparisons.

use unicode_normalization::UnicodeNormalization;
use vp_core::naming::{MatchConfig, fold_char};

/// Longest extension (without the dot) that is recognized as a file extension.
const MAX_EXTENSION_CHARS: usize = 5;

/// Removes a file extension (`.mp4`, `.mkv`, ...) if there is one.
///
/// Only a last dot followed by 1-5 alphanumeric ASCII characters (at least one letter)
/// with a non-empty rest before it counts, so that e.g. "Vol. 2" and "Vol.2"
/// stay intact.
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

/// NFC and whitespace cleanup, without replacing underscores.
pub fn nfc_collapse(s: &str) -> String {
    collapse_whitespace(&s.nfc().collect::<String>())
}

/// Normalizes a file name: removes the extension, turns underscores into spaces,
/// collapses runs of whitespace, trims the ends and converts to NFC.
pub fn normalize_file_name(file_name: &str) -> String {
    let stem = strip_extension(file_name);
    let nfc: String = stem.nfc().collect();
    collapse_whitespace(&nfc.replace('_', " "))
}

/// Collapses every run of whitespace (also tabs and non-breaking spaces) into one
/// space and trims the ends.
pub fn collapse_whitespace(s: &str) -> String {
    s.split(char::is_whitespace)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Folded text with a mapping back to the original positions.
pub struct Folded {
    pub text: String,
    /// For each original character: (byte end in the original, byte end in the folded text).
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

    /// Original byte position where a folded prefix of length
    /// `folded_len` ends; only if it ends exactly on a character boundary.
    pub fn original_end(&self, folded_len: usize) -> Option<usize> {
        self.boundaries
            .iter()
            .find(|(_, f)| *f == folded_len)
            .map(|(o, _)| *o)
    }
}
