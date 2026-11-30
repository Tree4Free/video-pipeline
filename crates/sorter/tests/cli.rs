//! `vp-sorter prerun`: Ausgabe des CLI stimmt mit der Auswertung des Handlers überein (#39).

use std::fs;
use std::process::Command;

use serde_json::Value;
use vp_sorter::naming::SorterConfig;
use vp_sorter::prerun::{analyze_prerun, scan};

const NAMES: [&str; 6] = [
    "Lena Muster - Sommerlied.mkv",
    "Lena Muster - Winterlied.mp4",
    "Neue Band - Lied.mp4",
    "Neue Band Zwei.mp4",
    "sub/VID_0001.mp4",
    "sub/Solo - Lied.mov",
];

fn run(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_vp-sorter"))
        .arg("prerun")
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn inbox() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for n in NAMES {
        let p = dir.path().join(n);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }
    fs::write(dir.path().join("._Neue Band - Lied.mp4"), b"x").unwrap();
    dir
}

#[test]
fn dir_and_names_give_the_same_result_as_the_handler_logic() {
    let dir = inbox();
    let list = dir.path().join("names.txt");
    fs::write(&list, NAMES.join("\n")).unwrap();
    let artists = dir.path().join("artists.json");
    fs::write(&artists, r#"[{"name": "Lena Muster", "aliases": ["LM"]}]"#).unwrap();

    let by_dir = run(&[
        "--dir",
        dir.path().to_str().unwrap(),
        "--artists",
        artists.to_str().unwrap(),
        "--json",
    ]);
    let by_names = run(&[
        "--names",
        list.to_str().unwrap(),
        "--artists",
        artists.to_str().unwrap(),
        "--json",
    ]);
    assert!(by_dir.0 && by_names.0, "{by_dir:?} {by_names:?}");
    assert_eq!(by_dir.1, by_names.1);

    let files = scan(dir.path()).unwrap();
    let known = [vp_sorter::naming::Artist::new("Lena Muster").with_aliases(["LM"])];
    let expected = analyze_prerun(&files, &SorterConfig::default(), &known).to_event();
    let got: Value = serde_json::from_str(&by_dir.1).unwrap();
    assert_eq!(got, serde_json::to_value(expected).unwrap());
    assert_eq!(got["files_scanned"], 6);
    assert_eq!(got["unorganized_forecast"], 1);
}

#[test]
fn table_lists_candidates_and_forecast() {
    let dir = inbox();
    let (ok, out, _) = run(&["--dir", dir.path().to_str().unwrap()]);
    assert!(ok);
    assert!(out.contains("Lena Muster"), "{out}");
    assert!(out.contains("Neue Band"), "{out}");
    assert!(
        out.contains("Prognose _Unsortiert nach Import aller Kandidaten: 1"),
        "{out}"
    );
}

#[test]
fn needs_dir_or_names_and_reports_unreadable_input() {
    let (ok, _, err) = run(&[]);
    assert!(!ok);
    assert!(err.contains("--dir") || err.contains("--names"), "{err}");
    let (ok, _, err) = run(&["--dir", "/nonexistent-vp-prerun"]);
    assert!(!ok);
    assert!(err.contains("/nonexistent-vp-prerun"), "{err}");
}
