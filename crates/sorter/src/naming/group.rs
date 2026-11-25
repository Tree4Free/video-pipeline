//! Buchstabengruppe nach Design-Doc 7.1.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::config::SorterConfig;

/// Bestimmt die Buchstabengruppe eines Künstlers.
///
/// Umlaute und Akzente zählen als Grundbuchstabe (Ä → a, É → e), ß als s.
/// Beginnt der Name mit einer Ziffer, einem Sonderzeichen oder einem Buchstaben
/// außerhalb aller Gruppen, gilt `other_group`. Optional wird ein führender
/// Artikel ignoriert.
pub fn letter_group(artist: &str, cfg: &SorterConfig) -> String {
    let name = strip_article(artist.trim(), &cfg.ignore_leading_articles.articles());
    let Some(first) = name.chars().next() else {
        return cfg.other_group.clone();
    };
    let base = match first {
        'ß' | 'ẞ' => 's',
        c => std::iter::once(c)
            .nfd()
            .find(|d| !is_combining_mark(*d))
            .unwrap_or(c),
    };
    let lower: String = base.to_lowercase().collect();
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_lowercase()
        && let Some(group) = cfg
            .letter_groups
            .iter()
            .find(|g| g.to_lowercase().contains(c))
    {
        return group.clone();
    }
    cfg.other_group.clone()
}

/// Entfernt einen führenden Artikel („The Beispiels“ → „Beispiels“), sofern
/// danach noch ein Name übrig bleibt. Vergleich ohne Groß-/Kleinschreibung.
fn strip_article<'a>(name: &'a str, articles: &[String]) -> &'a str {
    for article in articles {
        let article = article.trim();
        if article.is_empty() {
            continue;
        }
        if let Some(head) = name.get(..article.len())
            && head.to_lowercase() == article.to_lowercase()
        {
            let rest = &name[article.len()..];
            if rest.starts_with(char::is_whitespace) {
                let rest = rest.trim_start();
                if !rest.is_empty() {
                    return rest;
                }
            }
        }
    }
    name
}
