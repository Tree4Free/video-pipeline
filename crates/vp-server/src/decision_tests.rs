//! Duplicate decisions on catalog rows and files (no ffmpeg needed).

use vp_analyzer::decisions::Decision;
use vp_catalog::duplicates::{self, DuplicateStatus, NewDuplicate};
use vp_catalog::jobs::{self, JobKind};
use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
use vp_core::VideoId;
use vp_core::events::MatchType;
use vp_core::paths::LogicalPath;

use crate::app::{self, App};

/// A library video and a new duplicate of it, both with files.
async fn pair(app: &App) -> (VideoId, VideoId) {
    let storage = app.storage.clone();
    app.db
        .call(move |c| {
            let add = |name: &str, path: &str, status: VideoStatus| {
                let id = videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: name.into(),
                        inbox_relpath: None,
                        path: None,
                    },
                )?;
                let p = LogicalPath::new(path).unwrap();
                let phys = storage.to_physical(&p);
                std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
                std::fs::write(phys, name).unwrap();
                videos::set_path(c, id, Some(&p))?;
                videos::set_status(c, id, status)?;
                Ok::<_, vp_catalog::DbError>(id)
            };
            let old = add("old.mp4", "library/abc/A/old.mp4", VideoStatus::Stored)?;
            let new = add("new.mp4", "duplicates/2/new.mp4", VideoStatus::Duplicate)?;
            duplicates::insert(
                c,
                &NewDuplicate {
                    video_id: new,
                    existing_id: old,
                    match_type: MatchType::Perceptual,
                    query_match_pct: 99.0,
                    target_match_pct: 98.0,
                    thresholds: serde_json::json!({}),
                },
            )?;
            Ok((old, new))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn discard_trashes_the_new_video() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    app.analyzer.resolve(new, Decision::Discard).await.unwrap();
    let (o, n, d) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, old)?,
                videos::get(c, new)?,
                duplicates::for_video(c, new)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(o.status, VideoStatus::Stored);
    assert_eq!(n.status, VideoStatus::Discarded);
    let p = n.path.unwrap();
    assert_eq!(p.as_str(), format!("trash/{new}/new.mp4"));
    assert!(app.storage.to_physical(&p).is_file());
    assert_eq!(d[0].status, DuplicateStatus::Discarded);
    // A second decision is refused.
    assert!(app.analyzer.resolve(new, Decision::KeepBoth).await.is_err());
}

#[tokio::test]
async fn replace_trashes_the_existing_video_and_sorts_the_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    assert!(
        app.analyzer
            .resolve(new, Decision::Replace { existing_id: new })
            .await
            .is_err(),
        "only an open match can be replaced"
    );
    app.analyzer
        .resolve(new, Decision::Replace { existing_id: old })
        .await
        .unwrap();
    let (o, n, d, sort) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, old)?,
                videos::get(c, new)?,
                duplicates::for_video(c, new)?,
                jobs::active_job(c, JobKind::Sort, new)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(o.status, VideoStatus::Replaced);
    assert_eq!(o.replaced_by, Some(new));
    assert_eq!(o.path.unwrap().as_str(), format!("trash/{old}/old.mp4"));
    assert_eq!(n.status, VideoStatus::Hashed);
    assert!(sort.is_some());
    assert_eq!(d[0].status, DuplicateStatus::Replaced);

    // The sorter gives the new video the file name of the old one.
    let job = app
        .db
        .call(move |c| jobs::get(c, sort.unwrap()))
        .await
        .unwrap();
    assert_eq!(
        job.payload["replaces"]["library"]["path"],
        "library/abc/A/old.mp4"
    );
}

#[tokio::test]
async fn replacing_a_video_without_a_file_releases_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    std::fs::remove_file(app.storage.root().join("library/abc/A/old.mp4")).unwrap();
    app.analyzer
        .resolve(new, Decision::Replace { existing_id: old })
        .await
        .unwrap();
    let o = app.db.call(move |c| videos::get(c, old)).await.unwrap();
    assert_eq!(o.status, VideoStatus::Replaced);
    assert_eq!(o.path, None);
}

