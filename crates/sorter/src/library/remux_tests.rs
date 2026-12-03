//! `place` with the lossless remux (design doc 7.5), tools mocked.

use std::sync::Arc;

use serde_json::json;
use vp_common::generated::{SortRequestedV1, TrashKind};

use super::tests::{
    Fx, OLD, VID, assert_valid, fixture, marker_of, no_fallback, placed, rejected, request,
    request_input, sha_of, types,
};
use super::*;
use crate::remux::RemuxSpec;
use crate::remux::testing::{MockRemuxTools, Mode};

const MP4: &str = "mov,mp4,m4a,3gp,3g2,mj2";

/// Remux enabled (the shared fixtures switch it off).
fn remux_on(mut fx: Fx) -> Fx {
    fx.env.config = Arc::new(SorterConfig {
        remux_to_mp4: true,
        ..(*fx.env.config).clone()
    });
    fx
}

/// Request for `work/<VID>/original.<ext>` with a probe that allows the remux (H.264/AAC).
fn req(name: &str, ext: &str, container: &str, sha256: bool, replaces: bool) -> SortRequestedV1 {
    let mut r = request(name, ext, container, sha256, replaces);
    r.source_probe.video_codec = "h264".try_into().unwrap();
    r.source_probe.audio_streams = serde_json::from_value(json!([{"codec": "aac"}])).unwrap();
    r.source_probe.subtitle_streams = vec![];
    r.source_probe.cover_art = None;
    r.source_probe.extra_video_streams = None;
    r.source_probe.attachment_count = None;
    r
}

fn mkv(fx: &Fx) -> SortRequestedV1 {
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    req(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        false,
        false,
    )
}

fn completed(em: &MemoryEmitter) -> vp_common::generated::SortCompletedV1 {
    em.sent()
        .iter()
        .find_map(|e| match &e.event {
            SortEvent::Completed(c) => Some(c.clone()),
            _ => None,
        })
        .expect("sort.completed was sent")
}

fn warning_codes(c: &vp_common::generated::SortCompletedV1) -> Vec<String> {
    c.warnings.iter().map(|w| w.code.to_string()).collect()
}

#[tokio::test]
async fn remux_places_the_mp4_and_trashes_the_original() {
    let fx = remux_on(fixture());
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let out = place(&request_input(r, None), &fx.env, &tools, &em)
        .await
        .unwrap();
    let path = placed(out);
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(fx.read(&path), "remuxed");
    let trash = format!("trash/{VID}/original/original.mkv");
    assert_eq!(fx.read(&trash), "original");
    // Nothing else is left: no `.part`, nothing in work/.
    assert_eq!(fx.files(), [path.clone(), trash.clone()]);

    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    let c = completed(&em);
    assert_eq!(c.remuxed, Some(true));
    assert_eq!(c.sha256.as_ref().unwrap().as_str(), sha_of("remuxed"));
    assert_eq!(c.result.as_ref().unwrap().container.as_str(), MP4);
    assert!(c.warnings.is_empty());
    let SortEvent::TrashAdded(t) = &em.sent()[1].event else {
        panic!()
    };
    assert_eq!(
        (t.kind, t.path.as_str()),
        (TrashKind::Original, trash.as_str())
    );
    assert_valid(&em.sent());

    let m = marker_of(&fx);
    assert!(matches!(m.remux, Some(RemuxState::Done { .. })));
    assert_eq!(m.sha256.as_deref(), Some(sha_of("remuxed").as_str()));
    assert_eq!(m.placed.unwrap().size_bytes, "remuxed".len() as u64);
}

#[tokio::test]
async fn remux_passes_hvc1_and_mov_text_to_the_tools() {
    let fx = remux_on(fixture());
    let mut r = mkv(&fx);
    r.source_probe.video_codec = "hevc".try_into().unwrap();
    r.source_probe.subtitle_streams =
        serde_json::from_value(json!([{"codec": "subrip", "kind": "text"}])).unwrap();
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    place(&request_input(r, None), &fx.env, &tools, &em)
        .await
        .unwrap();
    assert_eq!(
        *tools.specs.lock().unwrap(),
        [RemuxSpec {
            hvc1: true,
            subtitles_to_mov_text: true
        }]
    );
}

