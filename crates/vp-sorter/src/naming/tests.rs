//! Table-driven tests for file names and property tests.

use proptest::prelude::*;

use super::*;

fn known_artists() -> Vec<Artist> {
    vec![
        Artist::new("Lena"),
        Artist::new("Lena Muster").with_aliases(["L. Muster", "LeMu"]),
        Artist::new("Lena Muster Band"),
        Artist::new("Anna Beispiel"),
        Artist::new("Ölfrisch"),
        Artist::new("Émile Exemple"),
        Artist::new("Straßenchor"),
        Artist::new("3 Freunde"),
        Artist::new("The Beispiels"),
    ]
}

fn index(cfg: &SorterConfig) -> ArtistIndex {
    ArtistIndex::new(&known_artists(), cfg.matching)
}

fn sorted(group: &str, artist: &str, title: &str, rule: Rule, new_artist: bool) -> Outcome {
    Outcome::Sorted {
        group: group.into(),
        artist: artist.into(),
        title: title.into(),
        rule,
        new_artist,
    }
}

fn unorganized(name: &str) -> Outcome {
    Outcome::Unorganized { name: name.into() }
}

/// NFD form of a text (as macOS can deliver it over SMB).
fn nfd(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfd().collect()
}

#[test]
fn file_name_cases() {
    use Rule::*;
    let cfg = SorterConfig::default();
    let idx = index(&cfg);
    let long_title = "Sehr ".repeat(100) + "langer Titel";

    let cases: Vec<(String, Outcome)> = vec![
        // The three name forms
        (
            "Lena Muster - Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", Separator, false),
        ),
        (
            "Lena Muster Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", ArtistList, false),
        ),
        ("Sommerlied.mp4".into(), unorganized("Sommerlied")),
        // Unknown artist without separator
        (
            "Max Mustermann Lied.mkv".into(),
            unorganized("Max Mustermann Lied"),
        ),
        // New artist through the separator
        (
            "Max Mustermann - Lied.mkv".into(),
            sorted("mno", "Max Mustermann", "Lied", Separator, true),
        ),
        // Further dashes belong to the title
        (
            "Lena Muster - Titel - Live.mp4".into(),
            sorted("jkl", "Lena Muster", "Titel - Live", Separator, false),
        ),
        (
            "Anna Beispiel – Teil 1 — Teil 2.mp4".into(),
            sorted("abc", "Anna Beispiel", "Teil 1 — Teil 2", Separator, false),
        ),
        (
            "Anna Beispiel — Lied.mp4".into(),
            sorted("abc", "Anna Beispiel", "Lied", Separator, false),
        ),
        // A dash without spaces is not a separator
        (
            "Anna Beispiel Hip-Hop-Lied.mp4".into(),
            sorted("abc", "Anna Beispiel", "Hip-Hop-Lied", ArtistList, false),
        ),
        // Prefix artists: "Lena" vs. "Lena Muster" vs. "Lena Muster Band"
        (
            "Lena Sommerlied.mp4".into(),
            sorted("jkl", "Lena", "Sommerlied", ArtistList, false),
        ),
        (
            "Lena Muster Band Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster Band", "Sommerlied", ArtistList, false),
        ),
        (
            "Lena Musterfrau Lied.mp4".into(),
            sorted("jkl", "Lena", "Musterfrau Lied", ArtistList, false),
        ),
        // Word boundary: "Lenas" is not "Lena"
        ("Lenas Lied.mp4".into(), unorganized("Lenas Lied")),
        // Only the artist, no title: cannot be filed
        ("Lena Muster.mp4".into(), unorganized("Lena Muster")),
        // Case and accents in the comparison
        (
            "lena muster sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "sommerlied", ArtistList, false),
        ),
        (
            "Emile Exemple Chanson.mp4".into(),
            sorted("def", "Émile Exemple", "Chanson", ArtistList, false),
        ),
        ("OELFRISCH Lied.mp4".into(), unorganized("OELFRISCH Lied")),
        (
            "Olfrisch Lied.mp4".into(),
            sorted("mno", "Ölfrisch", "Lied", ArtistList, false),
        ),
        (
            "Strassenchor Abendlied.mp4".into(),
            sorted("pqrs", "Straßenchor", "Abendlied", ArtistList, false),
        ),
        // Alias to main name
        (
            "LeMu Winterlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Winterlied", ArtistList, false),
        ),
        (
            "lemu - Winterlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Winterlied", Separator, false),
        ),
        (
            "L. Muster Winterlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Winterlied", ArtistList, false),
        ),
        // Punctuation between artist and title
        (
            "Lena Muster, Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", ArtistList, false),
        ),
        // Underscores and repeated spaces
        (
            "Lena_Muster_-_Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", Separator, false),
        ),
        (
            "  Lena   Muster    Sommerlied  .mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", ArtistList, false),
        ),
        (
            "Lena\tMuster\u{a0}Sommerlied.mp4".into(),
            sorted("jkl", "Lena Muster", "Sommerlied", ArtistList, false),
        ),
        // Letter group: umlaut, accent, sharp s, digit, other character
        (
            "Ölfrisch - Lied.mp4".into(),
            sorted("mno", "Ölfrisch", "Lied", Separator, false),
        ),
        (
            "Über Uns - Lied.mp4".into(),
            sorted("tuv", "Über Uns", "Lied", Separator, true),
        ),
        (
            "ßtar - Lied.mp4".into(),
            sorted("pqrs", "ßtar", "Lied", Separator, true),
        ),
        (
            "3 Freunde Lied.mp4".into(),
            sorted("0-9", "3 Freunde", "Lied", ArtistList, false),
        ),
        (
            "!Bang - Lied.mp4".into(),
            sorted("0-9", "!Bang", "Lied", Separator, true),
        ),
        (
            "(Klammer) - Lied.mp4".into(),
            sorted("0-9", "(Klammer)", "Lied", Separator, true),
        ),
        (
            "Øresund - Lied.mp4".into(),
            sorted("0-9", "Øresund", "Lied", Separator, true),
        ),
        (
            "Борис - Песня.mp4".into(),
            sorted("0-9", "Борис", "Песня", Separator, true),
        ),
        // Articles are not ignored by default
        (
            "The Beispiels Lied.mp4".into(),
            sorted("tuv", "The Beispiels", "Lied", ArtistList, false),
        ),
        // Extensions: unknown or missing ones stay part of the name
        (
            "Lena Muster Vol. 2".into(),
            sorted("jkl", "Lena Muster", "Vol. 2", ArtistList, false),
        ),
        (
            "Lena Muster - Vol. 2.webm".into(),
            sorted("jkl", "Lena Muster", "Vol. 2", Separator, false),
        ),
        // Empty sides at the separator
        (" - Lied.mp4".into(), unorganized("- Lied")),
        ("Max - .mp4".into(), unorganized("Max -")),
        // Very long names
        (
            format!("Lena Muster - {long_title}.mp4"),
            sorted("jkl", "Lena Muster", &long_title, Separator, false),
        ),
    ];

    for (file_name, expected) in cases {
        let got = analyze(NameInput::new(&file_name), &cfg, &idx);
        assert_eq!(got, expected, "Dateiname: {file_name:?}");
    }
}

