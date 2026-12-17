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
}

#[tokio::test]
async fn a_library_video_can_be_moved_to_the_trash() {
    let dir = tempfile::tempdir().unwrap();
    let app = app::tests::test_app(dir.path());
    let (old, new) = pair(&app).await;
    // Refused while the duplicate waits for a decision against it.
    assert!(app.analyzer.trash_video(old).await.is_err());
    // A video that is not in the library is refused.
    assert!(app.analyzer.trash_video(new).await.is_err());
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
