//! Vorlauf vor dem Erstbestand (Design-Doc 7.2, 15): Dateinamen der Inbox lesen, Künstler aus
//! Namen mit Trennzeichen sammeln und prognostizieren, wie viele Dateien nach dem Import in
//! `_Unsortiert` landen würden.
//!
//! Reine Logik: [`scan`] liest nur Namen (nie Inhalte, nichts wird verschoben), [`analyze_prerun`]
//! ruft dieselben Namensregeln auf wie die echte Ablage ([`naming::analyze`]). Dadurch stimmt die
//! Prognose mit der späteren Sortierung überein.

use std::collections::HashMap;
use std::io;
use std::path::Path;

use vp_common::generated::{
    ArtistName, ArtistPrerunCompletedV1, ArtistPrerunCompletedV1CandidatesItem,
    ArtistPrerunCompletedV1CandidatesItemExamplesItem,
    ArtistPrerunCompletedV1UnorganizedExamplesItem, MatchKey,
};
use vp_common::paths::is_ignored_name;

use crate::naming::{self, Artist, ArtistIndex, NameInput, Outcome, Rule, SorterConfig, fold};

/// Beispiele je Kandidat (Obergrenze laut Schema `artist.prerun_completed`).
pub const MAX_CANDIDATE_EXAMPLES: usize = 5;
/// Beispiele für `_Unsortiert` (Obergrenze laut Schema).
pub const MAX_UNORGANIZED_EXAMPLES: usize = 20;
/// Mehr Kandidaten passen nicht sicher in eine NATS-Nachricht (`max_payload` 4 MB). Die
/// häufigsten bleiben, der Rest wird nur gezählt (siehe [`PrerunReport::dropped_candidates`]).
pub const MAX_CANDIDATES: usize = 20_000;

/// Dateiendungen des Vorlaufs. Entspricht dem Standard von `inbox.extensions` in
/// `schemas/config/analyzer.schema.json`; der Sorter kennt die Analyzer-Konfiguration nicht.
pub const VIDEO_EXTENSIONS: [&str; 16] = [
    "mp4", "m4v", "mkv", "mov", "avi", "webm", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts", "mts",
    "3gp", "ogv", "vob",
];

/// Eine Datei der Inbox (nur Name, kein Inhalt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// Pfad relativ zum gescannten Ordner, mit `/`.
    pub relpath: String,
    /// Dateiname mit Endung.
    pub name: String,
    /// Name des Elternordners, falls die Datei in einem Unterordner liegt.
    pub parent: Option<String>,
}

impl ScannedFile {
    /// Aus einer Zeile mit Dateiname oder relativem Pfad (`Ordner/Name.mkv`).
    pub fn from_line(line: &str) -> Option<Self> {
        let rel = line.trim().replace('\\', "/");
        let mut parts = rel.rsplit('/').filter(|p| !p.is_empty());
        let name = parts.next()?.to_string();
        let parent = parts.next().map(str::to_string);
        Some(Self {
            relpath: rel,
            name,
            parent,
        })
    }
}

fn is_video(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Liest rekursiv die Namen aller Videodateien unter `dir`. Versteckte und Systemdateien
/// (Regel des Analyzers) sowie Symlinks werden übersprungen. Sortiert nach Pfad, damit das
/// Ergebnis reproduzierbar ist.
pub fn scan(dir: &Path) -> io::Result<Vec<ScannedFile>> {
    let mut out = Vec::new();
    walk(dir, "", None, &mut out)?;
    out.sort_by(|a, b| a.relpath.cmp(&b.relpath));
    Ok(out)
}

fn walk(
    dir: &Path,
    prefix: &str,
    parent: Option<&str>,
    out: &mut Vec<ScannedFile>,
) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            tracing::warn!(path = %entry.path().display(), "skipping non-UTF-8 name");
            continue;
        };
        if is_ignored_name(&name) {
            continue;
        }
        let kind = entry.file_type()?;
        let rel = format!("{prefix}{name}");
        if kind.is_dir() {
            walk(&entry.path(), &format!("{rel}/"), Some(&name), out)?;
        } else if kind.is_file() && is_video(&name) {
            out.push(ScannedFile {
                relpath: rel,
                name,
                parent: parent.map(str::to_string),
            });
        }
    }
    Ok(())
}

/// Künstlerkandidat aus der Trennzeichen-Regel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Häufigste Schreibweise (bei Gleichstand die alphabetisch erste).
    pub name: String,
    pub match_key: String,
    pub count: u64,
    /// Schon in der Künstlerliste.
    pub known: bool,
    pub examples: Vec<String>,
}

/// Ergebnis des Vorlaufs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrerunReport {
    pub files_scanned: u64,
    /// Nach Häufigkeit absteigend, dann nach Name.
    pub candidates: Vec<Candidate>,
    /// Dateien, die nach Import aller Kandidaten in `_Unsortiert` landen.
    pub unorganized_forecast: u64,
    pub unorganized_examples: Vec<String>,
    /// Kandidaten, die wegen [`MAX_CANDIDATES`] nicht im Ergebnis stehen.
    pub dropped_candidates: u64,
}