#[test]
fn nfd_input_gives_nfc_output() {
    let cfg = SorterConfig::default();
    let idx = index(&cfg);
    let cases = [
        (
            "Ölfrisch - Über den Fluss.mp4",
            "Ölfrisch",
            "Über den Fluss",
            Rule::Separator,
        ),
        (
            "Ölfrisch Über den Fluss.mp4",
            "Ölfrisch",
            "Über den Fluss",
            Rule::ArtistList,
        ),
        (
            "Émile Exemple Café.mp4",
            "Émile Exemple",
            "Café",
            Rule::ArtistList,
        ),
    ];
    for (name, artist, title, rule) in cases {
        let input = nfd(name);
        assert_ne!(input, name, "Testeingabe muss wirklich NFD sein");
        let got = analyze(NameInput::new(&input), &cfg, &idx);
        let expected = sorted(&letter_group(artist, &cfg), artist, title, rule, false);
        assert_eq!(got, expected, "NFD-Eingabe: {name:?}");
        assert_eq!(analyze(NameInput::new(name), &cfg, &idx), expected);
    }

    let got = analyze(NameInput::new(&nfd("Café am Fluss.mp4")), &cfg, &idx);
    assert_eq!(got, unorganized("Café am Fluss"));
}

#[test]
fn nfd_artist_list_entries_match_nfc_names() {
    let cfg = SorterConfig::default();
    let idx = ArtistIndex::new(&[Artist::new(nfd("Ölfrisch"))], cfg.matching);
    let got = analyze(NameInput::new("Ölfrisch Lied.mp4"), &cfg, &idx);
    assert_eq!(
        got,
        sorted("mno", "Ölfrisch", "Lied", Rule::ArtistList, false)
    );
}