#[tokio::test]
async fn unsupported_streams_keep_the_container_with_a_warning() {
    let fx = remux_on(fixture());
    let mut r = mkv(&fx);
    r.source_probe.subtitle_streams =
        serde_json::from_value(json!([{"codec": "ass", "kind": "text"}])).unwrap();
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let path = placed(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
    assert_eq!(fx.files(), [path]);
    assert_eq!(tools.remuxes(), 0);
    assert_eq!(types(&em), ["sort.completed"]);
    let c = completed(&em);
    assert_eq!(c.remuxed, Some(false));
    assert_eq!(warning_codes(&c), ["REMUX_SKIPPED"]);
    assert_eq!(c.warnings[0].message.as_str(), "Untertitel ass");
    assert_eq!(c.sha256.as_ref().unwrap().as_str(), sha_of("original"));
    assert_valid(&em.sent());
}

#[tokio::test]
async fn mp4_sources_are_placed_without_remux() {
    let fx = remux_on(fixture());
    fx.put(&format!("work/{VID}/original.m4v"), "original");
    let r = req("Lena Muster - Lied.m4v", "m4v", MP4, true, false);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let path = placed(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(tools.remuxes(), 0);
    let c = completed(&em);
    assert_eq!((c.remuxed, c.warnings.len()), (Some(false), 0));
}

#[tokio::test]
async fn disabled_remux_keeps_the_original_without_warning() {
    let fx = fixture(); // remux_to_mp4 is off in the shared fixtures
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let path = placed(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
    assert_eq!(tools.remuxes(), 0);
    let c = completed(&em);
    assert_eq!((c.remuxed, c.warnings.len()), (Some(false), 0));
}

#[tokio::test]
async fn failed_remux_places_the_original_with_remux_failed() {
    for failing_packet_check in [false, true] {
        let fx = remux_on(fixture());
        let r = mkv(&fx);
        let tools = MockRemuxTools::for_source(&r.source_probe);
        if failing_packet_check {
            tools.set_packet(Mode::Fail("bad packet".into()));
        } else {
            tools.set_remux(Mode::Fail("muxer error".into()));
        }
        let em = MemoryEmitter::new();
        let path = placed(
            place(&request_input(r, None), &fx.env, &tools, &em)
                .await
                .unwrap(),
        );
        assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
        // The failed `.part` is gone, the original sits in the library, nothing is trashed.
        assert_eq!(fx.files(), [path]);
        assert_eq!(types(&em), ["sort.completed"]);
        let c = completed(&em);
        assert_eq!(c.remuxed, Some(false));
        assert_eq!(warning_codes(&c), ["REMUX_FAILED"]);
        assert!(c.warnings[0].message.contains(if failing_packet_check {
            "bad packet"
        } else {
            "muxer error"
        }));
        assert_eq!(c.sha256.as_ref().unwrap().as_str(), sha_of("original"));
        assert_valid(&em.sent());
    }
}

#[tokio::test]
async fn failed_remux_with_known_sha256_reuses_it() {
    let fx = remux_on(fixture());
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let r = req(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        true,
        false,
    );
    let known = r.sha256.as_ref().unwrap().to_string();
    let tools = MockRemuxTools::for_source(&r.source_probe);
    tools.set_remux(Mode::Fail("x".into()));
    let em = MemoryEmitter::new();
    placed(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(completed(&em).sha256.unwrap().as_str(), known);
}

#[tokio::test]
async fn failed_remux_falls_back_to_the_original_extension_next_to_a_taken_mp4() {
    let fx = remux_on(fixture());
    fx.put("library/jkl/Lena Muster/Lied.mp4", "someone else");
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    tools.set_remux(Mode::Fail("x".into()));
    let path = placed(
        place(
            &request_input(r, None),
            &fx.env,
            &tools,
            &MemoryEmitter::new(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mkv");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "someone else");
}

#[tokio::test]
async fn successful_remux_next_to_a_taken_mp4_gets_a_suffix() {
    let fx = remux_on(fixture());
    fx.put("library/jkl/Lena Muster/Lied.mp4", "someone else");
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let path = placed(
        place(
            &request_input(r, None),
            &fx.env,
            &tools,
            &MemoryEmitter::new(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(path, "library/jkl/Lena Muster/Lied (2).mp4");
    assert_eq!(fx.read("library/jkl/Lena Muster/Lied.mp4"), "someone else");
}

#[tokio::test]
async fn unavailable_tools_redeliver_and_move_nothing() {
    let fx = remux_on(fixture());
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    tools.set_remux(Mode::Unavailable);
    let em = MemoryEmitter::new();
    let inp = request_input(r, None);
    let err = place(&inp, &fx.env, &tools, &em).await.unwrap_err();
    assert!(matches!(err, LibraryError::Tool(_)), "{err:?}");
    assert_eq!(fx.files(), [format!("work/{VID}/original.mkv")]);
    assert!(em.sent().is_empty());
    assert!(matches!(
        marker_of(&fx).remux,
        Some(RemuxState::Planned { .. })
    ));

    // The tools are back: the redelivery remuxes.
    tools.set_remux(Mode::Ok);
    let path = placed(place(&inp, &fx.env, &tools, &em).await.unwrap());
    assert_eq!(path, "library/jkl/Lena Muster/Lied.mp4");
    assert_eq!(completed(&em).remuxed, Some(true));
}

#[tokio::test]
async fn repeated_delivery_remuxes_once_and_resends_with_the_same_ids() {
    let fx = remux_on(fixture());
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let inp = request_input(r, None);
    // The emitter fails after the file is placed: redelivery.
    em.fail_after(0);
    place(&inp, &fx.env, &tools, &em).await.unwrap_err();
    em.clear_failure();
    let path = placed(place(&inp, &fx.env, &tools, &em).await.unwrap());
    assert_eq!(tools.remuxes(), 1);
    assert_eq!(types(&em), ["sort.completed", "trash.added"]);
    let first = em.sent();
    // A complete repeat sends nothing new and changes nothing.
    place(&inp, &fx.env, &tools, &em).await.unwrap();
    assert_eq!(em.sent(), first);
    assert_eq!(tools.remuxes(), 1);
    assert_eq!(fx.read(&path), "remuxed");
}

#[tokio::test]
async fn crash_during_remux_leaves_a_part_in_staging_and_the_retry_replaces_it() {
    let fx = remux_on(fixture());
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let inp = request_input(r, None);
    tools.set_remux(Mode::Unavailable);
    place(&inp, &fx.env, &tools, &em).await.unwrap_err();
    // What an aborted ffmpeg leaves behind: a `.part` in staging, never in the library.
    let part = format!("staging/{VID}/remux.mp4.part");
    fx.put(&part, "stale half-written output");
    assert!(!fx.exists("library"));

    tools.set_remux(Mode::Ok);
    let path = placed(place(&inp, &fx.env, &tools, &em).await.unwrap());
    assert_eq!(fx.read(&path), "remuxed");
    assert!(!fx.exists(&part));
    assert_valid(&em.sent());
}

#[tokio::test]
async fn crash_after_the_rename_into_the_library_does_not_remux_again() {
    let fx = remux_on(fixture());
    let r = mkv(&fx);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let inp = request_input(r, None);
    let path = placed(place(&inp, &fx.env, &tools, &em).await.unwrap());
    let sent = em.sent();
    // Rewind the marker to just after the remux: the `.part` is already in the library.
    let dir = fx.root.join(format!("staging/{VID}"));
    let mut m = marker_of(&fx);
    m.stage = Stage::Remuxed;
    m.placed = None;
    m.emitted = 0;
    m.save(&dir).unwrap();

    let em2 = MemoryEmitter::new();
    assert_eq!(
        placed(place(&inp, &fx.env, &tools, &em2).await.unwrap()),
        path
    );
    assert_eq!(tools.remuxes(), 1);
    assert_eq!(em2.sent(), sent);
    assert_eq!(fx.read(&path), "remuxed");
}

#[tokio::test]
async fn sort_reject_is_not_remuxed() {
    let fx = remux_on(no_fallback());
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let r = req("irgendein video.mkv", "mkv", "matroska,webm", false, false);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let path = rejected(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, format!("rejected/{VID}/original.mkv"));
    assert_eq!(fx.read(&path), "original");
    assert_eq!(tools.remuxes(), 0);
    assert_eq!(types(&em), ["video.rejected"]);
}

#[tokio::test]
async fn unorganized_videos_are_remuxed_too() {
    let fx = remux_on(fixture());
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let r = req("irgendein video.mkv", "mkv", "matroska,webm", false, false);
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let path = placed(
        place(&request_input(r, None), &fx.env, &tools, &em)
            .await
            .unwrap(),
    );
    assert_eq!(path, "library/_Unsortiert/irgendein video.mp4");
    assert_eq!(types(&em), ["sort.unorganized", "trash.added"]);
    let SortEvent::Unorganized(u) = &em.sent()[0].event else {
        panic!()
    };
    assert_eq!(u.remuxed, Some(true));
    assert_eq!(u.sha256.as_ref().unwrap().as_str(), sha_of("remuxed"));
    assert_valid(&em.sent());
}

#[tokio::test]
async fn replaced_video_and_remuxed_original_both_go_to_the_trash() {
    let fx = remux_on(fixture());
    fx.put("library/jkl/Lena Muster/Alt.mp4", "old");
    fx.put(&format!("work/{VID}/original.mkv"), "original");
    let r = req(
        "Lena Muster - Lied.mkv",
        "mkv",
        "matroska,webm",
        false,
        true,
    );
    let tools = MockRemuxTools::for_source(&r.source_probe);
    let em = MemoryEmitter::new();
    let inp = request_input(r, Some("library/jkl/Lena Muster/Alt.mp4"));
    let path = placed(place(&inp, &fx.env, &tools, &em).await.unwrap());
    assert_eq!(types(&em), ["sort.completed", "trash.added", "trash.added"]);
    let mut files = vec![
        path,
        format!("trash/{VID}/original/original.mkv"),
        format!("trash/{OLD}/replaced/Alt.mp4"),
    ];
    files.sort();
    assert_eq!(fx.files(), files);
    assert_valid(&em.sent());
}
