use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use vp_common::generated::{
    ArtistSource, LibraryMovedV1, LibraryMovedV1Reason, SortAssignV1, SortRequestedV1, SortRule,
    TrashKind, Ulid, VerifyCompletedV1,
};
use vp_common::paths::StorageRoot;

use super::*;
use crate::naming::{Artist, MatchConfig};
use crate::remux::testing::NoRemux;

pub(crate) const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
pub(crate) const OLD: &str = "01J9QH2B4C6D8E0F1G3H5J7K9M";
const EVENT: &str = "01JD7X0000000000000000003M";

pub(crate) struct Fx {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) env: LibraryEnv,
}

fn fixture_with(mut cfg: SorterConfig, artists: &[Artist]) -> Fx {
    // The remux has its own tests (`remux_*`); everything else places the original.
    cfg.remux_to_mp4 = false;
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
    pub(crate) fn files(&self) -> Vec<String> {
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
        source: PlaceSource::Verified(Box::new(v)),
        replaced,
    }
}

/// A `sort.requested` payload for `work/<VID>/original.<ext>` (container as ffprobe reports it).
pub(crate) fn request(
    name: &str,
    ext: &str,
    container: &str,
    sha256: bool,
    replaces: bool,
) -> SortRequestedV1 {
    let example: Value = serde_json::from_str(include_str!(
        "../../../../schemas/examples/sort.requested.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["original_name"] = name.into();
    data["path"] = format!("work/{VID}/original.{ext}").into();
    data["source_probe"]["container"] = container.into();
    let o = data.as_object_mut().unwrap();
    o.remove("inbox_relpath");
    if !sha256 {
        o.remove("sha256");
    }
    if !replaces {
        o.remove("replaces_video_id");
    }
    serde_json::from_value(data).unwrap()
}

pub(crate) fn request_input(r: SortRequestedV1, replaced_path: Option<&str>) -> PlaceInput {
    PlaceInput {
        event_id: Ulid::try_from(EVENT).unwrap(),
        source: PlaceSource::Request(Box::new(r)),
        replaced: replaced_path.map(|p| ReplacedFile {
            video_id: VideoId(Ulid::try_from(OLD).unwrap()),
            path: p.to_owned(),
        }),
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

pub(crate) fn placed(o: PlaceOutcome) -> String {
    match o {
        PlaceOutcome::Placed { path } => path,
        PlaceOutcome::Rejected { .. } | PlaceOutcome::Failed => panic!("Placed expected"),
    }
}

// ---- Namensschemata ------------------------------------------------------------------

#[tokio::test]
async fn separator_with_new_artist_emits_artist_added_first() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("Neue Band - Erstes Lied.mkv", None, "mp4", false);
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );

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
        assert_eq!(e.video_id.as_ref().unwrap().0.as_str(), VID);
    }
    assert_valid(&sent);
}

#[tokio::test]
async fn separator_with_known_artist_adds_no_artist() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("lena muster - Sommerlied.mkv", None, "mp4", false);
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
    place(&input(v, None), &fx.env, &NoRemux, &em)
        .await
        .unwrap();
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
}