#[test]
fn empty_artist_list_only_separator_rule() {
    let cfg = SorterConfig::default();
    let idx = ArtistIndex::new(&[], cfg.matching);
    assert_eq!(
        analyze(NameInput::new("Lena Muster Sommerlied.mp4"), &cfg, &idx),
        unorganized("Lena Muster Sommerlied")
    );
    assert_eq!(
        analyze(NameInput::new("Lena Muster - Sommerlied.mp4"), &cfg, &idx),
        sorted("jkl", "Lena Muster", "Sommerlied", Rule::Separator, true)
    );
}

#[test]
fn leading_articles_optional() {
    let mut cfg = SorterConfig::default();
    assert_eq!(letter_group("The Beispiels", &cfg), "tuv");

    cfg.ignore_leading_articles = LeadingArticles::Enabled(true);
    assert_eq!(letter_group("The Beispiels", &cfg), "abc");
    assert_eq!(letter_group("the beispiels", &cfg), "abc");
    assert_eq!(letter_group("Die Ärzte", &cfg), "abc");
    assert_eq!(letter_group("Theodor", &cfg), "tuv", "nur ganzes Wort");
    assert_eq!(
        letter_group("The", &cfg),
        "tuv",
        "nur Artikel bleibt erhalten"
    );

    cfg.ignore_leading_articles = LeadingArticles::List(vec!["Les".into()]);
    assert_eq!(letter_group("Les Exemples", &cfg), "def");
    assert_eq!(letter_group("The Beispiels", &cfg), "tuv");

    // The artist name itself stays unchanged.
    cfg.ignore_leading_articles = LeadingArticles::Enabled(true);
    let idx = index(&cfg);
    assert_eq!(
        analyze(NameInput::new("The Beispiels - Lied.mp4"), &cfg, &idx),
        sorted("abc", "The Beispiels", "Lied", Rule::Separator, false)
    );
}

#[test]
fn letter_groups_are_configurable() {
    let cfg = SorterConfig {
        letter_groups: vec!["a-m".into(), "n-z".into()],
        other_group: "#".into(),
        ..SorterConfig::default()
    };
    // Groups are sets of letters: "a-m" contains a, - and m.
    assert_eq!(letter_group("Anna", &cfg), "a-m");
    assert_eq!(letter_group("Max", &cfg), "a-m");
    assert_eq!(letter_group("Lena", &cfg), "#");
    assert_eq!(letter_group("Zoe", &cfg), "n-z");
    assert_eq!(letter_group("", &cfg), "#");

    // Group names in upper case are compared case-insensitively.
    let upper = SorterConfig {
        letter_groups: vec!["ABC".into(), "DEF".into()],
        ..SorterConfig::default()
    };
    assert_eq!(letter_group("anna", &upper), "ABC");
    assert_eq!(letter_group("Dora", &upper), "DEF");

    let cfg = SorterConfig::default();
    for (artist, group) in [
        ("anna", "abc"),
        ("Dora", "def"),
        ("Gina", "ghi"),
        ("Jana", "jkl"),
        ("Mia", "mno"),
        ("Paula", "pqrs"),
        ("Toni", "tuv"),
        ("Wanda", "wxyz"),
        ("Äpfel", "abc"),
        ("Égalité", "def"),
        ("ẞtar", "pqrs"),
        ("0815", "0-9"),
        ("_unten", "0-9"),
        ("  Anna", "abc"),
    ] {
        assert_eq!(letter_group(artist, &cfg), group, "artist {artist:?}");
    }
}