#[derive(Default)]
struct Group {
    spellings: HashMap<String, u64>,
    known: bool,
    count: u64,
    examples: Vec<String>,
}

/// Wertet die Namen aus. `known` ist die aktuelle Künstlerliste.
///
/// Kandidaten sind Künstler, die über die Trennzeichen-Regel gefunden werden. Sie sind `known`,
/// wenn die Liste sie schon enthält (Hauptname oder Alias). Dateien, die schon über Künstlerliste
/// oder Elternordner einsortiert werden, erzeugen keinen Kandidaten.
///
/// Prognose: ein zweiter Durchlauf mit der Liste **plus allen Kandidaten**; gezählt werden die
/// Dateien, für die [`naming::analyze`] dann [`Outcome::Unorganized`] liefert.
pub fn analyze_prerun(files: &[ScannedFile], cfg: &SorterConfig, known: &[Artist]) -> PrerunReport {
    let index = ArtistIndex::new(known, cfg.matching);
    let mut groups: HashMap<String, Group> = HashMap::new();
    for f in files {
        let outcome = naming::analyze(input(f), cfg, &index);
        if let Outcome::Sorted {
            artist,
            rule: Rule::Separator,
            new_artist,
            ..
        } = outcome
        {
            let g = groups.entry(fold(&artist, cfg.matching)).or_default();
            g.count += 1;
            g.known = !new_artist;
            if g.examples.len() < MAX_CANDIDATE_EXAMPLES {
                g.examples.push(f.name.clone());
            }
            *g.spellings.entry(artist).or_default() += 1;
        }
    }

    let mut candidates: Vec<Candidate> = groups
        .into_iter()
        .map(|(key, g)| Candidate {
            name: best_spelling(g.spellings),
            match_key: key,
            count: g.count,
            known: g.known,
            examples: g.examples,
        })
        .collect();
    candidates.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    // Forecast with everything the import would add.
    let mut all: Vec<Artist> = known.to_vec();
    all.extend(
        candidates
            .iter()
            .filter(|c| !c.known)
            .map(|c| Artist::new(c.name.clone())),
    );
    let after = ArtistIndex::new(&all, cfg.matching);
    let mut unorganized_forecast = 0;
    let mut unorganized_examples = Vec::new();
    for f in files {
        if matches!(
            naming::analyze(input(f), cfg, &after),
            Outcome::Unorganized { .. }
        ) {
            unorganized_forecast += 1;
            if unorganized_examples.len() < MAX_UNORGANIZED_EXAMPLES {
                unorganized_examples.push(f.name.clone());
            }
        }
    }

    let dropped = candidates.len().saturating_sub(MAX_CANDIDATES);
    candidates.truncate(MAX_CANDIDATES);
    PrerunReport {
        files_scanned: files.len() as u64,
        candidates,
        unorganized_forecast,
        unorganized_examples,
        dropped_candidates: dropped as u64,
    }
}

fn input(f: &ScannedFile) -> NameInput<'_> {
    let input = NameInput::new(&f.name);
    match &f.parent {
        Some(p) => input.with_parent(p),
        None => input,
    }
}

fn best_spelling(spellings: HashMap<String, u64>) -> String {
    spellings
        .into_iter()
        .max_by(|(a, na), (b, nb)| na.cmp(nb).then_with(|| b.cmp(a)))
        .map(|(s, _)| s)
        .unwrap_or_default()
}

impl PrerunReport {
    /// Payload von `vp.artist.prerun_completed`. Kandidaten, deren Name oder Schlüssel das Schema
    /// verletzt (z. B. länger als 255 Zeichen), werden ausgelassen und geloggt.
    pub fn to_event(&self) -> ArtistPrerunCompletedV1 {
        let candidates = self
            .candidates
            .iter()
            .filter_map(|c| {
                let item = (|| {
                    Some(ArtistPrerunCompletedV1CandidatesItem {
                        count: std::num::NonZeroU64::new(c.count)?,
                        examples: c
                            .examples
                            .iter()
                            .filter_map(|e| {
                                ArtistPrerunCompletedV1CandidatesItemExamplesItem::try_from(
                                    e.as_str(),
                                )
                                .ok()
                            })
                            .collect(),
                        known: c.known,
                        match_key: MatchKey::try_from(c.match_key.as_str()).ok()?,
                        name: ArtistName::try_from(c.name.as_str()).ok()?,
                    })
                })();
                if item.is_none() {
                    tracing::warn!(name = %c.name, "prerun candidate violates the schema; skipped");
                }
                item
            })
            .collect();
        ArtistPrerunCompletedV1 {
            candidates,
            files_scanned: self.files_scanned,
            unorganized_examples: self
                .unorganized_examples
                .iter()
                .filter_map(|e| {
                    ArtistPrerunCompletedV1UnorganizedExamplesItem::try_from(e.as_str()).ok()
                })
                .collect(),
            unorganized_forecast: self.unorganized_forecast,
        }
    }
}

#[cfg(test)]
mod tests;
