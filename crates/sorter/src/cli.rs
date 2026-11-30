//! `vp-sorter prerun`: Vorlauf ohne laufende Pipeline (Design-Doc 7.2, 15).
//!
//! Liest Dateinamen aus einem Ordner (`--dir`, rekursiv) oder aus einer Textdatei mit einem
//! Namen oder relativen Pfad je Zeile (`--names`) und gibt dieselbe Auswertung aus wie der
//! Handler für `vp.artist.prerun` (gleiche Funktion [`analyze_prerun`]). Ohne NATS.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::naming::{Artist, SorterConfig};
use crate::prerun::{self, PrerunReport, ScannedFile, analyze_prerun};

/// Argumente von `vp-sorter prerun`.
#[derive(Debug, Clone, clap::Args)]
pub struct PrerunArgs {
    /// Ordner, dessen Dateinamen rekursiv gelesen werden (nur Namen, nichts wird verschoben).
    #[arg(long, conflicts_with = "names", required_unless_present = "names")]
    pub dir: Option<PathBuf>,
    /// Textdatei mit einem Dateinamen (oder relativen Pfad) je Zeile statt eines Ordners.
    #[arg(long)]
    pub names: Option<PathBuf>,
    /// Bekannte Künstler: `.txt` (ein Name je Zeile) oder `.json` (Liste von Namen oder
    /// Objekten `{"name": …, "aliases": […]}`).
    #[arg(long)]
    pub artists: Option<PathBuf>,
    /// Sorter-Konfiguration als JSON (Abschnitt `sorter`); ohne Angabe gelten die Standardwerte.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Ausgabe als JSON (Payload von `vp.artist.prerun_completed`) statt als Tabelle.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{path}: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> CliError + '_ {
    |source| CliError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn json_err(path: &Path) -> impl FnOnce(serde_json::Error) -> CliError + '_ {
    |source| CliError::Json {
        path: path.display().to_string(),
        source,
    }
}

/// Führt den Vorlauf aus und liefert die Ausgabe.
pub fn run_prerun(args: &PrerunArgs) -> Result<String, CliError> {
    let cfg = match &args.config {
        Some(p) => serde_json::from_str(&std::fs::read_to_string(p).map_err(io_err(p))?)
            .map_err(json_err(p))?,
        None => SorterConfig::default(),
    };
    let known = match &args.artists {
        Some(p) => read_artists(p)?,
        None => Vec::new(),
    };
    let files: Vec<ScannedFile> = match (&args.names, &args.dir) {
        (Some(p), _) => std::fs::read_to_string(p)
            .map_err(io_err(p))?
            .lines()
            .filter_map(ScannedFile::from_line)
            .collect(),
        (None, Some(d)) => prerun::scan(d).map_err(io_err(d))?,
        (None, None) => Vec::new(),
    };
    let report = analyze_prerun(&files, &cfg, &known);
    if args.json {
        let value =
            serde_json::to_string_pretty(&report.to_event()).map_err(|source| CliError::Json {
                path: "<output>".into(),
                source,
            })?;
        Ok(value + "\n")
    } else {
        Ok(render_table(&report))
    }
}

fn read_artists(path: &Path) -> Result<Vec<Artist>, CliError> {
    let text = std::fs::read_to_string(path).map_err(io_err(path))?;
    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Entry {
            Name(String),
            Full {
                name: String,
                #[serde(default)]
                aliases: Vec<String>,
            },
        }
        let entries: Vec<Entry> = serde_json::from_str(&text).map_err(json_err(path))?;
        Ok(entries
            .into_iter()
            .map(|e| match e {
                Entry::Name(n) => Artist::new(n),
                Entry::Full { name, aliases } => Artist::new(name).with_aliases(aliases),
            })
            .collect())
    } else {
        Ok(text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(Artist::new)
            .collect())
    }
}

/// Tabelle: Kandidat, Anzahl, bekannt, Beispiele; darunter die Prognose.
pub fn render_table(r: &PrerunReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<40} {:>7}  {:<7} Beispiele",
        "Kandidat", "Anzahl", "bekannt"
    );
    for c in &r.candidates {
        let _ = writeln!(
            out,
            "{:<40} {:>7}  {:<7} {}",
            c.name,
            c.count,
            if c.known { "ja" } else { "nein" },
            c.examples.join(" | ")
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "Dateien gelesen: {}", r.files_scanned);
    let _ = writeln!(out, "Kandidaten: {}", r.candidates.len());
    let _ = writeln!(
        out,
        "Prognose _Unsortiert nach Import aller Kandidaten: {}",
        r.unorganized_forecast
    );
    for e in &r.unorganized_examples {
        let _ = writeln!(out, "  {e}");
    }
    if r.dropped_candidates > 0 {
        let _ = writeln!(
            out,
            "Hinweis: {} seltene Kandidaten fehlen (Obergrenze {}).",
            r.dropped_candidates,
            prerun::MAX_CANDIDATES
        );
    }
    out
}
