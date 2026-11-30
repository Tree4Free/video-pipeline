use std::fs;

use super::*;
use crate::library::tests::validators;

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, b"x").unwrap();
}

fn file(name: &str) -> ScannedFile {
    ScannedFile::from_line(name).unwrap()
}

fn files(names: &[&str]) -> Vec<ScannedFile> {
    names.iter().map(|n| file(n)).collect()
}

fn cfg() -> SorterConfig {
    SorterConfig::default()
}

#[test]
fn scan_reads_only_visible_video_names_recursively() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    for rel in [
        "Lena Muster - Sommerlied.mkv",
        "._Lena Muster - Sommerlied.mkv",
        ".DS_Store",
        "Thumbs.db",
        "notes.txt",
        "movie.mp4.part",
        "sub/Anna Beispiel - Lied.MP4",
        "sub/deeper/VID_0001.mov",
        ".hidden/Secret - Clip.mp4",
    ] {
        touch(r, rel);
    }
    let got = scan(r).unwrap();
    let rels: Vec<_> = got.iter().map(|f| f.relpath.as_str()).collect();
    assert_eq!(
        rels,
        [
            "Lena Muster - Sommerlied.mkv",
            "sub/Anna Beispiel - Lied.MP4",
            "sub/deeper/VID_0001.mov"
        ]
    );
    assert_eq!(got[0].parent, None);
    assert_eq!(got[1].parent.as_deref(), Some("sub"));
    assert_eq!(got[2].parent.as_deref(), Some("deeper"));
    assert_eq!(got[2].name, "VID_0001.mov");
    // Nothing was moved or deleted.
    assert!(r.join("._Lena Muster - Sommerlied.mkv").exists());
    assert!(r.join("sub/deeper/VID_0001.mov").exists());
}

#[test]
fn scan_of_missing_dir_is_an_error() {
    assert!(scan(Path::new("/nonexistent-vp-prerun")).is_err());
}

#[test]
fn from_line_takes_last_component_and_parent() {
    let f = file("  Ordner/Sub\\Lena - Lied.mkv ");
    assert_eq!(f.name, "Lena - Lied.mkv");
    assert_eq!(f.parent.as_deref(), Some("Sub"));
    assert!(ScannedFile::from_line("   ").is_none());
}

#[test]
fn candidates_group_by_match_key_with_most_frequent_spelling() {
    let list = files(&[
        "Lena Muster - A.mp4",
        "lena muster - B.mp4",
        "LENA MUSTER - C.mp4",
        "Lena Muster - D.mkv",
        "Éva Ünal - E.mp4",
        "Anna - F.mp4",
        "Anna - G.mp4",
    ]);
    let r = analyze_prerun(&list, &cfg(), &[]);
    assert_eq!(r.files_scanned, 7);
    let got: Vec<_> = r
        .candidates
        .iter()
        .map(|c| (c.name.as_str(), c.match_key.as_str(), c.count, c.known))
        .collect();
    assert_eq!(
        got,
        [
            ("Lena Muster", "lena muster", 4, false),
            ("Anna", "anna", 2, false),
            ("Éva Ünal", "eva unal", 1, false),
        ]
    );
    assert_eq!(r.candidates[0].examples.len(), 4);
}

#[test]
fn examples_are_capped() {
    let names: Vec<String> = (0..9).map(|i| format!("Band - Song {i}.mp4")).collect();
    let list: Vec<_> = names.iter().map(|n| file(n)).collect();
    let r = analyze_prerun(&list, &cfg(), &[]);
    assert_eq!(r.candidates[0].count, 9);
    assert_eq!(r.candidates[0].examples.len(), MAX_CANDIDATE_EXAMPLES);
}

#[test]
fn known_artists_are_marked_and_aliases_resolve() {
    let known = [Artist::new("Lena Muster").with_aliases(["LM"])];
    let list = files(&["LM - A.mp4", "Lena Muster - B.mp4", "Neu - C.mp4"]);
    let r = analyze_prerun(&list, &cfg(), &known);
    let by: Vec<_> = r
        .candidates
        .iter()
        .map(|c| (c.name.as_str(), c.count, c.known))
        .collect();
    assert_eq!(by, [("Lena Muster", 2, true), ("Neu", 1, false)]);
}

