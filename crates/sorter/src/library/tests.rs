use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use vp_common::generated::{SortRule, TrashKind, Ulid, VerifyCompletedV1};
use vp_common::paths::StorageRoot;

use super::*;
use crate::naming::{Artist, MatchConfig};

pub(crate) const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
pub(crate) const OLD: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";
const EVENT: &str = "01JD7X0000000000000000003M";

pub(crate) struct Fx {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) env: LibraryEnv,
}

fn fixture_with(cfg: SorterConfig, artists: &[Artist]) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let storage = StorageRoot::new(dir.path()).unwrap();
    let root = storage.root().to_path_buf();
    let index = ArtistIndex::new(artists, MatchConfig::default());
    Fx {
        _dir: dir,
        root,
        env: LibraryEnv {
            storage,
            config: Arc::new(cfg),
            artists: Arc::new(index),
        },
    }
}

pub(crate) fn fixture() -> Fx {
    fixture_with(SorterConfig::default(), &[Artist::new("Lena Muster")])
}

impl Fx {
    pub(crate) fn put(&self, logical: &str, content: &str) {
        let p = self.root.join(logical);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    pub(crate) fn read(&self, logical: &str) -> String {
        fs::read_to_string(self.root.join(logical)).unwrap()
    }

    pub(crate) fn exists(&self, logical: &str) -> bool {
        self.root.join(logical).exists()
    }

    /// Alle Dateien relativ zur Wurzel, ohne Marker und Papierkorb-Index, sortiert.
    fn files(&self) -> Vec<String> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.file_name().is_some_and(|n| n == ".index") {
                    continue; // trash index, checked in `trash::tests`
                }
                if p.is_dir() {
                    walk(&p, root, out);
                } else if p.file_name().is_some_and(|n| n != "sort.json") {
                    out.push(
                        p.strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &self.root, &mut out);
        out.sort();
        out
    }

    /// Staging-Ergebnis und Original in `work/` anlegen.
    pub(crate) fn stage(&self, ext: &str) {
        self.put(&format!("staging/{VID}/out.{ext}"), "encoded");
        self.put(&format!("work/{VID}/original.mkv"), "original");
    }
}

pub(crate) fn verify(
    name: &str,
    relpath: Option<&str>,
    ext: &str,
    replaces: bool,
) -> VerifyCompletedV1 {
    let example: Value = serde_json::from_str(include_str!(
        "../../../../schemas/examples/verify.completed.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["original_name"] = name.into();
    data["path"] = format!("staging/{VID}/out.{ext}").into();
    match relpath {
        Some(p) => data["inbox_relpath"] = p.into(),
        None => {
            data.as_object_mut().unwrap().remove("inbox_relpath");
        }
    }
    if !replaces {
        data.as_object_mut().unwrap().remove("replaces_video_id");
    }
    serde_json::from_value(data).unwrap()
}

pub(crate) fn input(v: VerifyCompletedV1, replaced_path: Option<&str>) -> PlaceInput {
    let replaced = replaced_path.map(|p| ReplacedFile {
        video_id: VideoId(Ulid::try_from(OLD).unwrap()),
        path: p.to_owned(),
    });
    PlaceInput {
        event_id: Ulid::try_from(EVENT).unwrap(),
        verify: v,
        replaced,
    }
}

pub(crate) fn types(em: &MemoryEmitter) -> Vec<&'static str> {
    em.sent().iter().map(|e| e.event.event_type()).collect()
}

pub(crate) fn validators() -> impl Fn(&str) -> jsonschema::Validator {
    const BASE: &str = "https://schemas.video-pipeline.invalid/";
    let schemas = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                if p.file_name()
                    .is_some_and(|n| n != "examples" && n != "tests")
                {
                    collect(&p, out);
                }
            } else if p.to_string_lossy().ends_with(".schema.json") {
                out.push(p);
            }
        }
    }
    move |rel: &str| {
        let mut files = Vec::new();
        collect(&schemas, &mut files);
        let mut registry = jsonschema::Registry::new();
        for file in files {
            let r = file
                .strip_prefix(&schemas)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let v: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
            registry = registry.add(format!("{BASE}{r}"), v).unwrap();
        }
        let registry = registry.prepare().unwrap();
        jsonschema::options()
            .with_registry(&registry)
            .build(&json!({ "$ref": format!("{BASE}{rel}") }))
            .unwrap()
    }
}