#[test]
fn parent_folder_hint() {
    let mut cfg = SorterConfig::default();
    let idx = index(&cfg);
    let input = NameInput::new("Sommerlied.mp4").with_parent("Lena_Muster");
    assert_eq!(
        analyze(input, &cfg, &idx),
        unorganized("Sommerlied"),
        "off by default"
    );

    cfg.inbox_parent_folder_as_artist_hint = true;
    assert_eq!(
        analyze(input, &cfg, &idx),
        sorted(
            "jkl",
            "Lena Muster",
            "Sommerlied",
            Rule::ParentFolder,
            false
        )
    );
    // Alias in the folder name
    assert_eq!(
        analyze(NameInput::new("Lied.mp4").with_parent("lemu"), &cfg, &idx),
        sorted("jkl", "Lena Muster", "Lied", Rule::ParentFolder, false)
    );
    // An unknown folder is no hint
    assert_eq!(
        analyze(
            NameInput::new("Lied.mp4").with_parent("Urlaub 2024"),
            &cfg,
            &idx
        ),
        unorganized("Lied")
    );
    // The file name wins over the folder
    assert_eq!(
        analyze(
            NameInput::new("Anna Beispiel - Lied.mp4").with_parent("Lena Muster"),
            &cfg,
            &idx
        ),
        sorted("abc", "Anna Beispiel", "Lied", Rule::Separator, false)
    );
}

#[test]
fn match_options() {
    let mut cfg = SorterConfig::default();
    cfg.matching.case_insensitive = false;
    let idx = index(&cfg);
    assert_eq!(
        analyze(NameInput::new("lena muster Lied.mp4"), &cfg, &idx),
        unorganized("lena muster Lied")
    );

    let mut cfg = SorterConfig::default();
    cfg.matching.ignore_accents = false;
    let idx = index(&cfg);
    assert_eq!(
        analyze(NameInput::new("Emile Exemple Chanson.mp4"), &cfg, &idx),
        unorganized("Emile Exemple Chanson")
    );

    let mut cfg = SorterConfig::default();
    cfg.matching.word_boundary = false;
    let idx = index(&cfg);
    assert_eq!(
        analyze(NameInput::new("Lenas Lied.mp4"), &cfg, &idx),
        sorted("jkl", "Lena", "s Lied", Rule::ArtistList, false)
    );
}

#[test]
fn custom_separators() {
    let cfg = SorterConfig {
        separators: vec![" - ".into(), " ~ ".into()],
        ..SorterConfig::default()
    };
    let idx = ArtistIndex::new(&[], cfg.matching);
    // First occurrence across all separators
    assert_eq!(
        analyze(NameInput::new("A ~ B - C.mp4"), &cfg, &idx),
        sorted("abc", "A", "B - C", Rule::Separator, true)
    );
    // " – " is not configured here
    assert_eq!(
        analyze(NameInput::new("A – B.mp4"), &cfg, &idx),
        unorganized("A – B")
    );
}

#[test]
fn target_paths() {
    let cfg = SorterConfig::default();
    let idx = index(&cfg);
    let cases = [
        (
            "Lena Muster - Sommerlied.mkv",
            "library/jkl/Lena Muster/Lena Muster - Sommerlied.mp4",
        ),
        ("Sommerlied.mov", "library/_Unsortiert/Sommerlied.mp4"),
        ("Mein_Video__1.avi", "library/_Unsortiert/Mein_Video__1.mp4"),
        (
            "AC/DC: Live? - Highway <1>.mp4",
            "library/abc/AC_DC_ Live_/AC_DC_ Live_ - Highway _1_.mp4",
        ),
        (
            "...Punkte - .Versteckt..mp4",
            "library/0-9/Punkte/Punkte - .Versteckt.mp4",
        ),
        (
            "Anna Beispiel - ....mp4",
            "library/abc/Anna Beispiel/Anna Beispiel -.mp4",
        ),
        ("Con - Nul.mp4", "library/abc/_Con/Con - Nul.mp4"),
    ];
    // The artist "...Punkte" starts with another character, so 0-9; the folder name
    // loses its leading dots for Mac/SMB.
    for (name, expected) in cases {
        let outcome = analyze(NameInput::new(name), &cfg, &idx);
        let path = outcome.target_path(&cfg);
        assert_eq!(path, expected, "Dateiname: {name:?}");
    }
}