#[test]
fn forecast_counts_files_that_stay_unorganized_after_import() {
    let list = files(&[
        "Lena Muster - Sommerlied.mkv",
        // No separator, but starts with a candidate: sorted by the artist list after import.
        "Lena Muster Winterlied.mkv",
        "VID_20240611_191233.mp4",
        "Sommerlied.mp4",
        "sub/Anna - Lied.mp4",
    ]);
    let r = analyze_prerun(&list, &cfg(), &[]);
    assert_eq!(r.unorganized_forecast, 2);
    assert_eq!(
        r.unorganized_examples,
        ["VID_20240611_191233.mp4", "Sommerlied.mp4"]
    );
}

#[test]
fn forecast_uses_parent_folder_hint_only_when_enabled() {
    let list = files(&["Anna/Lied.mp4", "Anna - Anderes.mp4"]);
    let off = analyze_prerun(&list, &cfg(), &[]);
    assert_eq!(off.unorganized_forecast, 1);
    let on_cfg = SorterConfig {
        inbox_parent_folder_as_artist_hint: true,
        ..cfg()
    };
    let on = analyze_prerun(&list, &on_cfg, &[]);
    assert_eq!(on.unorganized_forecast, 0);
}

/// The forecast must equal what the real sort does with the same names once all candidates are
/// in the artist list (the sorter adds them on the fly, `auto_add_artists_from_separator`).
#[test]
fn forecast_matches_actual_sorting_of_the_same_names() {
    let list = files(&[
        "Lena Muster - Sommerlied.mkv",
        "lena muster - Winterlied.mp4",
        "Lena Muster Frühlingslied.mp4",
        "Die Band – Lied 1.mp4",
        "Die Band — Lied 2.mp4",
        "Die Band Lied 3.mp4",
        "Kein Künstler.mp4",
        "IMG_0001.mov",
        "Ordner/Titel.mkv",
        "Ordner/Anna Beispiel - X.mkv",
        "Ordner/Anna Beispiel Y.mkv",
        "x - .mp4",
        " - y.mp4",
    ]);
    let known = [Artist::new("Bekannt")];
    let r = analyze_prerun(&list, &cfg(), &known);

    let mut all = known.to_vec();
    all.extend(r.candidates.iter().map(|c| Artist::new(c.name.clone())));
    let index = ArtistIndex::new(&all, cfg().matching);
    let actual = list
        .iter()
        .filter(|f| {
            matches!(
                naming::analyze(
                    NameInput::new(&f.name).with_parent(f.parent.as_deref().unwrap_or("")),
                    &cfg(),
                    &index
                ),
                Outcome::Unorganized { .. }
            )
        })
        .count();
    // The empty parent above is no artist, so this equals the analysis without a parent.
    assert_eq!(r.unorganized_forecast as usize, actual);
    assert!(actual >= 4, "synthetic inbox should leave some files over");
}

#[test]
fn event_validates_against_the_schema() {
    let list = files(&["Lena Muster - A.mp4", "VID_1.mp4"]);
    let r = analyze_prerun(&list, &cfg(), &[]);
    let value = serde_json::to_value(r.to_event()).unwrap();
    let v = validators()("events/artist.prerun_completed.v1.schema.json");
    let errors: Vec<_> = v.iter_errors(&value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{errors:?}\n{value:#}");
    assert_eq!(value["files_scanned"], 2);
    assert_eq!(value["unorganized_forecast"], 1);
    assert_eq!(value["candidates"][0]["match_key"], "lena muster");
}

#[test]
fn candidates_beyond_the_cap_are_counted_not_sent() {
    let names: Vec<String> = (0..MAX_CANDIDATES + 3)
        .map(|i| format!("Artist {i} - Song.mp4"))
        .collect();
    let list: Vec<_> = names.iter().map(|n| file(n)).collect();
    let r = analyze_prerun(&list, &cfg(), &[]);
    assert_eq!(r.candidates.len(), MAX_CANDIDATES);
    assert_eq!(r.dropped_candidates, 3);
}

#[test]
fn empty_inbox_yields_an_empty_valid_result() {
    let r = analyze_prerun(&[], &cfg(), &[]);
    assert_eq!(r, PrerunReport::default());
    let value = serde_json::to_value(r.to_event()).unwrap();
    let v = validators()("events/artist.prerun_completed.v1.schema.json");
    assert!(v.is_valid(&value), "{value:#}");
}
