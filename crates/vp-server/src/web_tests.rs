//! Web UI through the full router: pages, forms and the cross-site check.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use crate::app::{self, tests::test_app};

async fn send(web: &Router, request: Request<Body>) -> (u16, String, Option<String>) {
    let response = web.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|l| l.to_str().unwrap().to_owned());
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        String::from_utf8_lossy(&body).into_owned(),
        location,
    )
}

pub async fn get(web: &Router, uri: &str) -> (u16, String) {
    let (status, body, _) = send(web, Request::get(uri).body(Body::empty()).unwrap()).await;
    (status, body)
}

fn form(uri: &str) -> axum::http::request::Builder {
    Request::post(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "nas:8080")
}

pub async fn post(web: &Router, uri: &str, body: &str) -> (u16, String) {
    let request = form(uri)
        .header(header::ORIGIN, "http://nas:8080")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let (status, body, location) = send(web, request).await;
    (status, location.unwrap_or(body))
}

#[tokio::test]
async fn artists_can_be_added_renamed_and_merged() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let (status, location) = post(&web, "/artists", "name=Daft+Punk").await;
    assert_eq!(status, 303);
    assert!(location.starts_with("/artists/1?msg="), "{location}");
    post(&web, "/artists", "name=Daft+Pank").await;
    post(&web, "/artists/1/aliases", "alias=DP").await;
    let (_, body) = get(&web, "/artists?q=dp").await;
    assert!(
        body.contains("Daft Punk") && !body.contains("Daft Pank"),
        "{body}"
    );
    let (status, _) = post(&web, "/artists/2/merge", "into=1").await;
    assert_eq!(status, 303);
    let (_, body) = get(&web, "/artists/1").await;
    assert!(
        body.contains("Daft Pank"),
        "the old name becomes an alias: {body}"
    );
    post(&web, "/artists/1/rename", "name=Daft+Punk+%28FR%29").await;
    let (_, body) = get(&web, "/artists").await;
    assert!(body.contains("Daft Punk (FR)"), "{body}");
    let (status, _) = post(&web, "/artists/1/delete", "").await;
    assert_eq!(status, 303);
    let (status, _) = get(&web, "/artists/1").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn several_artists_can_be_merged_under_a_new_name() {
    use vp_catalog::artists;
    use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
    use vp_core::paths::LogicalPath;

    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let mut ids = Vec::new();
    for artist in ["Lena M.", "Muster Lena"] {
        let path = LogicalPath::new(format!("library/x/{artist}/{artist} Lied.mp4")).unwrap();
        let file = app.storage.to_physical(&path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let id = app
            .db
            .call(move |c| {
                let new = NewVideo {
                    origin: Origin::Inbox,
                    original_name: "Lied.mp4".into(),
                    inbox_relpath: None,
                    path: None,
                };
                let id = videos::insert(c, &new)?;
                let (a, _) = artists::find_or_create(c, artist)?;
                let title = format!("{artist} Lied");
                videos::set_sorted(c, id, VideoStatus::Stored, &path, Some(a), &title, "manual")?;
                Ok(id)
            })
            .await
            .unwrap();
        ids.push(id);
    }
    post(&web, "/artists", "name=Anna").await;

    // A search keeps the selected artists and the typed name.
    let (status, body) = get(&web, "/artists?q=anna&id=1&name=Lena+X").await;
    assert_eq!(status, 200);
    assert!(
        body.contains("Lena M.") && body.contains("Lena X") && !body.contains("Muster Lena"),
        "{body}"
    );

    // A taken name leads back to the list with the selection.
    let (status, location) = post(&web, "/artists/merge", "id=1&id=2&name=Anna").await;
    assert_eq!(status, 303, "{location}");
    assert!(
        location.starts_with("/artists?name=Anna&id=1&id=2&msg=Not%20merged"),
        "{location}"
    );

    let (status, location) = post(&web, "/artists/merge", "id=1&id=2&name=Lena+Muster").await;
    assert_eq!(status, 303, "{location}");
    assert!(location.starts_with("/artists/1?msg="), "{location}");
    let (list, paths) = app
        .db
        .call(move |c| {
            let mut paths = Vec::new();
            for id in ids {
                paths.push(videos::get(c, id)?.path.unwrap());
            }
            Ok((artists::list(c)?, paths))
        })
        .await
        .unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[1].name, "Lena Muster");
    assert_eq!(list[1].aliases, ["Lena M.", "Muster Lena"]);
    for path in paths {
        assert!(path.as_str().contains("/Lena Muster/"), "{path:?}");
        assert!(app.storage.to_physical(&path).is_file(), "{path:?}");
    }
}