#[test]
fn artist_is_not_repeated_in_the_file_name() {
    let cfg = SorterConfig::default();
    let name = |artist, title| sorted_file_name(artist, title, "mp4", &cfg);
    assert_eq!(name("Lena", "Lied"), "Lena - Lied.mp4");
    assert_eq!(name("Lena", "LENA – Lied"), "LENA – Lied.mp4");
    assert_eq!(name("Lena", "Lena Lied"), "Lena - Lena Lied.mp4");
    assert_eq!(name("a", "a-ha"), "a - a-ha.mp4");
    assert_eq!(name("A - B", "A - B - C"), "A - B - C.mp4");
    assert_eq!(strip_artist_prefix("Lena - ", "Lena", &cfg), None);
    assert_eq!(
        strip_artist_prefix("Lena - A - B", "Lena", &cfg),
        Some("A - B")
    );
}

#[test]
fn long_names_are_truncated_in_bytes() {
    let cfg = SorterConfig::default();
    let idx = index(&cfg);
    // Multi-byte characters (ä = 2 bytes, 🎵 = 4 bytes), so the byte limit counts.
    let artist = "Ä".repeat(300);
    let title = "🎵".repeat(300);
    let outcome = analyze(
        NameInput::new(&format!("{artist} - {title}.mp4")),
        &cfg,
        &idx,
    );
    let path = outcome.target_path(&cfg);
    let parts: Vec<&str> = path.split('/').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[1], "abc");
    for part in &parts {
        assert!(part.len() <= MAX_COMPONENT_BYTES, "{} Bytes", part.len());
    }
    assert!(parts[3].ends_with(".mp4"));
    assert!(parts[2].chars().all(|c| c == 'Ä'));
}

#[test]
fn normalize_rules() {
    let cases = [
        ("Lena_Muster - Lied.mp4", "Lena Muster - Lied"),
        ("  a   b  .mkv", "a b"),
        ("ohne Endung", "ohne Endung"),
        ("Vol. 2", "Vol. 2"),
        (".mp4", ".mp4"),
        ("archiv.tar.gz", "archiv.tar"),
        ("x.toolongext", "x.toolongext"),
        ("Vol.2", "Vol.2"),
        ("Clip.3gp", "Clip"),
    ];
    for (raw, expected) in cases {
        assert_eq!(normalize_file_name(raw), expected, "{raw:?}");
    }
    assert_eq!(normalize_file_name(&nfd("Öl.mp4")), "Öl");
}

#[test]
fn config_matches_design_doc_yaml() {
    // The settings as JSON.
    let json = r#"{
        "library_root": "library",
        "letter_groups": ["abc", "def", "ghi", "jkl", "mno", "pqrs", "tuv", "wxyz"],
        "other_group": "0-9",
        "ignore_leading_articles": false,
        "separators": [" - ", " – ", " — "],
        "unorganized_dir": "_Unsortiert",
        "inbox_parent_folder_as_artist_hint": false,
        "match": { "case_insensitive": true, "ignore_accents": true, "word_boundary": true },
        "auto_add_artists_from_separator": false,
        "suggest_on_new_artist": true,
        "collision": "suffix"
    }"#;
    let cfg: SorterConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg, SorterConfig::default());

    let cfg: SorterConfig =
        serde_json::from_str(r#"{"ignore_leading_articles": ["The", "Die"]}"#).unwrap();
    assert_eq!(cfg.ignore_leading_articles.articles(), ["The", "Die"]);
    assert_eq!(cfg.letter_groups, SorterConfig::default().letter_groups);
}

// ---------------------------------------------------------------------------
// Property tests
// ---------------------------------------------------------------------------