#[tokio::test]
async fn a_library_video_can_be_moved_to_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    // Refused while the duplicate waits for a decision against it.
    assert!(app.analyzer.trash_video(old).await.is_err());
    app.analyzer.resolve(new, Decision::KeepBoth).await.unwrap();

    let path = app.analyzer.trash_video(old).await.unwrap().unwrap();
    assert_eq!(path.as_str(), format!("trash/{old}/old.mp4"));
    assert!(app.storage.to_physical(&path).is_file());
    assert!(
        !app.storage.root().join("library/abc/A/old.mp4").exists(),
        "the file was moved"
    );
    let o = app.db.call(move |c| videos::get(c, old)).await.unwrap();
    assert_eq!(o.status, VideoStatus::Discarded);
    assert_eq!(o.path, Some(path));
    // Again: nothing happens.
    assert_eq!(app.analyzer.trash_video(old).await.unwrap(), None);
}

#[tokio::test]
async fn rejected_and_pending_videos_can_be_moved_to_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    // A duplicate is discarded.
    let p = app.analyzer.trash_video(new).await.unwrap().unwrap();
    assert_eq!(p.as_str(), format!("trash/{new}/new.mp4"));

    // A rejected video: the file leaves rejected/, the reject is closed.
    let storage = app.storage.clone();
    app.db
        .call(move |c| {
            vp_catalog::files::reject_video(
                c,
                &storage,
                old,
                vp_core::events::RejectReason::Manual,
                "test",
            )
            .unwrap();
            Ok(())
        })
        .await
        .unwrap();
    let p = app.analyzer.trash_video(old).await.unwrap().unwrap();
    assert!(p.as_str().starts_with(&format!("trash/{old}/")), "{p}");
    assert!(app.storage.to_physical(&p).is_file());
    let open: i64 = app
        .db
        .call(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM rejects WHERE status = 'OPEN'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert_eq!(open, 0);
    assert_eq!(app.analyzer.trash_video(old).await.unwrap(), None);

    // A video still in the pipeline: its queued jobs are cancelled.
    let storage = app.storage.clone();
    let pending = app
        .db
        .call(move |c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "w.mp4".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            let p = LogicalPath::new(format!("work/{id}/original.mp4")).unwrap();
            let phys = storage.to_physical(&p);
            std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
            std::fs::write(phys, b"x").unwrap();
            videos::set_path(c, id, Some(&p))?;
            videos::set_status(c, id, VideoStatus::Probed)?;
            jobs::enqueue(c, &jobs::NewJob::new(JobKind::Hash, Some(id)))?;
            Ok(id)
        })
        .await
        .unwrap();
    let p = app.analyzer.trash_video(pending).await.unwrap().unwrap();
    assert_eq!(p.as_str(), format!("trash/{pending}/original.mp4"));
    let (v, active) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, pending)?,
                jobs::active_job(c, JobKind::Hash, pending)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(v.status, VideoStatus::Discarded);
    assert!(active.is_none());
}