#[tokio::test]
async fn suggested_artists_can_be_accepted_and_rejected() {
    use vp_catalog::videos::{self, NewVideo, Origin, Suggestion, VideoStatus};
    use vp_core::paths::LogicalPath;

    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let (_, body) = get(&web, "/artists").await;
    assert!(!body.contains("Suggested artists"), "{body}");

    let mut ids = Vec::new();
    for (artist, title) in [("Lena & Co", "Lied"), ("Trailer", "Film")] {
        let name = format!("{artist} - {title}.mp4");
        let path = LogicalPath::new(format!("library/_Unsortiert/{name}")).unwrap();
        let file = app.storage.to_physical(&path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        let id = app
            .db
            .call(move |c| {
                let new = NewVideo {
                    origin: Origin::Inbox,
                    original_name: name,
                    inbox_relpath: None,
                    path: None,
                };
                let id = videos::insert(c, &new)?;
                let full = format!("{artist} - {title}");
                let status = VideoStatus::Unorganized;
                videos::set_sorted(c, id, status, &path, None, &full, "unorganized")?;
                let suggestion = Suggestion {
                    artist: artist.into(),
                    title: title.into(),
                };
                videos::set_suggestion(c, id, Some(&suggestion))?;
                Ok(id)
            })
            .await
            .unwrap();
        ids.push(id);
    }

    let (_, body) = get(&web, "/artists").await;
    assert!(
        body.contains("Suggested artists") && body.contains("Trailer - Film.mp4"),
        "{body}"
    );
    // The filing forms are filled in with the suggestion.
    for uri in ["/unsorted".to_owned(), format!("/videos/{}", ids[1])] {
        let (_, body) = get(&web, &uri).await;
        assert!(
            body.contains(r#"value="Trailer""#) && body.contains(r#"value="Film""#),
            "{uri}: {body}"
        );
    }

    // Accept with a corrected name.
    let (status, location) = post(
        &web,
        "/artists/suggestions/accept",
        "suggestion=Lena+%26+Co&name=Lena",
    )
    .await;
    assert_eq!(status, 303, "{location}");
    let (status, location) = post(&web, "/artists/suggestions/reject", "suggestion=Trailer").await;
    assert_eq!(status, 303, "{location}");

    let (a, b) = (ids[0], ids[1]);
    let (a, b, artists) = app
        .db
        .call(move |c| {
            Ok((
                videos::get(c, a)?,
                videos::get(c, b)?,
                vp_catalog::artists::list(c)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(a.path.unwrap().as_str(), "library/jkl/Lena/Lena - Lied.mp4");
    assert_eq!((b.status, b.suggestion), (VideoStatus::Unorganized, None));
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].name, "Lena");
    let (_, body) = get(&web, "/artists").await;
    assert!(!body.contains("Suggested artists"), "{body}");
    let (status, _) = post(&web, "/artists/suggestions/accept", "suggestion=x&name=+").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn sidebar_shows_the_number_of_artists() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let badge = |n: i64| format!("bg-slate-200 text-slate-700\">{n}</span>");
    let (_, body) = get(&web, "/").await;
    assert!(
        !body.contains(&badge(0)),
        "no badge without artists: {body}"
    );
    post(&web, "/artists", "name=Daft+Punk").await;
    post(&web, "/artists", "name=Justice").await;
    // Every page has it, and a search on the artists page does not change it.
    for uri in ["/", "/artists?q=justice"] {
        let (_, body) = get(&web, uri).await;
        assert!(body.contains(&badge(2)), "{uri}: {body}");
    }
}

#[tokio::test]
async fn workers_show_their_token_once() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    // Only the id: the worker supplies name and parallel jobs when it first connects.
    let (status, body) = post(&web, "/workers", "id=macbook").await;
    assert_eq!(status, 200);
    assert!(body.contains("Copy it now"), "{body}");
    let (_, body) = get(&web, "/workers").await;
    assert!(body.contains("waiting for its first connection") && !body.contains("Copy it now"));
    let (status, _) = post(&web, "/workers/macbook", "name=MacBook&max_concurrent=3").await;
    assert_eq!(status, 303);
    let (_, body) = get(&web, "/workers").await;
    assert!(body.contains("MacBook") && !body.contains("waiting for its first connection"));
    app.db
        .call(|c| {
            let run = vp_catalog::hash_runs::NewRun {
                worker_id: "macbook",
                video_id: None,
                ok: true,
                elapsed_s: Some(90.0),
                parallel: 3,
            };
            vp_catalog::hash_runs::record(c, &run, chrono::Utc::now())
        })
        .await
        .unwrap();
    let (_, body) = get(&web, "/workers").await;
    assert!(
        body.contains("1 video · 40.0 videos/h while busy · 1 min 30 s per video"),
        "{body}"
    );
    let (status, _) = post(&web, "/workers/macbook", "enabled=false").await;
    assert_eq!(status, 303);
    let (status, _) = post(&web, "/workers/local", "weight=10&max_concurrent=3").await;
    assert_eq!(status, 303);
    let workers = app
        .db
        .call(|c| vp_catalog::hash_workers::list(c))
        .await
        .unwrap();
    assert_eq!((workers[0].id.as_str(), workers[0].weight), ("local", 10));
    assert!(!workers[1].enabled);
    let (status, _) = post(&web, "/workers", "id=bad%20id").await;
    assert_eq!(status, 400);
    post(&web, "/workers/macbook/remove", "").await;
    let (_, body) = get(&web, "/workers").await;
    assert!(!body.contains("/workers/macbook/"), "{body}");
}

#[tokio::test]
async fn settings_are_checked_before_saving() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let (status, _) = post(
        &web,
        "/settings/matcher",
        "json=%7B%22compact_ratio%22%3A0.5%7D",
    )
    .await;
    assert_eq!(status, 303);
    let saved = app
        .db
        .call(|c| vp_matcher::settings::load(c))
        .await
        .unwrap();
    assert_eq!(saved.compact_ratio, 0.5);
    let (status, _) = post(
        &web,
        "/settings/matcher",
        "json=%7B%22compact_ratio%22%3A%22x%22%7D",
    )
    .await;
    assert_eq!(status, 400);
    let (status, _) = post(&web, "/settings/nope", "json=%7B%7D").await;
    assert_eq!(status, 404);
    let (_, body) = get(&web, "/settings").await;
    assert!(body.contains("compact_ratio"));
}

#[tokio::test]
async fn cross_site_posts_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    for (origin, referer) in [
        (Some("http://evil.example"), None),
        (None, Some("http://evil.example/page")),
        (Some("null"), None),
    ] {
        let mut request = form("/trash/purge");
        if let Some(o) = origin {
            request = request.header(header::ORIGIN, o);
        }
        if let Some(r) = referer {
            request = request.header(header::REFERER, r);
        }
        let (status, _, _) = send(&web, request.body(Body::from("confirm=yes")).unwrap()).await;
        assert_eq!(status, 403, "{origin:?} {referer:?}");
    }
    // Same host, also behind a proxy that rewrites Host.
    let request = form("/trash/purge")
        .header(header::REFERER, "http://nas:8080/trash")
        .body(Body::from("confirm=yes"))
        .unwrap();
    assert_eq!(send(&web, request).await.0, 303);
    let request = Request::post("/trash/purge")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::HOST, "127.0.0.1:8080")
        .header("x-forwarded-host", "videos.home")
        .header(header::ORIGIN, "https://videos.home")
        .body(Body::from("confirm=yes"))
        .unwrap();
    assert_eq!(send(&web, request).await.0, 303);
    // The worker API is not affected.
    let (status, _) = get(&web, "/static/app.css").await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn purge_needs_a_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let (status, location) = post(&web, "/trash/purge", "").await;
    assert_eq!(status, 303);
    assert!(location.contains("Nothing%20deleted"), "{location}");
}