/// Arbitrary names including control characters, forbidden characters, dots,
/// whitespace, umlauts (NFC/NFD), emojis and very long inputs.
fn any_name() -> impl Strategy<Value = String> {
    let pieces = prop_oneof![
        any::<char>().prop_map(String::from),
        prop::sample::select(vec![
            "/", "\\", ":", "*", "?", "\"", "<", ">", "|", ".", "..", " ", "  ", "_", " - ", " – ",
            " — ", "\t", "\n", "\0", "Ä", "A\u{308}", "ß", "é", "e\u{301}", "🎵", "Lena", "Muster",
            "The", "CON", "nul", ".mp4", "\u{a0}",
        ])
        .prop_map(String::from),
        "[a-zA-Z0-9 ]{1,40}",
    ];
    prop::collection::vec(pieces, 0..80).prop_map(|v| v.concat())
}

fn assert_valid_component(part: &str) {
    assert!(!part.is_empty(), "leerer Bestandteil");
    assert!(
        part.len() <= MAX_COMPONENT_BYTES,
        "zu lang: {} Bytes",
        part.len()
    );
    assert!(
        !part
            .chars()
            .any(|c| FORBIDDEN_CHARS.contains(&c) || c.is_control()),
        "verbotenes Zeichen in {part:?}"
    );
    assert!(
        !part.starts_with(['.', ' ']),
        "leading dot or whitespace in {part:?}"
    );
    assert!(
        !part.ends_with(['.', ' ']),
        "trailing dot or whitespace in {part:?}"
    );
    assert!(
        !part.starts_with(char::is_whitespace) && !part.ends_with(char::is_whitespace),
        "Leerraum am Rand in {part:?}"
    );
    assert_ne!(part, "..");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    #[test]
    fn generated_paths_are_always_valid(
        file_name in any_name(),
        parent in prop::option::of(any_name()),
        hint in any::<bool>(),
    ) {
        let cfg = SorterConfig {
            inbox_parent_folder_as_artist_hint: hint,
            ..SorterConfig::default()
        };
        let idx = index(&cfg);
        let input = NameInput { file_name: &file_name, parent_folder: parent.as_deref() };
        let outcome = analyze(input, &cfg, &idx);
        let path = outcome.target_path(&cfg);

        let parts: Vec<&str> = path.split('/').collect();
        let expected_parts = match &outcome {
            Outcome::Sorted { group, .. } => {
                prop_assert!(
                    cfg.letter_groups.contains(group) || *group == cfg.other_group,
                    "unbekannte Gruppe {group:?}"
                );
                4
            }
            Outcome::Unorganized { .. } => 3,
        };
        prop_assert_eq!(parts.len(), expected_parts, "Pfad {:?}", path);
        prop_assert_eq!(parts[0], "library");
        for part in &parts {
            assert_valid_component(part);
        }
        prop_assert!(parts.last().unwrap().ends_with(".mp4"));
        prop_assert!(parts.last().unwrap().len() > ".mp4".len());
    }

    #[test]
    fn sanitize_component_is_always_valid(raw in any_name(), max in 1usize..=MAX_COMPONENT_BYTES) {
        let out = sanitize_component(&raw, max);
        assert_valid_component(&out);
        prop_assert!(out.len() <= max.max(EMPTY_PLACEHOLDER.len()));
        // Idempotent: a sanitized name stays unchanged.
        prop_assert_eq!(sanitize_component(&out, max), out.clone());
    }

    #[test]
    fn nfc_and_nfd_inputs_give_the_same_outcome(file_name in any_name()) {
        use unicode_normalization::UnicodeNormalization;
        let cfg = SorterConfig::default();
        let idx = index(&cfg);
        let nfc: String = file_name.nfc().collect();
        let nfd: String = file_name.nfd().collect();
        prop_assert_eq!(
            analyze(NameInput::new(&nfc), &cfg, &idx),
            analyze(NameInput::new(&nfd), &cfg, &idx)
        );
    }
}

#[test]
fn no_artist_path_uses_configured_dir_and_sanitizes() {
    let cfg = SorterConfig::default();
    assert_eq!(
        no_artist_path(&cfg, "Sommerlied", "mp4"),
        "library/_Ohne Künstler/Sommerlied.mp4"
    );
    let cfg = SorterConfig {
        no_artist_dir: "Mis/c".into(),
        ..SorterConfig::default()
    };
    assert_eq!(no_artist_path(&cfg, "A:B", "mkv"), "library/Mis_c/A_B.mkv");
}