/// Adds a video with a file and, for a duplicate, its open match.
async fn add_video(
    app: &App,
    path: &str,
    status: VideoStatus,
    matches: Option<(VideoId, MatchType)>,
) -> VideoId {
    let storage = app.storage.clone();
    let path = LogicalPath::new(path).unwrap();
    app.db
        .call(move |c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: path.file_name().into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            let phys = storage.to_physical(&path);
            std::fs::create_dir_all(phys.parent().unwrap()).unwrap();
            std::fs::write(phys, "x").unwrap();
            videos::set_path(c, id, Some(&path))?;
            videos::set_status(c, id, status)?;
            if let Some((existing_id, match_type)) = matches {
                duplicates::insert(
                    c,
                    &NewDuplicate {
                        video_id: id,
                        existing_id,
                        match_type,
                        query_match_pct: 100.0,
                        target_match_pct: 100.0,
                        thresholds: serde_json::json!({}),
                    },
                )?;
            }
            Ok(id)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn keeping_the_library_in_bulk_only_discards_identical_files() {
    use VideoStatus::{Discarded, Duplicate, Stored, Unorganized};
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let stored = add_video(&app, "library/a.mp4", Stored, None).await;
    let unsorted = add_video(&app, "library/b.mp4", Unorganized, None).await;
    let gone = add_video(&app, "library/gone.mp4", Stored, None).await;
    std::fs::remove_file(app.storage.root().join("library/gone.mp4")).unwrap();

    let exact = MatchType::Exact;
    let same = add_video(&app, "duplicates/1/a.mp4", Duplicate, Some((stored, exact))).await;
    // A second identical copy, which matches the library video and the first copy.
    let again = add_video(&app, "duplicates/2/a.mp4", Duplicate, Some((stored, exact))).await;
    let same_unsorted = add_video(
        &app,
        "duplicates/3/b.mp4",
        Duplicate,
        Some((unsorted, exact)),
    )
    .await;
    let similar = add_video(
        &app,
        "duplicates/4/c.mp4",
        Duplicate,
        Some((stored, MatchType::Perceptual)),
    )
    .await;
    // Identical only to a video that waits itself: there is no library copy to keep.
    let of_waiting = add_video(
        &app,
        "duplicates/5/c.mp4",
        Duplicate,
        Some((similar, exact)),
    )
    .await;
    let of_gone = add_video(&app, "duplicates/6/g.mp4", Duplicate, Some((gone, exact))).await;
    app.db
        .call(move |c| {
            duplicates::insert(
                c,
                &NewDuplicate {
                    video_id: again,
                    existing_id: same,
                    match_type: exact,
                    query_match_pct: 100.0,
                    target_match_pct: 100.0,
                    thresholds: serde_json::json!({}),
                },
            )
        })
        .await
        .unwrap();

    let result = app.analyzer.keep_library_for_identical().await.unwrap();
    assert_eq!((result.discarded, result.skipped), (3, 1));
    for (id, status) in [
        (stored, Stored),
        (unsorted, Unorganized),
        (same, Discarded),
        (again, Discarded),
        (same_unsorted, Discarded),
        (similar, Duplicate),
        (of_waiting, Duplicate),
        (of_gone, Duplicate),
    ] {
        let v = app.db.call(move |c| videos::get(c, id)).await.unwrap();
        assert_eq!(v.status, status, "video {id}");
        let path = v.path.unwrap();
        assert!(app.storage.to_physical(&path).is_file(), "{path:?}");
        assert_eq!(path.as_str().starts_with("trash/"), status == Discarded);
    }
    // Again: only the skipped one is left.
    let result = app.analyzer.keep_library_for_identical().await.unwrap();
    assert_eq!((result.discarded, result.skipped), (0, 1));
}

#[tokio::test]
async fn the_duplicates_page_offers_the_bulk_button_only_for_identical_files() {
    use crate::web_tests::{get, post};
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let web = app::router(app.clone());
    let action = r#"action="/duplicates/identical/keep-library""#;
    let (stored, _) = pair(&app).await;
    let (_, body) = get(&web, "/duplicates").await;
    assert!(!body.contains(action), "{body}");

    let exact = Some((stored, MatchType::Exact));
    add_video(&app, "duplicates/8/a.mp4", VideoStatus::Duplicate, exact).await;
    add_video(&app, "duplicates/9/a.mp4", VideoStatus::Duplicate, exact).await;
    let (_, body) = get(&web, "/duplicates").await;
    assert!(body.contains(action), "{body}");
    assert!(
        body.contains("Keep library for 2 identical files"),
        "{body}"
    );

    let (status, location) = post(&web, "/duplicates/identical/keep-library", "").await;
    assert_eq!(status, 303);
    assert!(
        location.contains("2%20identical%20new%20files"),
        "{location}"
    );
    let (_, body) = get(&web, "/duplicates").await;
    assert!(!body.contains(action), "{body}");
    assert!(body.contains("new.mp4"), "the similar video still waits");
}