pub(crate) fn assert_valid(events: &[SortEnvelope]) {
    let mk = validators();
    for e in events {
        let t = e.event.event_type();
        let v = mk(&format!("events/{t}.v1.schema.json"));
        let value = e.event.to_value();
        let errors: Vec<String> = v.iter_errors(&value).map(|x| x.to_string()).collect();
        assert!(errors.is_empty(), "{t}: {errors:#?}\n{value:#}");
    }
}

fn placed(o: PlaceOutcome) -> String {
    match o {
        PlaceOutcome::Placed { path } => path,
        PlaceOutcome::Failed => panic!("Placed expected"),
    }
}

// ---- Namensschemata ------------------------------------------------------------------

#[tokio::test]
async fn separator_with_new_artist_emits_artist_added_first() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("Neue Band - Erstes Lied.mkv", None, "mp4", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());

    assert_eq!(path, "library/mno/Neue Band/Erstes Lied.mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert_eq!(
        fx.files(),
        [
            "library/mno/Neue Band/Erstes Lied.mp4".to_string(),
            format!("trash/{VID}/original/original.mkv"),
        ]
    );
    assert_eq!(
        types(&em),
        ["artist.added", "sort.completed", "trash.added"]
    );
    let sent = em.sent();
    let SortEvent::ArtistAdded(a) = &sent[0].event else {
        panic!()
    };
    assert_eq!(a.name.as_str(), "Neue Band");
    assert_eq!(a.match_key.as_str(), "neue band");
    assert_eq!(a.source, vp_common::generated::ArtistSource::Separator);
    let SortEvent::Completed(c) = &sent[1].event else {
        panic!()
    };
    assert_eq!(c.rule, SortRule::Separator);
    assert_eq!(c.title.as_str(), "Erstes Lied");
    assert_eq!(c.path.as_str(), path);
    assert!(c.replaced_video_id.is_none());
    let SortEvent::TrashAdded(t) = &sent[2].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::Original);
    assert_eq!(t.original_path.as_str(), format!("work/{VID}/original.mkv"));
    assert_eq!(
        t.path.as_str(),
        format!("trash/{VID}/original/original.mkv")
    );
    assert_eq!(t.size_bytes, "original".len() as u64);
    assert_eq!(t.video_id.as_ref().unwrap().0.as_str(), VID);
    for e in &sent {
        assert_eq!(e.causation_id.as_str(), EVENT);
        assert_eq!(e.video_id.0.as_str(), VID);
    }
    assert_valid(&sent);
}

#[tokio::test]
async fn separator_with_known_artist_adds_no_artist() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("lena muster - Sommerlied.mkv", None, "mp4", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mp4");
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
}

#[tokio::test]
async fn auto_add_disabled_skips_artist_added() {
    let cfg = SorterConfig {
        auto_add_artists_from_separator: false,
        ..SorterConfig::default()
    };
    let fx = fixture_with(cfg, &[]);
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("Neue Band - Lied.mkv", None, "mp4", false);
    place(&input(v, None), &fx.env, &em).await.unwrap();
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
}

#[tokio::test]
async fn artist_list_rule() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster Sommerlied.mkv", None, "mp4", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mp4");
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    let SortEvent::Completed(c) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(c.rule, SortRule::ArtistList);
    assert_valid(&em.sent());
}

#[tokio::test]
async fn parent_folder_hint() {
    let cfg = SorterConfig {
        inbox_parent_folder_as_artist_hint: true,
        ..SorterConfig::default()
    };
    let fx = fixture_with(cfg, &[Artist::new("Lena Muster")]);
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify(
        "Sommerlied.mkv",
        Some("Konzerte/Lena Muster/Sommerlied.mkv"),
        "mp4",
        false,
    );
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mp4");
    let SortEvent::Completed(c) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(c.rule, SortRule::ParentFolder);
    assert_valid(&em.sent());
}