/// Polls the import section until the run is over.
async fn import_result(web: &Router) -> String {
    for _ in 0..200 {
        let (status, body) = get(web, "/settings/import").await;
        assert_eq!(status, 200);
        if !body.contains("running for") {
            return body;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the import did not finish");
}

#[tokio::test]
async fn the_library_can_be_previewed_and_imported_from_settings() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let library = app.storage.root().join("library");
    for rel in ["jkl/Lena Muster/Sommerlied.mp4", "Lost.mp4"] {
        let p = library.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }
    let (_, body) = get(&web, "/settings").await;
    assert!(body.contains("Library import"), "{body}");

    let (status, location) = post(&web, "/settings/import", "mode=preview").await;
    assert_eq!(status, 303);
    assert!(location.starts_with("/settings?msg="), "{location}");
    let body = import_result(&web).await;
    assert!(body.contains("Preview: would import 1 video(s)"), "{body}");
    assert!(
        body.contains("Lost.mp4"),
        "the skipped file is listed: {body}"
    );
    let count = |app: &app::App| {
        let db = app.db.clone();
        async move {
            db.call(|c| {
                c.query_row("SELECT COUNT(*) FROM videos", [], |r| r.get::<_, i64>(0))
                    .map_err(Into::into)
            })
            .await
            .unwrap()
        }
    };
    assert_eq!(count(&app).await, 0, "a preview changes nothing");

    post(&web, "/settings/import", "mode=import").await;
    let body = import_result(&web).await;
    assert!(
        body.contains("Import finished: imported 1 video(s)"),
        "{body}"
    );
    assert_eq!(count(&app).await, 1);

    let (status, _) = post(&web, "/settings/import", "mode=other").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn pages_have_an_icon_and_a_favicon() {
    let dir = tempfile::tempdir().unwrap();
    let web = app::router(test_app(dir.path()));
    let (_, body) = get(&web, "/").await;
    assert!(body.contains(r#"href="/static/icon.svg""#), "{body}");
    for uri in [
        "/favicon.ico",
        "/static/icon.svg",
        "/static/apple-touch-icon.png",
    ] {
        let (status, _) = get(&web, uri).await;
        assert_eq!(status, 200, "{uri}");
    }
}

#[tokio::test]
async fn a_video_can_be_played_and_filed() {
    use vp_catalog::videos::{self, NewVideo, Origin, VideoStatus};
    use vp_core::paths::LogicalPath;

    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let path = LogicalPath::new("library/_Unsortiert/clip.mp4").unwrap();
    let physical = app.storage.to_physical(&path);
    std::fs::create_dir_all(physical.parent().unwrap()).unwrap();
    std::fs::write(&physical, b"0123456789").unwrap();
    let id = app
        .db
        .call(move |c| {
            let id = videos::insert(
                c,
                &NewVideo {
                    origin: Origin::Inbox,
                    original_name: "clip.mp4".into(),
                    inbox_relpath: None,
                    path: None,
                },
            )?;
            videos::set_sorted(
                c,
                id,
                VideoStatus::Unorganized,
                &path,
                None,
                "clip",
                "unorganized",
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    let page = format!("/videos/{}", id.0);

    let (status, body) = get(&web, &page).await;
    assert_eq!(status, 200);
    assert!(body.contains(&format!(r#"src="{page}/file""#)), "{body}");
    assert!(
        body.contains(&format!(r#"action="{page}/assign""#)),
        "{body}"
    );

    // The duplicates page loads the player on demand; it checks that the file is on disk.
    let (status, player) = get(&web, &format!("{page}/player")).await;
    assert_eq!(status, 200);
    assert!(
        player.contains(&format!(r#"src="{page}/file#t=1""#)),
        "{player}"
    );
    let moved = physical.with_extension("away");
    std::fs::rename(&physical, &moved).unwrap();
    let (status, player) = get(&web, &format!("{page}/player")).await;
    assert_eq!(status, 200);
    assert!(player.contains("File not found"), "{player}");
    std::fs::rename(&moved, &physical).unwrap();

    // The player can seek: range requests get a part of the file.
    let request = Request::get(format!("{page}/file"))
        .header(header::RANGE, "bytes=2-5")
        .body(Body::empty())
        .unwrap();
    let response = web.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 206);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "video/mp4");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], b"2345");

    // The download link bypasses htmx and names the file after the original.
    assert!(
        body.contains(&format!(
            r#"href="{page}/file?download=1" hx-boost="false""#
        )),
        "{body}"
    );
    let request = Request::get(format!("{page}/file?download=1"))
        .body(Body::empty())
        .unwrap();
    let response = web.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"clip.mp4\"; filename*=UTF-8''clip.mp4"
    );

    let (status, location) = post(
        &web,
        &format!("{page}/assign"),
        "artist=Lena+Muster&title=New+Song",
    )
    .await;
    assert_eq!(status, 303, "{location}");
    let video = app.db.call(move |c| videos::get(c, id)).await.unwrap();
    assert_eq!(
        video.path.unwrap().as_str(),
        "library/jkl/Lena Muster/Lena Muster - New Song.mp4"
    );
    let (status, _) = get(&web, &format!("{page}/file")).await;
    assert_eq!(status, 200);

    let (status, _) = get(&web, "/videos/999/file").await;
    assert_eq!(status, 404);

    // Delete: the file goes to the trash and the page offers no filing any more.
    let (_, body) = get(&web, &page).await;
    assert!(
        body.contains(&format!(r#"action="{page}/trash""#)),
        "{body}"
    );
    let (status, location) = post(&web, &format!("{page}/trash"), "").await;
    assert_eq!(status, 303, "{location}");
    let video = app.db.call(move |c| videos::get(c, id)).await.unwrap();
    assert_eq!(video.status, VideoStatus::Discarded);
    assert!(video.path.unwrap().as_str().starts_with("trash/"));
    let (_, body) = get(&web, &page).await;
    assert!(
        !body.contains(&format!(r#"action="{page}/trash""#)),
        "{body}"
    );
    let (_, body) = get(&web, "/trash").await;
    assert!(body.contains("New Song.mp4"), "{body}");
}

#[tokio::test]
async fn two_videos_can_be_compared() {
    use vp_catalog::frames::{self, Frame};
    use vp_catalog::videos::{self, NewVideo, Origin};

    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    // A 60-frame video and a clip of its frames 20..40, one bit off each.
    let long: Vec<Frame> = (0..60u8)
        .map(|i| Frame {
            frame_number: i64::from(i),
            timestamp_s: f64::from(i),
            quality: 90,
            hash: std::array::from_fn(|j| {
                i.wrapping_mul(37)
                    .wrapping_add(j as u8)
                    .rotate_left(j as u32)
            }),
        })
        .collect();
    let clip: Vec<Frame> = long[20..40]
        .iter()
        .enumerate()
        .map(|(n, f)| {
            let mut f = f.clone();
            f.frame_number = n as i64;
            f.timestamp_s = n as f64;
            f.hash[0] ^= 1;
            f
        })
        .collect();
    let (a, b) = app
        .db
        .call(move |c| {
            let mut ids = Vec::new();
            for (name, frames) in [("long.mp4", long), ("clip.mp4", clip)] {
                let id = videos::insert(
                    c,
                    &NewVideo {
                        origin: Origin::Inbox,
                        original_name: name.into(),
                        inbox_relpath: None,
                        path: None,
                    },
                )?;
                c.execute(
                    "UPDATE videos SET sha256 = ?2 WHERE id = ?1",
                    rusqlite::params![id.0, name],
                )?;
                frames::store(c, id, "p1", &frames)?;
                ids.push(id.0);
            }
            Ok((ids[0], ids[1]))
        })
        .await
        .unwrap();

    let (status, body) = get(&web, &format!("/compare?a={a}&b={b}")).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Detected: partial"), "{body}");
    assert!(body.contains("B found in A: 100.0 %"), "{body}");
    assert!(body.contains("B starts at about 0:20.0 in A"), "{body}");

    // A tolerance of 0 bits finds nothing.
    let (status, body) = get(&web, &format!("/compare?a={a}&b={b}&distance=0")).await;
    assert_eq!(status, 200);
    assert!(body.contains("Not detected: no candidate"), "{body}");

    let (status, _) = get(&web, &format!("/compare?a={a}&b={b}&distance=300")).await;
    assert_eq!(status, 400);
    let (status, _) = get(&web, &format!("/compare?a={a}&b=999")).await;
    assert_eq!(status, 404);
    let (status, body) = get(&web, "/compare").await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"name="distance""#), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn extensions_run_from_the_ui_and_after_events() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_app(dir.path());
    let web = app::router(app.clone());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let tasks = crate::tasks::spawn_all(&app, shutdown.clone());

    let (status, location) = post(&web, "/extensions", "id=notes&template=blank").await;
    assert_eq!(status, 303, "{location}");
    let script = r#"
pub fn meta() {
    #{
        name: "Notes",
        artist_schema: #{ "type": "object", properties: #{ note: #{ "type": "string", title: "Note" } } },
        config_schema: #{ "type": "object", properties: #{ key: #{ "type": "string", format: "password" } } },
        actions: [#{ id: "write", target: "artist", params: #{
            "type": "object", required: ["note"], properties: #{ note: #{ "type": "string" } },
        } }],
        hooks: #{ artist_renamed: "renamed", artist_deleted: "deleted" },
    }
}
pub fn write(ctx) { catalog::set_artist_data(ctx.artist.id, #{ note: ctx.params.note }) }
pub fn renamed(ctx) {
    catalog::set_artist_data(ctx.artist.id, #{ note: `was ${ctx.event.old_name}` })
}
pub fn deleted(ctx) { Ok(`gone: ${ctx.event.external.notes.note}`) }
"#;
    let encode = |s: &str| -> String { s.bytes().map(|b| format!("%{b:02X}")).collect() };
    let body = format!("name=extension.rn&text={}", encode(script));
    let (_, location) = post(&web, "/extensions/notes/files", &body).await;
    assert!(location.contains("loaded"), "{location}");
    post(&web, "/extensions/notes/config", "%2Fkey=hunter2").await;
    let (_, page) = get(&web, "/extensions/notes").await;
    assert!(page.contains("saved; leave empty") && !page.contains("hunter2"));
    post(&web, "/artists", "name=Lena").await;
    let action = "/artists/1/extensions/notes/actions/write";
    let (status, _) = post(&web, action, "%2Fnote=x").await;
    assert_eq!(status, 400, "switched off");
    let (status, _) = post(&web, "/extensions/notes/enabled", "enabled=true").await;
    assert_eq!(status, 303);

    // Polls a page until it contains the text.
    let wait_for = async |uri: &str, text: &str| {
        for _ in 0..200 {
            if get(&web, uri).await.1.contains(text) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("{uri} never showed {text:?}: {}", get(&web, uri).await.1);
    };
    assert_eq!(post(&web, action, "").await.0, 400, "missing parameter");
    let (_, location) = post(&web, action, "%2Fnote=%3Cb%3Ehi").await;
    assert!(location.starts_with("/extension-runs/"), "{location}");
    wait_for("/artists/1", "value=\"&#60;b&#62;hi\"").await;
    post(&web, "/artists/1/rename", "name=Lena+M.").await;
    wait_for("/artists/1", "was Lena").await;
    // Edited by hand, then removed together with the artist.
    let (_, location) = post(&web, "/artists/1/extensions/notes/data", "%2Fnote=mine").await;
    assert!(location.contains("saved"), "{location}");
    post(&web, "/artists/1/delete", "").await;
    wait_for("/extensions", "gone: mine").await;

    let (_, page) = get(&web, "/extensions/notes").await;
    assert!(page.contains(r#"action="/extensions/notes/delete""#));
    let (status, location) = post(&web, "/extensions/notes/delete", "").await;
    assert_eq!(status, 303, "{location}");
    assert!(location.starts_with("/extensions?"), "{location}");
    assert_eq!(get(&web, "/extensions/notes").await.0, 404);
    assert!(!app.extensions.dir().join("notes").exists());

    shutdown.cancel();
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn the_extension_editor_can_be_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path());
    app.config = std::sync::Arc::new(vp_core::config::ServerConfig {
        extension_editor: false,
        ..(*app.config).clone()
    });
    app.extensions.create("mine", "blank").await.unwrap();
    let folder = app.extensions.dir().join("mine");
    let web = app::router(app);
    let (status, _) = post(&web, "/extensions", "id=notes&template=blank").await;
    assert_eq!(status, 400);
    assert!(!get(&web, "/extensions").await.1.contains("New extension"));
    let (_, page) = get(&web, "/extensions/mine").await;
    assert!(!page.contains("Delete extension"));
    let (status, _) = post(&web, "/extensions/mine/delete", "").await;
    assert_eq!(status, 400);
    assert!(folder.is_dir());
}