#[tokio::test]
async fn artist_list_rule() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify("Lena Muster Sommerlied.mkv", None, "mp4", false);
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
    let path = placed(
        place(&input(v, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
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
            &NoRemux,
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
    let out = place(&input(v, Some("library/x/Alt.mp4")), &fx.env, &NoRemux, &em)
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
    let first = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    let files = fx.files();
    let sent = em.sent();
    let second = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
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
        place(&inp, &fx.env, &NoRemux, &em).await.unwrap();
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
        let err = place(&inp, &fx.env, &NoRemux, &em).await.unwrap_err();
        assert!(matches!(err, LibraryError::Emit(_)), "{err}");
        let before: Vec<Ulid> = em.sent().iter().map(|e| e.id.clone()).collect();
        assert_eq!(before.len(), ok_sends);

        em.clear_failure();
        placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());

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
    place(&inp, &fx.env, &NoRemux, &em).await.unwrap_err();
    // Simuliert: Datei ist bereits abgelegt (der Emitter schlug erst danach fehl), der Marker
    // steht aber noch auf `Planned`.
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = SortMarker::load(&dir).unwrap().unwrap();
    assert!(fx.exists(&m.target) && !fx.exists(&m.source_path));
    m.stage = Stage::Planned;
    m.save(&dir).unwrap();

    em.clear_failure();
    let path = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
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
    place(&inp, &fx.env, &NoRemux, &em).await.unwrap();
    let mut other = inp.clone();
    other.event_id = Ulid::try_from("01JD7X0000000000000000009Z").unwrap();
    let err = place(&other, &fx.env, &NoRemux, &em).await.unwrap_err();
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
        place(&inp, &fx.env, &NoRemux, &em).await.unwrap(),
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
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed"]);
}

// ---- Manuelle Zuordnung (`vp.sort.assign`) und Index der unsortierten Videos -----------

const CMD: &str = "01JD7X0000000000000000004A";
const CMD2: &str = "01JD7X0000000000000000004B";

fn cmd(artist: &str, title: Option<&str>) -> SortAssignV1 {
    let mut v = json!({ "video_id": VID, "artist": artist, "requested_by": "admin" });
    if let Some(t) = title {
        v["title"] = t.into();
    }
    serde_json::from_value(v).unwrap()
}

pub(crate) fn cmd_id(s: &str) -> Ulid {
    Ulid::try_from(s).unwrap()
}

/// Legt ein Video in `_Unsortiert` ab; liefert den Emitter mit den Ablage-Events.
async fn unsorted(fx: &Fx, name: &str) -> MemoryEmitter {
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let v = verify(name, None, "mp4", false);
    place(&input(v, None), &fx.env, &NoRemux, &em)
        .await
        .unwrap();
    em
}

fn assigned(o: AssignOutcome) -> String {
    match o {
        AssignOutcome::Assigned { path } => path,
        AssignOutcome::Rejected => panic!("Assigned expected"),
    }
}

#[tokio::test]
async fn assign_to_known_artist_moves_file_and_emits_manual_completed() {
    let fx = fixture();
    let em = unsorted(&fx, "Mein Sommerlied.mkv").await;
    let before = em.sent().len();
    let c = cmd("Lena Muster", None);
    let path = assigned(assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Mein Sommerlied.mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert!(!fx.exists("library/_Unsortiert/Mein Sommerlied.mp4"));
    let new = &em.sent()[before..];
    assert_eq!(new.len(), 1, "exactly one event per moved file");
    let SortEvent::Completed(done) = &new[0].event else {
        panic!("{:?}", new[0])
    };
    assert_eq!(done.rule, SortRule::Manual);
    assert_eq!(done.path.to_string(), path);
    assert_eq!(new[0].causation_id, cmd_id(CMD));
    assert_valid(new);
}

#[tokio::test]
async fn assign_with_title_correction() {
    let fx = fixture();
    let em = unsorted(&fx, "kaputter titel.mkv").await;
    let before = em.sent().len();
    let c = cmd("Lena Muster", Some("Sommerlied"));
    let path = assigned(assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Sommerlied.mp4");
    let SortEvent::Completed(done) = &em.sent()[before].event else {
        panic!()
    };
    assert_eq!(done.title.as_str(), "Sommerlied");
}

#[tokio::test]
async fn assign_resolves_alias_to_main_name() {
    let fx = fixture_with(
        SorterConfig::default(),
        &[Artist::new("Lena Muster").with_aliases(["LM"])],
    );
    let em = unsorted(&fx, "x.mkv").await;
    let path = assigned(
        assign(&cmd_id(CMD), &cmd("lm", None), &fx.env, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/x.mp4");
    assert!(!types(&em).contains(&"artist.added"));
}

#[tokio::test]
async fn assign_to_new_artist_emits_artist_added_manual_first() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let before = em.sent().len();
    let path = assigned(
        assign(&cmd_id(CMD), &cmd("Neue Band", None), &fx.env, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/mno/Neue Band/Lied.mp4");
    let new = &em.sent()[before..];
    let t: Vec<_> = new.iter().map(|e| e.event.event_type()).collect();
    assert_eq!(t, ["artist.added", "sort.completed"]);
    let SortEvent::ArtistAdded(a) = &new[0].event else {
        panic!()
    };
    assert_eq!(a.source, ArtistSource::Manual);
    assert_eq!(a.match_key.as_str(), "neue band");
    assert_valid(new);
}

#[tokio::test]
async fn assign_collision_takes_next_free_name_and_never_overwrites() {
    let fx = fixture();
    fx.put("library/jkl/Lena Muster/Lied.mp4", "existing");
    let em = unsorted(&fx, "Lied.mkv").await;
    let path = assigned(
        assign(&cmd_id(CMD), &cmd("Lena Muster", None), &fx.env, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied (2).mp4");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "existing");
    assert_eq!(fx.read(&path), "encoded");
}

#[tokio::test]
async fn duplicate_assign_moves_once_and_sends_nothing_new() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let c = cmd("Neue Band", None);
    assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap();
    let first = em.sent();
    let again = assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap();
    assert_eq!(em.sent(), first);
    assert_eq!(assigned(again), "library/mno/Neue Band/Lied.mp4");
    assert!(!fx.exists("library/mno/Neue Band/Lied (2).mp4"));
}

#[tokio::test]
async fn assign_resumes_after_emit_failure_with_same_ids() {
    for fail_after in [0, 1] {
        let fx = fixture();
        let em = unsorted(&fx, "Lied.mkv").await;
        let before = em.sent().len();
        let c = cmd("Neue Band", None);
        em.fail_after(fail_after);
        assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap_err();
        // Datei ist verschoben, Rest der Events fehlt noch.
        assert!(fx.exists("library/mno/Neue Band/Lied.mp4"));
        assert_eq!(em.sent().len(), before + fail_after);
        em.clear_failure();
        assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap();
        let new = &em.sent()[before..];
        let t: Vec<_> = new.iter().map(|e| e.event.event_type()).collect();
        assert_eq!(t, ["artist.added", "sort.completed"], "{fail_after}");
        let ids: HashSet<_> = new.iter().map(|e| e.id.to_string()).collect();
        assert_eq!(ids.len(), 2);
    }
}

#[tokio::test]
async fn assign_resumes_after_crash_between_rename_and_marker_update() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let before = em.sent().len();
    let c = cmd("Lena Muster", None);
    // Plan speichern, dann Datei verschieben, ohne die Stufe zu speichern (simulierter Absturz).
    em.fail_after(0);
    assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap_err();
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = SortMarker::load(&dir).unwrap().unwrap();
    let plan = m.assign.as_mut().unwrap();
    plan.stage = AssignStage::Planned;
    m.save(&dir).unwrap();
    em.clear_failure();
    let path = assigned(assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(em.sent().len(), before + 1);
}

#[tokio::test]
async fn assign_of_unknown_video_is_rejected_without_moving() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let out = assign(&cmd_id(CMD), &cmd("Bob", None), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(types(&em), ["sort.failed"]);
    assert!(fx.files().is_empty());
}

fn types_of(events: &[SortEnvelope]) -> Vec<&'static str> {
    events.iter().map(|e| e.event.event_type()).collect()
}

#[tokio::test]
async fn second_command_for_assigned_video_is_rejected() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    assign(&cmd_id(CMD), &cmd("Lena Muster", None), &fx.env, &em)
        .await
        .unwrap();
    let before = em.sent().len();
    let out = assign(&cmd_id(CMD2), &cmd("Bob", None), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert!(fx.exists("library/jkl/Lena Muster/Lied.mp4"));
    assert_eq!(types_of(&em.sent()[before..]), ["sort.failed"]);
}

#[tokio::test]
async fn unorganized_index_lists_only_open_unsorted_videos() {
    let fx = fixture();
    assert!(
        super::unorganized::unorganized(&fx.env.storage)
            .unwrap()
            .is_empty()
    );
    let em = unsorted(&fx, "Lied.mkv").await;
    let list = super::unorganized::unorganized(&fx.env.storage).unwrap();
    assert_eq!(
        list,
        [UnorganizedEntry {
            video_id: VID.into(),
            path: "library/_Unsortiert/Lied.mp4".into(),
            original_name: "Lied.mkv".into(),
            parent_folder: None,
        }]
    );
    // Marker ohne Namen (älterer Stand): Name aus Titel und Endung.
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = SortMarker::load(&dir).unwrap().unwrap();
    m.original_name = None;
    m.save(&dir).unwrap();
    assert_eq!(
        super::unorganized::unorganized(&fx.env.storage).unwrap()[0].original_name,
        "Lied.mp4"
    );
    // Nach der Zuordnung nicht mehr enthalten.
    assign(&cmd_id(CMD), &cmd("Lena Muster", None), &fx.env, &em)
        .await
        .unwrap();
    assert!(
        super::unorganized::unorganized(&fx.env.storage)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn suggestion_event_validates_against_schema() {
    let fx = fixture();
    let entry = UnorganizedEntry {
        video_id: VID.into(),
        path: "library/_Unsortiert/Lena Muster - Lied.mp4".into(),
        original_name: "Lena Muster - Lied.mkv".into(),
        parent_folder: None,
    };
    let s = crate::resort::suggestions(&[entry], &fx.env.config, &fx.env.artists, "Lena Muster");
    assert_eq!(s.len(), 1);
    assert_valid(&[SortEnvelope {
        id: Ulid::try_from(CMD).unwrap(),
        causation_id: Ulid::try_from(EVENT).unwrap(),
        video_id: Some(s[0].video_id.clone()),
        event: SortEvent::Suggested(s[0].clone()),
    }]);
}

// ---- Bibliotheksdateien verschieben (#142) -----------------------------------------------

pub(crate) const VID2: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T2W";
const VID3: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T3X";
const CAUSE: &str = "01JD7X0000000000000000005A";

pub(crate) fn cause() -> Ulid {
    cmd_id(CAUSE)
}

pub(crate) fn vid(s: &str) -> VideoId {
    VideoId(Ulid::try_from(s).unwrap())
}

/// Legt eine fertig einsortierte Bibliotheksdatei samt Marker an.
pub(crate) fn lib_file(fx: &Fx, id: &str, artist: &str, title: &str, content: &str) -> String {
    let path = format!("library/x/{artist}/{title}.mp4");
    fx.put(&path, content);
    let marker = SortMarker {
        source_event_id: EVENT.into(),
        video_id: id.into(),
        stage: Stage::Done,
        emitted: 2,
        source_path: format!("staging/{id}/out.mp4"),
        target: path.clone(),
        result: SortResult::Sorted {
            artist: artist.into(),
            title: title.into(),
            rule: SortRule::Separator,
            add_artist_match_key: None,
        },
        artist_event_id: new_ulid(),
        sort_event_id: new_ulid(),
        replaced_video_id: None,
        original: None,
        replaced: None,
        original_name: None,
        inbox_relpath: None,
        verify: None,
        request: None,
        sha256: None,
        placed: None,
        remux: None,
        assign: None,
        moves: Vec::new(),
        reencodes: Vec::new(),
    };
    let dir = fx.root.join(format!("staging/{id}"));
    fs::create_dir_all(&dir).unwrap();
    marker.save(&dir).unwrap();
    path
}

pub(crate) fn moved_events(em: &MemoryEmitter) -> Vec<LibraryMovedV1> {
    em.sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::Moved(m) => Some(m.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn rel_fixture() -> Fx {
    fixture_with(
        SorterConfig::default(),
        &[Artist::new("Zappa"), Artist::new("Lena Muster")],
    )
}

#[tokio::test]
async fn rename_moves_all_files_across_letter_groups_with_one_event_each() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Abba", "Lied", "a1");
    lib_file(&fx, VID2, "Abba", "Zweites", "a2");
    lib_file(&fx, VID3, "Lena Muster", "Fremd", "other");
    let em = MemoryEmitter::new();
    let n = move_artist(
        &cause(),
        &["Abba".to_owned()],
        "Zappa",
        LibraryMovedV1Reason::ArtistRenamed,
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(n, 2);
    let moved = moved_events(&em);
    assert_eq!(moved.len(), 2, "exactly one event per file");
    for m in &moved {
        assert_eq!(m.reason, LibraryMovedV1Reason::ArtistRenamed);
        assert_eq!(m.artist.as_ref().unwrap().as_str(), "Zappa");
    }
    let tos: Vec<String> = moved.iter().map(|m| m.to.to_string()).collect();
    assert!(
        tos.iter().all(|t| t.starts_with("library/wxyz/Zappa/")),
        "{tos:?}"
    );
    assert_eq!(fx.read(&tos[0]), "a1");
    assert_eq!(fx.read(&tos[1]), "a2");
    assert!(!fx.exists("library/x/Abba/Lied.mp4"));
    // Alter Ordner bleibt, andere Künstler unberührt.
    assert!(fx.root.join("library/x/Abba").is_dir());
    assert_eq!(fx.read("library/x/Lena Muster/Fremd.mp4"), "other");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn merge_with_title_collision_never_overwrites() {
    let fx = rel_fixture();
    lib_file(&fx, VID2, "Abba", "Lied", "source");
    // Bestehende Datei des Ziel-Künstlers am Zielpfad.
    let wanted = "library/wxyz/Zappa/Lied.mp4";
    fx.put(wanted, "target");
    let em = MemoryEmitter::new();
    move_artist(
        &cause(),
        &["Abba".to_owned()],
        "Zappa",
        LibraryMovedV1Reason::ArtistMerged,
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    let moved = moved_events(&em);
    assert_eq!(moved.len(), 1);
    let m = &moved[0];
    assert_eq!(m.video_id, vid(VID2));
    assert_eq!(m.to.as_str(), "library/wxyz/Zappa/Lied (2).mp4");
    assert_eq!(m.reason, LibraryMovedV1Reason::ArtistMerged);
    assert_eq!(fx.read(wanted), "target");
    assert_eq!(fx.read("library/wxyz/Zappa/Lied (2).mp4"), "source");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn assign_of_library_file_moves_it_and_adds_new_artist_first() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Lena Muster", "Lied", "content");
    let em = MemoryEmitter::new();
    let out = assign(&cmd_id(CMD), &cmd("Neue Band", Some("Neu")), &fx.env, &em)
        .await
        .unwrap();
    let path = assigned(out);
    assert_eq!(fx.read(&path), "content");
    assert!(!fx.exists(&from));
    assert_eq!(types(&em), ["artist.added", "library.moved"]);
    let m = &moved_events(&em)[0];
    assert_eq!(m.reason, LibraryMovedV1Reason::SortAssign);
    assert_eq!(m.from.as_str(), from);
    assert_eq!(m.to.as_str(), path);
    assert_eq!(m.title.as_ref().unwrap().as_str(), "Neu");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn relocation_is_idempotent_with_same_event_ids() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Abba", "Lied", "a1");
    let em = MemoryEmitter::new();
    let (c, src) = (cause(), ["Abba".to_owned()]);
    let run = || {
        move_artist(
            &c,
            &src,
            "Zappa",
            LibraryMovedV1Reason::ArtistRenamed,
            &fx.env,
            &em,
        )
    };
    run().await.unwrap();
    let first = em.sent();
    let files = fx.files();
    run().await.unwrap();
    assert_eq!(em.sent(), first, "no second move, no second event");
    assert_eq!(fx.files(), files);
    // Direktaufruf mit demselben Auslöser: gleiche Antwort, kein weiteres Event.
    let out = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Zappa"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert!(matches!(out, MoveOutcome::Moved { .. }));
    assert_eq!(em.sent(), first);
}

#[tokio::test]
async fn relocation_resumes_after_emit_failure_and_after_crash_before_marker_update() {
    let fx = rel_fixture();
    lib_file(&fx, VID, "Abba", "Lied", "a1");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let r = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Zappa"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await;
    assert!(r.is_err());
    assert!(em.sent().is_empty());
    assert!(fx.exists("library/wxyz/Zappa/Lied.mp4"), "already moved");
    // Das Video ist weiter über den alten Künstler auffindbar (unfertiger Plan).
    assert_eq!(
        super::library_index::by_artist(&fx.env.storage, "Abba")
            .unwrap()
            .len(),
        1
    );
    em.clear_failure();
    let n = move_artist(
        &cause(),
        &["Abba".to_owned()],
        "Zappa",
        LibraryMovedV1Reason::ArtistRenamed,
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(n, 1);
    assert_eq!(moved_events(&em).len(), 1, "sent exactly once");

    // Absturz nach rename, vor Marker-Update: Datei liegt schon am Ziel, Plan noch `Planned`.
    let fx = rel_fixture();
    lib_file(&fx, VID, "Abba", "Lied", "a1");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let _ = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Zappa"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await;
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut marker = SortMarker::load(&dir).unwrap().unwrap();
    marker.moves[0].stage = MoveStage::Planned;
    marker.save(&dir).unwrap();
    em.clear_failure();
    move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Zappa"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(moved_events(&em).len(), 1);
    assert_eq!(fx.read("library/wxyz/Zappa/Lied.mp4"), "a1");
}

#[tokio::test]
async fn target_equal_to_current_path_moves_nothing_and_sends_nothing() {
    let fx = rel_fixture();
    let path = "library/x/Lena Muster/Lied.mp4";
    lib_file(&fx, VID, "Lena Muster", "Lied", "c");
    // Aktueller Pfad entspricht dem Zielschema nur, wenn Gruppe stimmt: Datei dorthin legen.
    let wanted = "library/jkl/Lena Muster/Lied.mp4";
    fs::create_dir_all(fx.root.join("library/jkl/Lena Muster")).unwrap();
    fs::rename(fx.root.join(path), fx.root.join(wanted)).unwrap();
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut marker = SortMarker::load(&dir).unwrap().unwrap();
    marker.target = wanted.into();
    marker.save(&dir).unwrap();
    let em = MemoryEmitter::new();
    let out = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Lena Muster"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        MoveOutcome::Unchanged {
            path: wanted.into()
        }
    );
    assert!(em.sent().is_empty());
}

#[tokio::test]
async fn unorganized_video_is_not_in_library_for_relocation() {
    let fx = rel_fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let before = em.sent().len();
    let out = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Zappa"),
            title: None,
            reason: LibraryMovedV1Reason::ArtistRenamed,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(out, MoveOutcome::NotInLibrary);
    assert_eq!(em.sent().len(), before);
    assert!(fx.exists("library/_Unsortiert/Lied.mp4"));
}

#[tokio::test]
async fn file_assigned_from_unsorted_follows_later_rename() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    assign(&cmd_id(CMD), &cmd("Lena Muster", None), &fx.env, &em)
        .await
        .unwrap();
    let list = super::library_index::by_artist(&fx.env.storage, "Lena Muster").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].path, "library/jkl/Lena Muster/Lied.mp4");
}

// ---- Filing without an artist (`vp.sort.assign` without `artist`) ----------------------

fn cmd_no_artist(title: Option<&str>) -> SortAssignV1 {
    let mut v = json!({ "video_id": VID, "requested_by": "admin" });
    if let Some(t) = title {
        v["title"] = t.into();
    }
    serde_json::from_value(v).unwrap()
}

#[tokio::test]
async fn assign_without_artist_files_into_no_artist_dir() {
    let fx = fixture();
    let em = unsorted(&fx, "Mein Sommerlied.mkv").await;
    let before = em.sent().len();
    let c = cmd_no_artist(Some("Sommerlied"));
    let path = assigned(assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap());
    assert_eq!(path, "library/_Ohne Künstler/Sommerlied.mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert!(!fx.exists("library/_Unsortiert/Mein Sommerlied.mp4"));
    let new = &em.sent()[before..];
    assert_eq!(new.len(), 1, "no artist.added, one sort.completed");
    let SortEvent::Completed(done) = &new[0].event else {
        panic!("{:?}", new[0])
    };
    assert_eq!(done.rule, SortRule::NoArtist);
    assert!(done.artist.is_none());
    assert_eq!(done.title.as_str(), "Sommerlied");
    assert_eq!(done.path.to_string(), path);
    assert_valid(new);
    // No longer unsorted, and not listed under any artist.
    assert!(
        super::unorganized::unorganized(&fx.env.storage)
            .unwrap()
            .is_empty()
    );
    let entry = super::library_index::entry(&fx.env.storage, VID)
        .unwrap()
        .unwrap();
    assert_eq!(entry.artist, None);
    assert_eq!(entry.path, path);
}

#[tokio::test]
async fn assign_without_artist_uses_configured_dir_and_suffixes_collisions() {
    let fx = fixture_with(
        SorterConfig {
            no_artist_dir: "Misc".into(),
            ..SorterConfig::default()
        },
        &[Artist::new("Lena Muster")],
    );
    fx.put("library/Misc/Lied.mp4", "existing");
    let em = unsorted(&fx, "Lied.mkv").await;
    let path = assigned(
        assign(&cmd_id(CMD), &cmd_no_artist(None), &fx.env, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/Misc/Lied (2).mp4");
    assert_eq!(fx.read("library/Misc/Lied.mp4"), "existing");
}

#[tokio::test]
async fn duplicate_assign_without_artist_moves_once() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let c = cmd_no_artist(None);
    assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap();
    let first = em.sent();
    let again = assign(&cmd_id(CMD), &c, &fx.env, &em).await.unwrap();
    assert_eq!(em.sent(), first);
    assert_eq!(assigned(again), "library/_Ohne Künstler/Lied.mp4");
}

#[tokio::test]
async fn video_without_artist_can_be_renamed_in_place() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    assign(&cmd_id(CMD), &cmd_no_artist(None), &fx.env, &em)
        .await
        .unwrap();
    let before = em.sent().len();
    let rename_cmd: vp_common::generated::LibraryRenameV1 = serde_json::from_value(
        json!({ "video_id": VID, "title": "Neuer Titel", "requested_by": "admin" }),
    )
    .unwrap();
    let out = super::rename::rename(&cmd_id(CMD2), &rename_cmd, &fx.env, &em)
        .await
        .unwrap();
    let to = "library/_Ohne Künstler/Neuer Titel.mp4";
    assert_eq!(
        out,
        super::rename::RenameOutcome::Renamed { path: to.into() }
    );
    assert_eq!(fx.read(to), "encoded");
    let new = &em.sent()[before..];
    let SortEvent::Moved(m) = &new[0].event else {
        panic!("{:?}", new[0])
    };
    assert!(m.artist.is_none(), "still without an artist");
    assert_eq!(m.to.as_str(), to);
    assert_valid(new);
}

#[tokio::test]
async fn library_file_with_artist_cannot_be_filed_without_one() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    let before = em.sent().len();
    let out = assign(&cmd_id(CMD), &cmd_no_artist(None), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    let new = &em.sent()[before..];
    let SortEvent::Failed(f) = &new[0].event else {
        panic!("{:?}", new[0])
    };
    assert_eq!(f.error.as_str(), "assign_failed");
    assert!(fx.exists("library/jkl/Lena Muster/Lied.mp4"));
}

// ---- Sort reject (`unorganized_fallback: false`, #196) --------------------------------

pub(crate) fn no_fallback() -> Fx {
    fixture_with(
        SorterConfig {
            unorganized_fallback: false,
            ..SorterConfig::default()
        },
        &[Artist::new("Lena Muster")],
    )
}

pub(crate) fn rejected(o: PlaceOutcome) -> String {
    match o {
        PlaceOutcome::Rejected { path } => path,
        other => panic!("Rejected expected, got {other:?}"),
    }
}

#[tokio::test]
async fn unknown_artist_without_fallback_is_rejected() {
    let fx = no_fallback();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    let path = rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(path, format!("rejected/{VID}/out.mp4"));
    assert_eq!(fx.read(&path), "encoded");
    assert!(!fx.exists(&format!("staging/{VID}/out.mp4")));
    assert_eq!(fx.read(&format!("work/{VID}/original.mkv")), "original");
    assert!(!fx.files().iter().any(|f| f.starts_with("library/")));
    assert!(!fx.files().iter().any(|f| f.starts_with("trash/")));
    assert_eq!(types(&em), ["video.rejected"]);
    let SortEvent::Rejected(r) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(r.reason, vp_common::generated::RejectReason::SortNoRule);
    assert_eq!(r.service, vp_common::generated::ServiceName::Sorter);
    assert_eq!(r.path.as_str(), path);
    assert_eq!(r.original_name.as_str(), "irgendein video.mkv");
    assert_valid(&em.sent());
}

#[tokio::test]
async fn known_artist_without_fallback_is_still_sorted() {
    let fx = no_fallback();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
}

#[tokio::test]
async fn sort_reject_leaves_replaced_file_alone() {
    let fx = no_fallback();
    fx.stage("mp4");
    fx.put("library/jkl/Alt/Alt - Lied.mp4", "old");
    let em = MemoryEmitter::new();
    let inp = input(
        verify("irgendein video.mkv", None, "mp4", true),
        Some("library/jkl/Alt/Alt - Lied.mp4"),
    );
    rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(fx.read("library/jkl/Alt/Alt - Lied.mp4"), "old");
    assert_eq!(types(&em), ["video.rejected"]);
}

#[tokio::test]
async fn duplicate_delivery_of_sort_reject_sends_and_moves_nothing_twice() {
    let fx = no_fallback();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    let first = rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    let (files, sent) = (fx.files(), em.sent());
    let second = rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(first, second);
    assert_eq!(fx.files(), files);
    assert_eq!(em.sent(), sent);
}

#[tokio::test]
async fn sort_reject_resumes_after_emit_failure_with_same_event_id() {
    let fx = no_fallback();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    assert!(place(&inp, &fx.env, &NoRemux, &em).await.is_err());
    assert!(fx.exists(&format!("rejected/{VID}/out.mp4")));
    em.clear_failure();
    rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["video.rejected"]);
}

#[tokio::test]
async fn marker_decision_survives_config_change() {
    let mut fx = no_fallback();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    assert!(place(&inp, &fx.env, &NoRemux, &em).await.is_err());
    em.clear_failure();
    fx.env.config = Arc::new(SorterConfig::default());
    rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["video.rejected"]);
}

#[tokio::test]
async fn fallback_enabled_still_goes_to_unorganized() {
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    let path = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(path, "library/_Unsortiert/irgendein video.mp4");
}

// ---- Retry of a sort reject (#212) -----------------------------------------------------

const RETRY1: &str = "01JD7X0000000000000000006A";
const RETRY2: &str = "01JD7X0000000000000000006B";

/// Runs the retry like the service does: prepare, then `place` with the command id.
async fn retry(fx: &Fx, cmd: &str, em: &MemoryEmitter) -> Option<PlaceOutcome> {
    let cmd = cmd_id(cmd);
    match retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap() {
        retry::RetryPrepared::Place(v) => Some(
            place(
                &PlaceInput {
                    event_id: cmd,
                    source: *v,
                    replaced: None,
                },
                &fx.env,
                &NoRemux,
                em,
            )
            .await
            .unwrap(),
        ),
        retry::RetryPrepared::Ignored(_) => None,
    }
}

async fn rejected_fx(em: &MemoryEmitter) -> Fx {
    let fx = no_fallback();
    fx.stage("mp4");
    let inp = input(verify("irgendein video.mkv", None, "mp4", false), None);
    rejected(place(&inp, &fx.env, &NoRemux, em).await.unwrap());
    fx
}

#[tokio::test]
async fn retry_after_artist_was_added_sorts_the_video() {
    let em = MemoryEmitter::new();
    let mut fx = rejected_fx(&em).await;
    let index = ArtistIndex::new(
        &[Artist::new("Lena Muster"), Artist::new("irgendein")],
        MatchConfig::default(),
    );
    fx.env.artists = Arc::new(index);
    let out = retry(&fx, RETRY1, &em).await.unwrap();
    let path = placed(out);
    assert_eq!(fx.read(&path), "encoded");
    assert!(path.starts_with("library/"), "{path}");
    assert!(!path.contains("_Unsortiert"), "{path}");
    assert!(!fx.exists(&format!("rejected/{VID}/out.mp4")));
    assert_eq!(
        types(&em),
        ["video.rejected", "sort.completed", "trash.added"]
    );
    // The original was trashed by the regular placement; the old marker is kept.
    assert!(!fx.exists(&format!("work/{VID}/original.mkv")));
    assert!(fx.exists(&format!("staging/{VID}/sort.{RETRY1}.rejected.json")));
    let sent = em.sent();
    assert_eq!(sent[1].causation_id, cmd_id(RETRY1));
    assert_valid(&sent);
}

#[tokio::test]
async fn retry_with_fallback_enabled_goes_to_unorganized() {
    let em = MemoryEmitter::new();
    let mut fx = rejected_fx(&em).await;
    fx.env.config = Arc::new(SorterConfig::default());
    let path = placed(retry(&fx, RETRY1, &em).await.unwrap());
    assert_eq!(path, "library/_Unsortiert/irgendein video.mp4");
    assert_eq!(
        types(&em),
        ["video.rejected", "sort.unorganized", "trash.added"]
    );
}

#[tokio::test]
async fn retry_that_still_matches_no_rule_is_rejected_again_with_new_event() {
    let em = MemoryEmitter::new();
    let fx = rejected_fx(&em).await;
    let again = rejected(retry(&fx, RETRY1, &em).await.unwrap());
    assert_eq!(again, format!("rejected/{VID}/out.mp4"));
    assert_eq!(fx.read(&again), "encoded");
    assert_eq!(types(&em), ["video.rejected", "video.rejected"]);
    let sent = em.sent();
    assert_ne!(sent[0].id, sent[1].id);
    // The second reject can be retried again.
    let mut fx = fx;
    fx.env.config = Arc::new(SorterConfig::default());
    placed(retry(&fx, RETRY2, &em).await.unwrap());
}

#[tokio::test]
async fn redelivered_retry_sorts_and_sends_once() {
    let em = MemoryEmitter::new();
    let mut fx = rejected_fx(&em).await;
    fx.env.config = Arc::new(SorterConfig::default());
    let first = placed(retry(&fx, RETRY1, &em).await.unwrap());
    let (files, sent) = (fx.files(), em.sent());
    let second = placed(retry(&fx, RETRY1, &em).await.unwrap());
    assert_eq!(first, second);
    assert_eq!(fx.files(), files);
    assert_eq!(em.sent(), sent);
}

#[tokio::test]
async fn retry_resumes_after_crash_between_archiving_and_planning() {
    let em = MemoryEmitter::new();
    let mut fx = rejected_fx(&em).await;
    fx.env.config = Arc::new(SorterConfig::default());
    // First delivery stops after `prepare_retry` (marker archived, file back in staging).
    let cmd = cmd_id(RETRY1);
    let prepared = retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap();
    assert!(matches!(prepared, retry::RetryPrepared::Place(_)));
    assert!(!fx.exists(&format!("staging/{VID}/sort.json")));
    assert!(fx.exists(&format!("staging/{VID}/out.mp4")));
    placed(retry(&fx, RETRY1, &em).await.unwrap());
    assert_eq!(
        types(&em),
        ["video.rejected", "sort.unorganized", "trash.added"]
    );
}

#[tokio::test]
async fn retry_without_matching_marker_changes_nothing() {
    let storage_only = fixture();
    let cmd = cmd_id(RETRY1);
    let r = retry::prepare_retry(&cmd, &vid(VID), &storage_only.env.storage).unwrap();
    assert_eq!(
        r,
        retry::RetryPrepared::Ignored(retry::IgnoreReason::NoMarker)
    );

    // A sorted video is not a sort reject.
    let fx = fixture();
    fx.stage("mp4");
    let em = MemoryEmitter::new();
    let inp = input(verify("Lena Muster - Lied.mkv", None, "mp4", false), None);
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    let files = fx.files();
    let r = retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap();
    assert_eq!(
        r,
        retry::RetryPrepared::Ignored(retry::IgnoreReason::NotRejected)
    );
    assert_eq!(fx.files(), files);
}

#[tokio::test]
async fn retry_of_old_marker_without_verify_changes_nothing() {
    let em = MemoryEmitter::new();
    let fx = rejected_fx(&em).await;
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = SortMarker::load(&dir).unwrap().unwrap();
    m.verify = None;
    m.save(&dir).unwrap();
    let files = fx.files();
    let r = retry::prepare_retry(&cmd_id(RETRY1), &vid(VID), &fx.env.storage).unwrap();
    assert_eq!(
        r,
        retry::RetryPrepared::Ignored(retry::IgnoreReason::OldMarker)
    );
    assert_eq!(fx.files(), files);
    assert!(fx.exists(&format!("staging/{VID}/sort.json")));
}

#[tokio::test]
async fn retry_with_reject_file_gone_changes_nothing() {
    let em = MemoryEmitter::new();
    let fx = rejected_fx(&em).await;
    fs::remove_file(fx.root.join(format!("rejected/{VID}/out.mp4"))).unwrap();
    let r = retry::prepare_retry(&cmd_id(RETRY1), &vid(VID), &fx.env.storage).unwrap();
    assert_eq!(
        r,
        retry::RetryPrepared::Ignored(retry::IgnoreReason::FileMissing)
    );
    assert!(fx.exists(&format!("staging/{VID}/sort.json")));
}

// ---- Ablage aus work/ (`sort.requested`, ab v0.7) ---------------------------------------

use sha2::{Digest, Sha256};

pub(crate) fn sha_of(content: &str) -> String {
    Sha256::digest(content.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl Fx {
    /// Original in `work/<VID>/original.<ext>`.
    fn put_work(&self, ext: &str) {
        self.put(&format!("work/{VID}/original.{ext}"), "original");
    }
}

#[tokio::test]
async fn request_places_mkv_from_work_with_original_extension() {
    let fx = fixture();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let r = request(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        true,
        false,
    );
    let path = placed(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
    assert_eq!(fx.read(&path), "original");
    // No separate original: nothing in the trash, nothing left in work/.
    assert_eq!(fx.files(), vec![path.clone()]);
    assert_eq!(types(&em), ["sort.completed"]);
    let SortEvent::Completed(c) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(c.remuxed, Some(false));
    assert!(c.sha256.is_some() && c.result.is_some() && c.warnings.is_empty());
    assert_valid(&em.sent());
}

#[tokio::test]
async fn request_places_mp4_and_m4v_as_mp4() {
    for ext in ["mp4", "m4v"] {
        let fx = fixture();
        fx.put_work(ext);
        let em = MemoryEmitter::new();
        let r = request(
            "Lena Muster - Lied.m4v",
            ext,
            "mov,mp4,m4a,3gp,3g2,mj2",
            true,
            false,
        );
        let path = placed(
            place(&request_input(r, None), &fx.env, &NoRemux, &em)
                .await
                .unwrap(),
        );
        assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4", "{ext}");
        assert_eq!(fx.files(), [path]);
    }
    // A QuickTime file keeps its extension; only .mp4/.m4v are renamed.
    let fx = fixture();
    fx.put_work("mov");
    let r = request(
        "Lena Muster - Lied.mov",
        "mov",
        "mov,mp4,m4a,3gp,3g2,mj2",
        true,
        false,
    );
    let em = MemoryEmitter::new();
    let path = placed(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mov");
}

#[tokio::test]
async fn request_without_sha256_computes_it() {
    let fx = fixture();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let r = request(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        false,
        false,
    );
    placed(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    let SortEvent::Completed(c) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(c.sha256.as_ref().unwrap().as_str(), sha_of("original"));
}

#[tokio::test]
async fn request_marker_records_sha256_size_mtime() {
    let fx = fixture();
    fx.put_work("mkv");
    let work = fx.root.join(format!("work/{VID}/original.mkv"));
    let mtime = fs::metadata(&work).unwrap().modified().unwrap();
    let em = MemoryEmitter::new();
    let r = request(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        false,
        false,
    );
    let path = placed(
        place(&request_input(r.clone(), None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    let m = SortMarker::load(&fx.root.join(format!("staging/{VID}")))
        .unwrap()
        .unwrap();
    assert_eq!(m.request, Some(r));
    assert_eq!(m.source_path, format!("work/{VID}/original.mkv"));
    assert_eq!(m.sha256.as_deref(), Some(sha_of("original").as_str()));
    let p = m.placed.unwrap();
    assert_eq!(p.size_bytes, "original".len() as u64);
    let expected = mtime
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i64;
    assert_eq!(p.mtime_unix_ns, expected);
    assert_eq!(m.target, path);
}

#[tokio::test]
async fn request_replaces_existing_video() {
    let fx = fixture();
    fx.put_work("mkv");
    fx.put("library/jkl/Lena Muster/Alt.mp4", "old");
    let em = MemoryEmitter::new();
    let r = request("Lena Muster - Lied.mkv", "mkv", "matroska,webm", true, true);
    let inp = request_input(r, Some("library/jkl/Lena Muster/Alt.mp4"));
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    let sent = em.sent();
    let SortEvent::Completed(c) = &sent[0].event else {
        panic!()
    };
    assert_eq!(c.replaced_video_id.as_ref().unwrap().0.as_str(), OLD);
    let SortEvent::TrashAdded(t) = &sent[1].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::Replaced);
    assert_eq!(t.path.as_str(), format!("trash/{OLD}/replaced/Alt.mp4"));
    assert_eq!(fx.read(&t.path), "old");
    assert!(!fx.exists("library/jkl/Lena Muster/Alt.mp4"));
    assert_valid(&sent);
}

#[tokio::test]
async fn request_unorganized_and_rejected_without_fallback() {
    let fx = fixture();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let r = request("irgendein video.mkv", "mkv", "matroska,webm", true, false);
    let path = placed(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/_Unsortiert/irgendein video.mkv");
    assert_eq!(types(&em), ["sort.unorganized"]);
    assert_valid(&em.sent());

    let fx = no_fallback();
    fx.put_work("mkv");
    fx.put("library/jkl/Alt/Alt.mp4", "old");
    let em = MemoryEmitter::new();
    let r = request("irgendein video.mkv", "mkv", "matroska,webm", false, true);
    let inp = request_input(r, Some("library/jkl/Alt/Alt.mp4"));
    let path = rejected(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(path, format!("rejected/{VID}/original.mkv"));
    assert_eq!(fx.read(&path), "original");
    assert_eq!(fx.read("library/jkl/Alt/Alt.mp4"), "old");
    assert_eq!(types(&em), ["video.rejected"]);
    assert_valid(&em.sent());
}

#[tokio::test]
async fn request_duplicate_delivery_same_ids() {
    let fx = fixture();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let inp = request_input(
        request(
            "Lena Muster - Lied.mkv",
            "mkv",
            "matroska,webm",
            true,
            false,
        ),
        None,
    );
    let first = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    let (files, sent) = (fx.files(), em.sent());
    let second = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(first, second);
    assert_eq!(fx.files(), files);
    assert_eq!(em.sent(), sent);
}

#[tokio::test]
async fn request_emit_failure_resumes() {
    let fx = fixture();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    em.fail_after(0);
    let inp = request_input(
        request(
            "Lena Muster - Lied.mkv",
            "mkv",
            "matroska,webm",
            true,
            false,
        ),
        None,
    );
    assert!(place(&inp, &fx.env, &NoRemux, &em).await.is_err());
    assert!(fx.exists("library/jkl/Lena Muster/Lied.mkv"));
    em.clear_failure();
    placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed"]);
    // A different event for the same video is a conflict, nothing moves.
    let mut other = inp.clone();
    other.event_id = Ulid::try_from("01JD7X0000000000000000003N").unwrap();
    assert!(matches!(
        place(&other, &fx.env, &NoRemux, &em).await,
        Err(LibraryError::Conflict { .. })
    ));
}

#[tokio::test]
async fn request_with_missing_file_fails_with_sort_failed() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let inp = request_input(
        request(
            "Lena Muster - Lied.mkv",
            "mkv",
            "matroska,webm",
            true,
            false,
        ),
        None,
    );
    assert_eq!(
        place(&inp, &fx.env, &NoRemux, &em).await.unwrap(),
        PlaceOutcome::Failed
    );
    assert_eq!(types(&em), ["sort.failed"]);
}

#[tokio::test]
async fn retry_of_request_reject_places_again_from_work() {
    let fx = no_fallback();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let r = request("irgendein video.mkv", "mkv", "matroska,webm", false, false);
    rejected(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    assert!(!fx.exists(&format!("work/{VID}/original.mkv")));

    let mut fx = fx;
    fx.env.config = Arc::new(SorterConfig::default());
    let cmd = cmd_id(RETRY1);
    let source = match retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap() {
        retry::RetryPrepared::Place(s) => s,
        other => panic!("{other:?}"),
    };
    assert!(matches!(*source, PlaceSource::Request(_)));
    assert!(fx.exists(&format!("work/{VID}/original.mkv")));
    assert!(!fx.exists(&format!("rejected/{VID}/original.mkv")));
    assert!(fx.exists(&format!("staging/{VID}/sort.{RETRY1}.rejected.json")));
    let inp = PlaceInput {
        event_id: cmd,
        source: *source,
        replaced: None,
    };
    let path = placed(place(&inp, &fx.env, &NoRemux, &em).await.unwrap());
    assert_eq!(path, "library/_Unsortiert/irgendein video.mkv");
    assert_eq!(types(&em), ["video.rejected", "sort.unorganized"]);
    assert_eq!(
        fx.files(),
        [path, format!("staging/{VID}/sort.{RETRY1}.rejected.json")]
    );
}

#[tokio::test]
async fn retry_after_crash_between_archiving_and_planning_for_request() {
    let fx = no_fallback();
    fx.put_work("mkv");
    let em = MemoryEmitter::new();
    let r = request("irgendein video.mkv", "mkv", "matroska,webm", false, false);
    rejected(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    );
    let cmd = cmd_id(RETRY1);
    // First delivery stops after `prepare_retry`; the redelivery continues with the archive.
    retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap();
    assert!(!fx.exists(&format!("staging/{VID}/sort.json")));
    let again = retry::prepare_retry(&cmd, &vid(VID), &fx.env.storage).unwrap();
    assert!(matches!(
        again,
        retry::RetryPrepared::Place(s) if matches!(*s, PlaceSource::Request(_))
    ));
}

// ---- Kodierte Fassung einsetzen (7.6, ab v0.7) -----------------------------------------

pub(crate) const REENC: &str = "01JD7X0000000000000000004H";
const REENC2: &str = "01JD7X0000000000000000006C";

/// Library file placed from `work/` (container `matroska,webm`, content `original`).
pub(crate) async fn placed_original(fx: &Fx, name: &str, ext: &str) -> String {
    fx.put_work(ext);
    let em = MemoryEmitter::new();
    let r = request(name, ext, "matroska,webm", false, false);
    placed(
        place(&request_input(r, None), &fx.env, &NoRemux, &em)
            .await
            .unwrap(),
    )
}

/// `verify.completed` of a re-encode: result `staging/<VID>/out.<ext>` with content `encoded`.
pub(crate) fn reenc_verify(fx: &Fx, ext: &str, source: &str) -> VerifyCompletedV1 {
    fx.put(&format!("staging/{VID}/out.{ext}"), "encoded");
    let mut v = verify("Lena Muster - Lied.mkv", None, ext, false);
    v.source_sha256 =
        Some(vp_common::generated::Sha256::try_from(sha_of(source).as_str()).unwrap());
    v
}

fn reencoded(em: &MemoryEmitter) -> Vec<vp_common::generated::LibraryReencodedV1> {
    em.sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::Reencoded(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn marker_of(fx: &Fx) -> SortMarker {
    SortMarker::load(&fx.root.join(format!("staging/{VID}")))
        .unwrap()
        .unwrap()
}

pub(crate) async fn reenc(
    fx: &Fx,
    id: &str,
    v: &VerifyCompletedV1,
    em: &MemoryEmitter,
) -> Result<ReencodeOutcome, LibraryError> {
    apply_reencode(&cmd_id(id), v, &fx.env, em).await
}

#[tokio::test]
async fn reencode_replaces_mkv_with_mp4_and_trashes_old_file() {
    let fx = fixture();
    let old = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    assert_eq!(old, "library/jkl/Lena Muster/Lied.mkv");
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    let new = "library/jkl/Lena Muster/Lied.mp4";
    assert_eq!(out, ReencodeOutcome::Applied { path: new.into() });
    assert_eq!(fx.read(new), "encoded");
    assert_eq!(
        fx.files(),
        [new.to_string(), format!("trash/{VID}/original/Lied.mkv")]
    );
    assert_eq!(types(&em), ["trash.added", "library.reencoded"]);
    let sent = em.sent();
    let SortEvent::TrashAdded(t) = &sent[0].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::Original);
    assert_eq!(t.original_path.as_str(), old);
    let r = &reencoded(&em)[0];
    assert_eq!(r.previous_path.as_str(), old);
    assert_eq!(r.path.as_ref().unwrap().as_str(), new);
    assert_eq!(r.size_before, Some("original".len() as u64));
    assert_eq!(r.size_after, Some("encoded".len() as u64));
    assert_eq!(r.sha256.as_ref(), Some(&v.sha256));
    assert_eq!(r.source_sha256, v.source_sha256);
    assert!(sent.iter().all(|e| e.causation_id == cmd_id(REENC)));
    assert_valid(&sent);
    // Marker follows the new file.
    let m = marker_of(&fx);
    assert_eq!(m.target, new);
    assert_eq!(m.sha256.as_deref(), Some(v.sha256.as_str()));
    assert_eq!(m.placed.unwrap().size_bytes, "encoded".len() as u64);
    assert_eq!(m.reencodes.len(), 1);
    let cur = library_index::current(&m).unwrap();
    assert_eq!(cur.path, new);
    assert_eq!(
        library_index::by_artist(&fx.env.storage, "Lena Muster").unwrap()[0].path,
        new
    );
}

#[tokio::test]
async fn reencode_of_mp4_keeps_path() {
    let fx = fixture();
    let old = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let em = MemoryEmitter::new();
    let v = reenc_verify(&fx, "mp4", "original");
    reenc(&fx, REENC, &v, &em).await.unwrap();
    let new = "library/jkl/Lena Muster/Lied.mp4";
    assert_ne!(old, new);
    // Second re-encode of the now-.mp4 library file: same path, old version in the trash.
    fx.put(&format!("staging/{VID}/out.mp4"), "second");
    let mut v2 = verify("Lena Muster - Lied.mkv", None, "mp4", false);
    v2.source_sha256 = Some(v.sha256.clone());
    let em2 = MemoryEmitter::new();
    let out = reenc(&fx, REENC2, &v2, &em2).await.unwrap();
    assert_eq!(out, ReencodeOutcome::Applied { path: new.into() });
    assert_eq!(fx.read(new), "second");
    assert!(fx.exists(&format!("trash/{VID}/original/Lied.mp4")));
    assert_eq!(
        fx.read(&format!("trash/{VID}/original/Lied.mp4")),
        "encoded"
    );
    assert_eq!(marker_of(&fx).reencodes.len(), 2);
    assert_valid(&em2.sent());
}

#[tokio::test]
async fn reencode_avoids_foreign_file_with_target_name() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    fx.put("library/jkl/Lena Muster/Lied.mp4", "foreign");
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    assert_eq!(
        out,
        ReencodeOutcome::Applied {
            path: "library/jkl/Lena Muster/Lied (2).mp4".into()
        }
    );
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "foreign");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied (2).mp4"), "encoded");
}

#[tokio::test]
async fn reencode_moves_sidecar_files_next_to_the_result() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let v = reenc_verify(&fx, "mp4", "original");
    fx.put(&format!("staging/{VID}/out.s2.mks"), "subs");
    fx.put(&format!("staging/{VID}/out.mp4.part"), "partial");
    let em = MemoryEmitter::new();
    reenc(&fx, REENC, &v, &em).await.unwrap();
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.s2.mks"), "subs");
    assert!(fx.exists(&format!("staging/{VID}/out.mp4.part")));
    assert!(!fx.exists(&format!("staging/{VID}/out.s2.mks")));
}

#[tokio::test]
async fn reencode_follows_a_relocation_during_encoding() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let em = MemoryEmitter::new();
    move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Lena Muster"),
            title: Some("Neuer Titel"),
            reason: LibraryMovedV1Reason::SortAssign,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    let new = "library/jkl/Lena Muster/Neuer Titel.mp4";
    assert_eq!(out, ReencodeOutcome::Applied { path: new.into() });
    let r = &reencoded(&em)[0];
    assert_eq!(
        r.previous_path.as_str(),
        "library/jkl/Lena Muster/Neuer Titel.mkv"
    );
    // A later rename starts from the new file.
    let em2 = MemoryEmitter::new();
    let out = move_video(
        &cmd_id(REENC2),
        &vid(VID),
        &MoveRequest {
            artist: Some("Lena Muster"),
            title: Some("Anderer Titel"),
            reason: LibraryMovedV1Reason::SortAssign,
            strict: false,
        },
        &fx.env,
        &em2,
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        MoveOutcome::Moved {
            path: "library/jkl/Lena Muster/Anderer Titel.mp4".into()
        }
    );
    assert_eq!(
        fx.read("library/jkl/Lena Muster/Anderer Titel.mp4"),
        "encoded"
    );
}

#[tokio::test]
async fn reencode_of_unorganized_video_updates_index_and_assign_follows() {
    let fx = fixture();
    placed_original(&fx, "irgendein video.mkv", "mkv").await;
    assert_eq!(
        super::unorganized::unorganized(&fx.env.storage)
            .unwrap()
            .len(),
        1
    );
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    let new = "library/_Unsortiert/irgendein video.mp4";
    assert_eq!(out, ReencodeOutcome::Applied { path: new.into() });
    assert_eq!(
        super::unorganized::unorganized(&fx.env.storage).unwrap()[0].path,
        new
    );
    let em2 = MemoryEmitter::new();
    let path = assigned(
        assign(&cmd_id(REENC2), &cmd("Lena Muster", None), &fx.env, &em2)
            .await
            .unwrap(),
    );
    assert_eq!(fx.read(&path), "encoded");
    assert!(path.ends_with(".mp4"));
}

async fn discarded(fx: &Fx, v: &VerifyCompletedV1) -> (MemoryEmitter, LibraryReencodedV1Reason) {
    let em = MemoryEmitter::new();
    let ReencodeOutcome::Discarded { reason } = reenc(fx, REENC, v, &em).await.unwrap() else {
        panic!("discard expected")
    };
    assert_eq!(types(&em), ["trash.added", "library.reencoded"]);
    let r = &reencoded(&em)[0];
    assert_eq!(r.reason, Some(reason));
    assert_eq!(r.outcome, LibraryReencodedV1Outcome::Discarded);
    assert_valid(&em.sent());
    let SortEvent::TrashAdded(t) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(t.kind, TrashKind::Reject);
    assert_eq!(t.path.as_str(), format!("trash/{VID}/reject/out.mp4"));
    assert!(!fx.exists(&format!("staging/{VID}/out.mp4")));
    (em, reason)
}

use vp_common::generated::{LibraryReencodedV1Outcome, LibraryReencodedV1Reason};

#[tokio::test]
async fn reencode_discarded_when_video_was_replaced() {
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    // Another video replaces the file: trash entry of kind `replaced` for this video.
    let mut r2 = request("Lena Muster - Neu.mkv", "mkv", "matroska,webm", true, true);
    r2.video_id = vid(OLD);
    fx.put(&format!("work/{OLD}/original.mkv"), "x");
    r2.path = format!("work/{OLD}/original.mkv")
        .as_str()
        .try_into()
        .unwrap();
    r2.replaces_video_id = Some(vid(VID));
    let inp = PlaceInput {
        event_id: cmd_id(REENC2),
        source: PlaceSource::Request(Box::new(r2)),
        replaced: Some(ReplacedFile {
            video_id: vid(VID),
            path: path.clone(),
        }),
    };
    place(&inp, &fx.env, &NoRemux, &MemoryEmitter::new())
        .await
        .unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    let (_, reason) = discarded(&fx, &v).await;
    assert_eq!(reason, LibraryReencodedV1Reason::VideoReplaced);
}

#[tokio::test]
async fn reencode_discarded_when_video_is_trashed_or_missing_or_changed() {
    // Trashed: file moved to trash with an index entry of another kind.
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let to = format!("trash/{VID}/discarded_duplicate/Lied.mkv");
    fx.put(&to, "original");
    fs::remove_file(fx.root.join(&path)).unwrap();
    crate::trash::TrashIndex::new(&fx.env.storage)
        .create_if_absent(&crate::trash::TrashEntry {
            trash_id: new_ulid(),
            video_id: VID.into(),
            kind: TrashKind::DiscardedDuplicate,
            path: to,
            original_path: path,
            size_bytes: 8,
            added_at: 0,
            added_event_id: new_ulid(),
            added_emitted: true,
            command_id: None,
            state: crate::trash::TrashState::InTrash,
        })
        .unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    assert_eq!(
        discarded(&fx, &v).await.1,
        LibraryReencodedV1Reason::VideoTrashed
    );

    // Missing without an index entry.
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    fs::remove_file(fx.root.join(&path)).unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    assert_eq!(
        discarded(&fx, &v).await.1,
        LibraryReencodedV1Reason::SourceMissing
    );

    // Changed content (new size, so the stored hash no longer applies).
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    fs::write(fx.root.join(&path), "changed content").unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    let (em, reason) = discarded(&fx, &v).await;
    assert_eq!(reason, LibraryReencodedV1Reason::SourceChanged);
    assert_eq!(fx.read(&path), "changed content");
    assert_eq!(reencoded(&em)[0].previous_path.as_str(), path);

    // Marker hash differs from `source_sha256` although the file is untouched.
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let v = reenc_verify(&fx, "mp4", "something else");
    assert_eq!(
        discarded(&fx, &v).await.1,
        LibraryReencodedV1Reason::SourceChanged
    );
    assert_eq!(fx.read(&path), "original");
}

#[tokio::test]
async fn reencode_after_touch_hashes_the_file_and_applies() {
    let fx = fixture();
    let path = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let f = fs::File::options()
        .write(true)
        .open(fx.root.join(&path))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    assert!(matches!(
        reenc(&fx, REENC, &v, &em).await.unwrap(),
        ReencodeOutcome::Applied { .. }
    ));
}

#[tokio::test]
async fn reencode_of_v06_marker_without_placed_hashes_the_file() {
    let fx = fixture();
    let path = lib_file(&fx, VID, "Lena Muster", "Lied", "original");
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    assert_eq!(out, ReencodeOutcome::Applied { path });
}

#[tokio::test]
async fn reencode_without_result_or_marker_does_nothing() {
    let fx = fixture();
    let em = MemoryEmitter::new();
    let v = verify("x.mkv", None, "mp4", false);
    let mut v = v;
    v.source_sha256 = Some(vp_common::generated::Sha256::try_from(sha_of("a").as_str()).unwrap());
    assert_eq!(
        reenc(&fx, REENC, &v, &em).await.unwrap(),
        ReencodeOutcome::NoMarker
    );
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    assert_eq!(
        reenc(&fx, REENC, &v, &em).await.unwrap(),
        ReencodeOutcome::ResultMissing
    );
    assert!(em.sent().is_empty());
}

#[tokio::test]
async fn reencode_duplicate_delivery_sends_and_moves_nothing_twice() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    let first = reenc(&fx, REENC, &v, &em).await.unwrap();
    let files = fx.files();
    let again = reenc(&fx, REENC, &v, &em).await.unwrap();
    assert_eq!(first, again);
    assert_eq!(fx.files(), files);
    assert_eq!(types(&em), ["trash.added", "library.reencoded"]);
    // Re-delivery to a second emitter yields the same IDs.
    let em2 = MemoryEmitter::new();
    reenc(&fx, REENC, &v, &em2).await.unwrap();
    assert!(em2.sent().is_empty());
}

#[tokio::test]
async fn reencode_resumes_after_emit_failure_with_same_ids() {
    for n in 0..2 {
        let fx = fixture();
        placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
        let v = reenc_verify(&fx, "mp4", "original");
        let em = MemoryEmitter::new();
        em.fail_after(n);
        reenc(&fx, REENC, &v, &em).await.unwrap_err();
        em.clear_failure();
        reenc(&fx, REENC, &v, &em).await.unwrap();
        assert_eq!(types(&em), ["trash.added", "library.reencoded"], "{n}");
        assert_eq!(
            fx.files(),
            [
                "library/jkl/Lena Muster/Lied.mp4".to_string(),
                format!("trash/{VID}/original/Lied.mkv")
            ]
        );
    }
}

#[tokio::test]
async fn reencode_resumes_after_crash_between_the_two_renames() {
    let fx = fixture();
    let old = placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let v = reenc_verify(&fx, "mp4", "original");
    // First delivery: plan saved, old file trashed, then the process dies (marker still
    // `Planned`; neither the new file placed nor an event sent).
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = marker_of(&fx);
    let planned = {
        let (env, marker, verify) = (fx.env.clone(), m.clone(), v.clone());
        tokio::task::spawn_blocking(move || reencode::plan(&env, &marker, REENC, &verify))
            .await
            .unwrap()
            .unwrap()
    };
    m.reencodes.push(planned);
    m.save(&dir).unwrap();
    let mut old_trash = m.reencodes[0].old_trash.clone();
    trash(&fx.env.storage, TrashKind::Original, old_trash.as_mut()).unwrap();
    assert!(!fx.exists(&old));
    assert!(fx.exists(&format!("staging/{VID}/out.mp4")));

    let em = MemoryEmitter::new();
    let out = reenc(&fx, REENC, &v, &em).await.unwrap();
    assert_eq!(
        out,
        ReencodeOutcome::Applied {
            path: "library/jkl/Lena Muster/Lied.mp4".into()
        }
    );
    assert_eq!(
        fx.files(),
        [
            "library/jkl/Lena Muster/Lied.mp4".to_string(),
            format!("trash/{VID}/original/Lied.mkv")
        ]
    );
    assert_eq!(types(&em), ["trash.added", "library.reencoded"]);
}

#[tokio::test]
async fn relocation_finishes_an_unfinished_swap_first() {
    let fx = fixture();
    placed_original(&fx, "Lena Muster - Lied.mkv", "mkv").await;
    let v = reenc_verify(&fx, "mp4", "original");
    let em = MemoryEmitter::new();
    // Emit failure after the swap leaves the plan unfinished (stage `Placed`).
    em.fail_after(0);
    reenc(&fx, REENC, &v, &em).await.unwrap_err();
    em.clear_failure();
    assert!(library_index::pending_reencode(&marker_of(&fx)));
    let out = move_video(
        &cause(),
        &vid(VID),
        &MoveRequest {
            artist: Some("Lena Muster"),
            title: Some("Umbenannt"),
            reason: LibraryMovedV1Reason::SortAssign,
            strict: false,
        },
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        MoveOutcome::Moved {
            path: "library/jkl/Lena Muster/Umbenannt.mp4".into()
        }
    );
    assert_eq!(
        types(&em),
        ["trash.added", "library.reencoded", "library.moved"]
    );
    assert_eq!(fx.read("library/jkl/Lena Muster/Umbenannt.mp4"), "encoded");
}

// ---- `sort.assign` mit `strict_name` (#396) ----------------------------------------------

fn strict_cmd(artist: &str, title: Option<&str>) -> SortAssignV1 {
    let mut v = serde_json::to_value(cmd(artist, title)).unwrap();
    v["strict_name"] = true.into();
    serde_json::from_value(v).unwrap()
}

fn failed_codes(em: &MemoryEmitter) -> Vec<String> {
    em.sent()
        .iter()
        .filter_map(|e| match &e.event {
            SortEvent::Failed(f) => Some(f.error.to_string()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn strict_assign_invalid_name_rejects() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let before = em.sent().len();
    let files = fx.files();
    let out = assign(
        &cmd_id(CMD),
        &strict_cmd("Lena Muster", Some("a/b")),
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(failed_codes(&em), ["invalid_name"]);
    assert_eq!(fx.files(), files);
    assert!(marker_of(&fx).assign.is_none());
    assert_valid(&em.sent()[before..]);
    // Redelivery republishes the rejection under the same event ID.
    assign(
        &cmd_id(CMD),
        &strict_cmd("Lena Muster", Some("a/b")),
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    let ids: Vec<_> = em
        .sent()
        .iter()
        .filter(|e| matches!(e.event, SortEvent::Failed(_)))
        .map(|e| e.id.to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0], ids[1]);
}

#[tokio::test]
async fn strict_assign_target_exists_rejects_without_suffix() {
    let fx = fixture();
    fx.put("library/jkl/Lena Muster/Lied.mp4", "existing");
    let em = unsorted(&fx, "Lied.mkv").await;
    let files = fx.files();
    let out = assign(&cmd_id(CMD), &strict_cmd("Lena Muster", None), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(failed_codes(&em), ["target_exists"]);
    assert_eq!(fx.files(), files);
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "existing");
    // Case variant counts as taken as well.
    fx.put("library/jkl/Lena Muster/Anders.mp4", "x");
    let em2 = MemoryEmitter::new();
    let out = assign(
        &cmd_id(CMD2),
        &strict_cmd("Lena Muster", Some("anders")),
        &fx.env,
        &em2,
    )
    .await
    .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(failed_codes(&em2), ["target_exists"]);
}

#[tokio::test]
async fn strict_assign_succeeds_with_exact_name() {
    let fx = fixture();
    let em = unsorted(&fx, "Lied.mkv").await;
    let path = assigned(
        assign(
            &cmd_id(CMD),
            &strict_cmd("Lena Muster", Some("Exakt")),
            &fx.env,
            &em,
        )
        .await
        .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Exakt.mp4");
    assert_eq!(fx.read(&path), "encoded");
    assert!(marker_of(&fx).assign.unwrap().strict);
}

#[tokio::test]
async fn strict_assign_of_library_file_target_exists() {
    let fx = rel_fixture();
    let from = lib_file(&fx, VID, "Abba", "Lied", "a1");
    fx.put("library/wxyz/Zappa/Lied.mp4", "z");
    let em = MemoryEmitter::new();
    let out = assign(&cmd_id(CMD), &strict_cmd("Zappa", None), &fx.env, &em)
        .await
        .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(failed_codes(&em), ["target_exists"]);
    assert_eq!(fx.read(&from), "a1");
    assert!(marker_of(&fx).moves.is_empty());
    let out = assign(
        &cmd_id(CMD2),
        &strict_cmd("Zappa", Some("a\u{0}b")),
        &fx.env,
        &em,
    )
    .await
    .unwrap();
    assert_eq!(out, AssignOutcome::Rejected);
    assert_eq!(failed_codes(&em), ["target_exists", "invalid_name"]);
    // Without strict_name the collision still gets a suffix.
    let path = assigned(
        assign(
            &cmd_id("01JD7X0000000000000000004C"),
            &cmd("Zappa", None),
            &fx.env,
            &em,
        )
        .await
        .unwrap(),
    );
    assert_eq!(path, "library/wxyz/Zappa/Lied (2).mp4");
}

#[tokio::test]
async fn assign_without_strict_still_suffixes() {
    let fx = fixture();
    fx.put("library/jkl/Lena Muster/a b.mp4", "existing");
    let em = unsorted(&fx, "Lied.mkv").await;
    let path = assigned(
        assign(&cmd_id(CMD), &cmd("Lena Muster", Some("a:b")), &fx.env, &em)
            .await
            .unwrap(),
    );
    // Sanitized (forbidden char replaced), not rejected.
    assert!(path.starts_with("library/jkl/Lena Muster/a"));
    assert!(failed_codes(&em).is_empty());
}