#[tokio::test]
async fn unorganized() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("irgendein video.mkv", None, "mp4", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/_Unsortiert/irgendein video.mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert_eq!(types(&em), ["sort.unorganized", "trash.added"]);
    let SortEvent::Unorganized(u) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(u.title.as_str(), "irgendein video");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn mkv_fallback_keeps_extension() {
    let fx = fixture();
    fx.stage("mkv");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster - Lied.mkv", None, "mkv", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
}

// ---- Kollision -----------------------------------------------------------------------

#[tokio::test]
async fn collision_takes_next_free_suffix_and_never_overwrites() {
    let fx = fixture();
    fx.stage("mp4");
    fx.put("library/jkl/Lena Muster/Lied.mp4", "first");
    fx.put("library/jkl/Lena Muster/Lied (2).mp4", "second");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster - Lied.mkv", None, "mp4", false);
    let path = placed(place(&input(v, None), &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Lied (3).mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "first");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied (2).mp4"), "second");
    let SortEvent::Completed(c) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(c.path.as_str(), path);
    // Der Titel bleibt ohne Suffix.
    assert_eq!(c.title.as_str(), "Lied");
}

#[test]
fn free_target_is_pure_and_respects_length() {
    let dir = tempfile::tempdir().unwrap();
    let storage = StorageRoot::new(dir.path()).unwrap();
    assert_eq!(
        free_target(&storage, "library/a/x.mp4").unwrap(),
        "library/a/x.mp4"
    );

    let long = "ä".repeat(98); // 196 Bytes
    let name = format!("{long}.mp4");
    let logical = format!("library/a/{name}");
    fs::create_dir_all(dir.path().join("library/a")).unwrap();
    fs::write(dir.path().join(&logical), "x").unwrap();
    let free = free_target(&storage, &logical).unwrap();
    let file = free.rsplit('/').next().unwrap();
    assert!(file.ends_with(" (2).mp4"), "{file}");
    assert!(
        file.len() <= MAX_COMPONENT_BYTES_FOR_TEST,
        "{} bytes",
        file.len()
    );
    assert_ne!(free, logical);
}

const MAX_COMPONENT_BYTES_FOR_TEST: usize = crate::naming::MAX_COMPONENT_BYTES;

#[test]
fn target_path_with_ext_delegates() {
    let cfg = SorterConfig::default();
    let o = Outcome::Unorganized { name: "a".into() };
    assert_eq!(o.target_path(&cfg), o.target_path_with_ext(&cfg, "mp4"));
    assert_eq!(
        o.target_path_with_ext(&cfg, ".MKV/"),
        "library/_Unsortiert/a.MKV"
    );
}

// ---- Ersetzen ------------------------------------------------------------------------

#[tokio::test]
async fn replaced_file_goes_to_trash_after_new_file_is_placed() {
    let fx = fixture();
    fx.stage("mp4");
    fx.put("library/jkl/Lena Muster/Lied.mp4", "old version");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster - Lied.mkv", None, "mp4", true);
    let path = placed(
        place(
            &input(v, Some("library/jkl/Lena Muster/Lied.mp4")),
            &fx.env,
            &em,
        )
        .await
        .unwrap(),
    );
    // Die alte Datei lag auf dem Zielnamen: die neue bekommt (2), die alte wandert in den Papierkorb.
    assert_eq!(path, "library/jkl/Lena Muster/Lied (2).mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert!(!fx.exists("library/jkl/Lena Muster/Lied.mp4"));
    assert_eq!(
        fx.read(&format!("trash/{OLD}/replaced/Lied.mp4")),
        "old version"
    );
    assert_eq!(types(&em), ["sort.completed", "trash.added", "trash.added"]);
    let sent = em.sent();
    let SortEvent::Completed(c) = &sent[0].event else {
        panic!()
    };
    assert_eq!(c.replaced_video_id.as_ref().unwrap().0.as_str(), OLD);
    let SortEvent::TrashAdded(t) = &sent[2].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::Replaced);
    assert_eq!(t.video_id.as_ref().unwrap().0.as_str(), OLD);
    assert_eq!(t.original_path.as_str(), "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(t.size_bytes, "old version".len() as u64);
    assert_valid(&sent);
}

#[tokio::test]
async fn failed_placement_leaves_replaced_file_alone() {
    let fx = fixture();
    fx.stage("mp4");
    fx.put("library/x/Alt.mp4", "old version");
    // `library/jkl` ist eine Datei: der Zielpfad lässt sich nicht bilden.
    fx.put("library/jkl", "in the way");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster - Lied.mkv", None, "mp4", true);
    let out = place(&input(v, Some("library/x/Alt.mp4")), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, PlaceOutcome::Failed);
    assert_eq!(types(&em), ["sort.failed"]);
    assert_eq!(fx.read("library/x/Alt.mp4"), "old version");
    assert!(!fx.exists(&format!("trash/{OLD}/replaced/Alt.mp4")));
    assert_eq!(fx.read(&format!("staging/{VID}/out.mp4")), "encoded");
    assert_eq!(fx.read(&format!("work/{VID}/original.mkv")), "original");
}

// ---- Idempotenz, Fortsetzen ------------------------------------------------------------

#[tokio::test]
async fn second_call_does_nothing_new() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Neue Band - Lied.mkv", None, "mp4", false), None);
    let first = placed(place(&inp, &fx.env, &em).await.unwrap());
    let files = fx.files();
    let sent = em.sent();
    let second = placed(place(&inp, &fx.env, &em).await.unwrap());
    assert_eq!(first, second);
    assert_eq!(fx.files(), files);
    assert_eq!(em.sent(), sent, "no event is sent twice");
    assert_eq!(
        files.iter().filter(|f| f.starts_with("library/")).count(),
        1
    );
    assert_eq!(files.iter().filter(|f| f.starts_with("trash/")).count(), 1);
}

#[tokio::test]
async fn resume_after_emitter_failure_at_every_stage() {
    // Referenzlauf
    let reference = {
        let fx = fixture();
        fx.stage("mp4");
        fx.put("library/x/Alt.mp4", "old version");
        let em = MemoryEmitter::new();
        let inp = input(
            verify("Neue Band - Lied.mkv", None, "mp4", true),
            Some("library/x/Alt.mp4"),
        );
        place(&inp, &fx.env, &em).await.unwrap();
        (fx.files(), em.sent().len())
    };
    assert_eq!(reference.1, 4);

    for ok_sends in 0..reference.1 {
        let fx = fixture();
        fx.stage("mp4");
        fx.put("library/x/Alt.mp4", "old version");
        let em = MemoryEmitter::new();
        em.fail_after(ok_sends);
        let inp = input(
            verify("Neue Band - Lied.mkv", None, "mp4", true),
            Some("library/x/Alt.mp4"),
        );
        let err = place(&inp, &fx.env, &em).await.unwrap_err();
        assert!(matches!(err, LibraryError::Emit(_)), "{err}");
        let before: Vec<Ulid> = em.sent().iter().map(|e| e.id.clone()).collect();
        assert_eq!(before.len(), ok_sends);

        em.clear_failure();
        placed(place(&inp, &fx.env, &em).await.unwrap());

        assert_eq!(fx.files(), reference.0, "state after failure at {ok_sends}");
        let ids: Vec<Ulid> = em.sent().iter().map(|e| e.id.clone()).collect();
        assert_eq!(ids.len(), reference.1, "failure at {ok_sends}");
        assert_eq!(ids[..before.len()], before[..], "same ids after resume");
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len());
        assert_valid(&em.sent());
    }
}

#[tokio::test]
async fn resume_after_crash_between_rename_and_marker_update() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    em.fail_after(0);
    place(&inp, &fx.env, &em).await.unwrap_err();
    // Simuliert: Datei ist bereits abgelegt (der Emitter schlug erst danach fehl), der Marker
    // steht aber noch auf `Planned`.
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = SortMarker::load(&dir).unwrap().unwrap();
    assert!(fx.exists(&m.target) && !fx.exists(&m.staging_path));
    m.stage = Stage::Planned;
    m.save(&dir).unwrap();

    em.clear_failure();
    let path = placed(place(&inp, &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    assert!(!fx.exists("library/jkl/Lena Muster/Lied (2).mp4"));
}

#[tokio::test]
async fn marker_of_other_event_is_a_conflict() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    place(&inp, &fx.env, &em).await.unwrap();
    let mut other = inp.clone();
    other.event_id = Ulid::try_from("01JD7X0000000000000000009Z").unwrap();
    let err = place(&other, &fx.env, &em).await.unwrap_err();
    assert!(matches!(err, LibraryError::Conflict { .. }), "{err}");
    assert_eq!(types(&em).len(), 2);
}

// ---- Fehler ----------------------------------------------------------------------------

#[tokio::test]
async fn missing_staging_file_fails_without_moving_anything() {
    let fx = fixture();
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    assert_eq!(
        place(&inp, &fx.env, &em).await.unwrap(),
        PlaceOutcome::Failed
    );
    assert_eq!(types(&em), ["sort.failed"]);
    assert_eq!(fx.files(), [format!("work/{VID}/original.mkv")]);
    assert!(!fx.exists(&format!("staging/{VID}/sort.json")));
    assert_valid(&em.sent());
    let SortEvent::Failed(f) = &em.sent()[0].event else {
        panic!()
    };
    assert!(f.detail.as_deref().unwrap().contains("staging"));
}

#[tokio::test]
async fn missing_original_is_skipped_without_trash_event() {
    let fx = fixture();
    fx.put(&format!("staging/{VID}/out.mp4"), "encoded");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    placed(place(&inp, &fx.env, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed"]);
}
