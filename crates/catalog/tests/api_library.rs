//! Contract-Tests: Unsortiert, Künstler, Papierkorb (lesend) gegen `docs/api/openapi.yaml`.

mod support;

use axum::http::StatusCode;
use serde_json::Value;
use support::*;
use ulid::Ulid;
use vp_catalog::db::artists::{self, NewArtist};
use vp_catalog::db::events::{self, EventRecord};
use vp_catalog::db::sort_info::{self, SortInfo};
use vp_catalog::db::trash::{self, NewTrashEntry};
use vp_catalog::db::videos::{self, NewVideo, VideoStatus};

fn new_video(n: u64, name: &str) -> NewVideo {
    NewVideo {
        correlation_id: Ulid::from_parts(n, 0).to_string(),
        original_name: name.into(),
        origin: "manual".into(),
        origin_ref: None,
        status: VideoStatus::Ingested,
        sha256_original: format!("sha{n}"),
        created_at: "2026-01-01T00:00:00.000Z".into(),
    }
}

fn new_artist(name: &str, created: &str) -> NewArtist {
    NewArtist {
        name: name.into(),
        match_key: name.to_lowercase(),
        source: "manual".into(),
        created_at: created.into(),
    }
}

fn ev(n: u64, ty: &str, time: &str, causation: Option<&str>, data: &str) -> EventRecord {
    EventRecord {
        id: Ulid::from_parts(1_700_000_000_000 + n, 0).to_string(),
        r#type: ty.into(),
        version: 1,
        source: "t@h".into(),
        time: time.into(),
        subject: None,
        correlation_id: None,
        causation_id: causation.map(str::to_owned),
        data: data.into(),
    }
}

fn ids(b: &Value) -> Vec<i64> {
    b["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_i64().unwrap())
        .collect()
}

fn video_ids(b: &Value) -> Vec<i64> {
    b["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["video"]["id"].as_i64().unwrap())
        .collect()
}

async fn call(app: &TestApp, c: &str, op: &str, uri: &str, status: StatusCode) -> Value {
    let r = get(&app.router, &format!("/api/v1{uri}"), Some(c)).await;
    check(&OpenApi::load(), op, &r, status)
}

// ───────────────────────────── Unsortiert ─────────────────────────────

/// u1 "Sommerlied" (Vorschlag Lena), u2 "Wintersong" (Vorschlag Lena), u3 "50%_Hit" (ohne), sortiert s.
async fn unsorted_app() -> (TestApp, String, Vec<i64>, Vec<i64>) {
    let app = test_app();
    let (v, a) = app
        .writer
        .call(|conn| {
            let lena = artists::insert(conn, &new_artist("Lena", "2026-01-01T00:00:00.000Z"))?;
            let max = artists::insert(conn, &new_artist("Max", "2026-01-01T00:00:00.000Z"))?;
            let mut vs = Vec::new();
            for (i, (title, artist, sugg)) in [
                ("Sommerlied", None, Some(lena)),
                ("Wintersong", None, Some(max)),
                ("50%_Hit", None, None),
                ("Sorted", Some(lena), None),
            ]
            .into_iter()
            .enumerate()
            {
                let corr = new_video(i as u64 + 1, &format!("f{i}.mkv"));
                let id = videos::insert(conn, &corr)?;
                if i == 0 {
                    events::insert(
                        conn,
                        &EventRecord {
                            correlation_id: Some(corr.correlation_id.clone()),
                            ..ev(
                                1,
                                "video.ingested",
                                "2026-01-01T00:00:00.000Z",
                                None,
                                r#"{"inbox_relpath":"Konzerte/f0.mkv"}"#,
                            )
                        },
                    )?;
                }
                sort_info::upsert(
                    conn,
                    &SortInfo {
                        video_id: id,
                        artist_id: artist,
                        title: title.into(),
                        rule: if artist.is_some() {
                            "manual"
                        } else {
                            "unorganized"
                        }
                        .into(),
                        suggested_artist_id: sugg,
                    },
                )?;
                vs.push(id);
            }
            Ok((vs, vec![lena, max]))
        })
        .await
        .unwrap();
    let c = login(&app.router).await;
    (app, c, v, a)
}

#[tokio::test]
async fn unsorted_list_paging_and_item_shape() {
    let (app, c, v, a) = unsorted_app().await;
    let b = call(
        &app,
        &c,
        "listUnsorted",
        "/unsorted?limit=2",
        StatusCode::OK,
    )
    .await;
    assert_eq!(video_ids(&b), [v[0], v[1]]);
    assert_eq!(b["total"], 3, "sorted video is excluded");
    assert_eq!(b["items"][0]["inbox_relpath"], "Konzerte/f0.mkv");
    assert!(b["items"][1]["inbox_relpath"].is_null());
    assert_eq!(b["items"][0]["suggestion"]["artist"]["id"], a[0]);
    assert_eq!(b["items"].as_array().unwrap().len(), 2);
    let cur = b["next_cursor"].as_str().unwrap();
    let b = call(
        &app,
        &c,
        "listUnsorted",
        &format!("/unsorted?limit=2&cursor={cur}"),
        StatusCode::OK,
    )
    .await;
    assert_eq!(video_ids(&b), [v[2]]);
    assert!(b["items"][0]["suggestion"].is_null());
    assert!(b["next_cursor"].is_null());
}

#[tokio::test]
async fn unsorted_filters() {
    let (app, c, v, a) = unsorted_app().await;
    let q = |s: String| {
        let (app, c) = (&app, &c);
        async move {
            video_ids(
                &call(
                    app,
                    c,
                    "listUnsorted",
                    &format!("/unsorted{s}"),
                    StatusCode::OK,
                )
                .await,
            )
        }
    };
    assert_eq!(q("?has_suggestion=true".into()).await, [v[0], v[1]]);
    assert_eq!(q("?has_suggestion=false".into()).await, [v[2]]);
    assert_eq!(q(format!("?suggested_artist_id={}", a[1])).await, [v[1]]);
    assert_eq!(q("?q=SOMMER".into()).await, [v[0]]);
    assert_eq!(
        q("?q=%25_".into()).await,
        [v[2]],
        "LIKE wildcards are escaped"
    );
    assert!(q("?q=nope".into()).await.is_empty());
}

#[tokio::test]
async fn unsorted_bad_requests_and_auth() {
    let (app, c, _, _) = unsorted_app().await;
    for uri in [
        "/unsorted?limit=0",
        "/unsorted?limit=501",
        "/unsorted?cursor=%21",
        "/unsorted?has_suggestion=maybe",
        "/unsorted?suggested_artist_id=x",
        "/unsorted?suggested_artist_id=0",
    ] {
        call(&app, &c, "listUnsorted", uri, StatusCode::BAD_REQUEST).await;
    }
    for uri in ["/unsorted", "/unsorted/suggestions"] {
        let r = get(&app.router, &format!("/api/v1{uri}"), None).await;
        assert_problem(&r, StatusCode::UNAUTHORIZED);
    }
    let r = get(&app.router, "/api/v1/unsorted", None).await;
    OpenApi::load().validate_response("listUnsorted", 401, &r.json());
}

#[tokio::test]
async fn suggestions_grouped_by_artist() {
    let (app, c, v, a) = unsorted_app().await;
    let b = call(
        &app,
        &c,
        "listSortSuggestions",
        "/unsorted/suggestions",
        StatusCode::OK,
    )
    .await;
    let items = b["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["artist"]["id"], a[0]);
    assert_eq!(items[0]["video_ids"], serde_json::json!([v[0]]));
    assert_eq!(items[1]["artist"]["name"], "Max");
}

#[tokio::test]
async fn unsorted_empty() {
    let app = test_app();
    let c = login(&app.router).await;
    let b = call(&app, &c, "listUnsorted", "/unsorted", StatusCode::OK).await;
    assert_eq!(b["total"], 0);
    let b = call(
        &app,
        &c,
        "listSortSuggestions",
        "/unsorted/suggestions",
        StatusCode::OK,
    )
    .await;
    assert!(b["items"].as_array().unwrap().is_empty());
}

// ───────────────────────────── Künstler ─────────────────────────────

/// Jakob (j, 2 Videos, Alias "jaki"), Éva (e), "The Zed" (z → Artikel zählt hier nicht), 7Up (Sonst).
async fn artists_app() -> (TestApp, String, Vec<i64>) {
    let app = test_app();
    let a = app
        .writer
        .call(|conn| {
            let mut out = Vec::new();
            for (name, created) in [
                ("Jakob", "2026-01-03T00:00:00.000Z"),
                ("Éva", "2026-01-02T00:00:00.000Z"),
                ("Zed", "2026-01-01T00:00:00.000Z"),
                ("7Up", "2026-01-04T00:00:00.000Z"),
            ] {
                out.push(artists::insert(conn, &new_artist(name, created))?);
            }
            artists::add_alias(conn, "jaki", out[0])?;
            for (i, art) in [out[0], out[0], out[2]].into_iter().enumerate() {
                let v = videos::insert(conn, &new_video(i as u64 + 1, "f.mkv"))?;
                sort_info::upsert(
                    conn,
                    &SortInfo {
                        video_id: v,
                        artist_id: Some(art),
                        title: "t".into(),
                        rule: "manual".into(),
                        suggested_artist_id: None,
                    },
                )?;
            }
            Ok(out)
        })
        .await
        .unwrap();
    let c = login(&app.router).await;
    (app, c, a)
}

fn names(b: &Value) -> Vec<String> {
    b["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn artists_list_shape_and_sorts() {
    let (app, c, a) = artists_app().await;
    let list = |uri: &'static str| {
        let (app, c) = (&app, &c);
        async move {
            call(
                app,
                c,
                "listArtists",
                &format!("/artists{uri}"),
                StatusCode::OK,
            )
            .await
        }
    };
    let b = list("").await;
    assert_eq!(b["total"], 4);
    let jakob = &b["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == a[0])
        .unwrap()
        .clone();
    assert_eq!(jakob["video_count"], 2);
    assert_eq!(jakob["aliases"][0]["alias_key"], "jaki");
    assert_eq!(jakob["group"].as_str().unwrap().len().min(1), 1);
    assert_eq!(names(&b).len(), 4);
    assert_eq!(names(&b)[0], "7Up");
    assert_eq!(names(&list("?sort=-name").await)[0], names(&b)[3]);
    assert_eq!(names(&list("?sort=video_count").await)[3], "Jakob");
    assert_eq!(names(&list("?sort=-video_count").await)[0], "Jakob");
    assert_eq!(names(&list("?sort=created_at").await)[0], "Zed");
    assert_eq!(names(&list("?sort=-created_at").await)[0], "7Up");
}

#[tokio::test]
async fn artists_group_follows_configured_naming() {
    let app = test_app();
    app.writer
        .call(|conn| {
            artists::insert(conn, &new_artist("The Beatles", "2026-01-01T00:00:00.000Z"))?;
            Ok(())
        })
        .await
        .unwrap();
    let c = login(&app.router).await;
    let group = |app: &TestApp, c: &str| {
        let (app, c) = (app.router.clone(), c.to_owned());
        async move {
            let r = get(&app, "/api/v1/artists", Some(&c)).await;
            check(&OpenApi::load(), "listArtists", &r, StatusCode::OK)["items"][0]["group"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    assert_eq!(group(&app, &c).await, "tuv");
    let cfg: vp_common::generated::SorterConfig =
        serde_json::from_value(serde_json::json!({ "ignore_leading_articles": true })).unwrap();
    app.naming.set(vp_catalog::naming::Naming::from(&cfg));
    assert_eq!(group(&app, &c).await, "abc");
}

#[tokio::test]
async fn artists_filters_and_paging() {
    let (app, c, a) = artists_app().await;
    let list = |uri: String| {
        let (app, c) = (&app, &c);
        async move {
            call(
                app,
                c,
                "listArtists",
                &format!("/artists{uri}"),
                StatusCode::OK,
            )
            .await
        }
    };
    assert_eq!(ids(&list("?q=jak".into()).await), [a[0]]);
    assert_eq!(ids(&list("?q=JAKI".into()).await), [a[0]], "alias match");
    assert_eq!(ids(&list("?q=eva".into()).await), [a[1]], "accents ignored");
    assert!(
        list("?q=zzzz".into()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let g = list("?q=jak".into()).await["items"][0]["group"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(ids(&list(format!("?group={g}")).await).contains(&a[0]));
    assert!(
        list("?group=nope".into()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let p1 = list("?limit=3".into()).await;
    assert_eq!(p1["items"].as_array().unwrap().len(), 3);
    let cur = p1["next_cursor"].as_str().unwrap();
    let p2 = list(format!("?limit=3&cursor={cur}")).await;
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert!(p2["next_cursor"].is_null());
}

#[tokio::test]
async fn artists_get_prerun_route_and_errors() {
    let (app, c, a) = artists_app().await;
    let b = call(
        &app,
        &c,
        "getArtist",
        &format!("/artists/{}", a[0]),
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["name"], "Jakob");
    assert_eq!(b["video_count"], 2);
    call(
        &app,
        &c,
        "getArtist",
        "/artists/9999",
        StatusCode::NOT_FOUND,
    )
    .await;
    call(&app, &c, "getArtist", "/artists/0", StatusCode::BAD_REQUEST).await;
    call(
        &app,
        &c,
        "getArtist",
        "/artists/abc",
        StatusCode::BAD_REQUEST,
    )
    .await;
    for uri in [
        "/artists?sort=nope",
        "/artists?limit=0",
        "/artists?cursor=%21",
    ] {
        call(&app, &c, "listArtists", uri, StatusCode::BAD_REQUEST).await;
    }
    // Ohne Vorlauf: 404 – und `/artists/prerun` ist nicht `{artist_id}` (sonst 400).
    call(
        &app,
        &c,
        "getArtistPrerun",
        "/artists/prerun",
        StatusCode::NOT_FOUND,
    )
    .await;
    for uri in ["/artists", "/artists/1", "/artists/prerun"] {
        let r = get(&app.router, &format!("/api/v1{uri}"), None).await;
        assert_problem(&r, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn prerun_running_then_completed() {
    let app = test_app();
    let c = login(&app.router).await;
    let cmd = ev(1, "artist.prerun", "2026-01-01T00:00:00.000Z", None, "{}");
    let cmd_id = cmd.id.clone();
    app.writer
        .call(move |conn| events::insert(conn, &cmd))
        .await
        .unwrap();
    let b = call(
        &app,
        &c,
        "getArtistPrerun",
        "/artists/prerun",
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["status"], "running");
    assert_eq!(b["command_id"], cmd_id);

    let done = ev(
        2,
        "artist.prerun_completed",
        "2026-01-01T00:05:00.000Z",
        Some(&cmd_id),
        r#"{"files_scanned":10,"unorganized_forecast":3,"unorganized_examples":["x.mkv"],
            "candidates":[{"name":"Lena","match_key":"lena","count":4,"known":false,"examples":["Lena - a.mkv"]}]}"#,
    );
    app.writer
        .call(move |conn| events::insert(conn, &done))
        .await
        .unwrap();
    let b = call(
        &app,
        &c,
        "getArtistPrerun",
        "/artists/prerun",
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["status"], "completed");
    assert_eq!(b["command_id"], cmd_id);
    assert_eq!(b["started_at"], "2026-01-01T00:00:00.000Z");
    assert_eq!(b["files_scanned"], 10);
    assert_eq!(b["candidates"][0]["file_count"], 4);
    assert_eq!(b["unorganized_forecast"], 3);

    // Neuer Lauf: wieder `running`.
    let cmd2 = ev(3, "artist.prerun", "2026-01-02T00:00:00.000Z", None, "{}");
    app.writer
        .call(move |conn| events::insert(conn, &cmd2))
        .await
        .unwrap();
    let b = call(
        &app,
        &c,
        "getArtistPrerun",
        "/artists/prerun",
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["status"], "running");
}

// ───────────────────────────── Papierkorb ─────────────────────────────

fn tentry(path: &str, kind: &str, size: i64, at: &str, video: Option<i64>) -> NewTrashEntry {
    NewTrashEntry {
        video_id: video,
        path: path.into(),
        kind: kind.into(),
        size_bytes: size,
        added_at: at.into(),
    }
}

/// t1 original 100 (Video), t2 reject 50, t3 replaced 25 (wiederhergestellt), t4 original 10 (gelöscht),
/// t5 discarded_duplicate 5.
async fn trash_app() -> (TestApp, String, Vec<i64>) {
    let app = test_app();
    let t = app
        .writer
        .call(|conn| {
            let v = videos::insert(conn, &new_video(1, "movie.mkv"))?;
            let t = vec![
                trash::insert(
                    conn,
                    &tentry(
                        "trash/1",
                        "original",
                        100,
                        "2026-01-01T00:00:00.000Z",
                        Some(v),
                    ),
                )?,
                trash::insert(
                    conn,
                    &tentry("trash/2", "reject", 50, "2026-01-02T00:00:00.000Z", None),
                )?,
                trash::insert(
                    conn,
                    &tentry("trash/3", "replaced", 25, "2026-01-03T00:00:00.000Z", None),
                )?,
                trash::insert(
                    conn,
                    &tentry("trash/4", "original", 10, "2026-01-04T00:00:00.000Z", None),
                )?,
                trash::insert(
                    conn,
                    &tentry(
                        "trash/5",
                        "discarded_duplicate",
                        5,
                        "2026-01-05T00:00:00.000Z",
                        None,
                    ),
                )?,
            ];
            trash::mark_restored(conn, t[2], "2026-02-01T00:00:00.000Z")?;
            trash::mark_purged(conn, t[3], "2026-02-01T00:00:00.000Z")?;
            Ok(t)
        })
        .await
        .unwrap();
    let c = login(&app.router).await;
    (app, c, t)
}

#[tokio::test]
async fn trash_list_excludes_restored_and_purged() {
    let (app, c, t) = trash_app().await;
    let b = call(&app, &c, "listTrash", "/trash", StatusCode::OK).await;
    assert_eq!(ids(&b), [t[4], t[1], t[0]], "newest first");
    assert_eq!(b["total"], 3);
    assert_eq!(b["total_size_bytes"], 155);
    assert_eq!(b["items"][2]["original_name"], "movie.mkv");
    assert!(b["items"][1]["original_name"].is_null());
}

#[tokio::test]
async fn trash_filters_sort_and_paging() {
    let (app, c, t) = trash_app().await;
    let list = |uri: &'static str| {
        let (app, c) = (&app, &c);
        async move { call(app, c, "listTrash", &format!("/trash{uri}"), StatusCode::OK).await }
    };
    let b = list("?kind=reject&kind=original").await;
    assert_eq!(ids(&b), [t[1], t[0]]);
    assert_eq!(b["total_size_bytes"], 155, "independent of filter");
    assert_eq!(ids(&list("?sort=added_at").await), [t[0], t[1], t[4]]);
    assert_eq!(ids(&list("?sort=size_bytes").await), [t[4], t[1], t[0]]);
    assert_eq!(ids(&list("?sort=-size_bytes").await), [t[0], t[1], t[4]]);
    assert_eq!(ids(&list("?sort=-added_at").await), [t[4], t[1], t[0]]);
    let p1 = list("?limit=2").await;
    assert_eq!(ids(&p1), [t[4], t[1]]);
    let cur = p1["next_cursor"].as_str().unwrap();
    let r = get(
        &app.router,
        &format!("/api/v1/trash?limit=2&cursor={cur}"),
        Some(&c),
    )
    .await;
    let p2 = check(&OpenApi::load(), "listTrash", &r, StatusCode::OK);
    assert_eq!(ids(&p2), [t[0]]);
    assert!(p2["next_cursor"].is_null());
}

#[tokio::test]
async fn trash_bad_requests_auth_and_empty() {
    let (app, c, _) = trash_app().await;
    for uri in [
        "/trash?kind=nope",
        "/trash?sort=nope",
        "/trash?limit=0",
        "/trash?cursor=%21",
    ] {
        call(&app, &c, "listTrash", uri, StatusCode::BAD_REQUEST).await;
    }
    for uri in ["/trash", "/trash/summary"] {
        let r = get(&app.router, &format!("/api/v1{uri}"), None).await;
        assert_problem(&r, StatusCode::UNAUTHORIZED);
    }
    let empty = test_app();
    let c = login(&empty.router).await;
    let b = call(&empty, &c, "listTrash", "/trash", StatusCode::OK).await;
    assert_eq!(
        (b["total"].as_u64(), b["total_size_bytes"].as_u64()),
        (Some(0), Some(0))
    );
    let b = call(
        &empty,
        &c,
        "getTrashSummary",
        "/trash/summary",
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["count"], 0);
    assert!(b["oldest_added_at"].is_null());
    assert!(b["by_kind"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn trash_summary() {
    let (app, c, _) = trash_app().await;
    let b = call(
        &app,
        &c,
        "getTrashSummary",
        "/trash/summary",
        StatusCode::OK,
    )
    .await;
    assert_eq!(b["count"], 3);
    assert_eq!(b["total_size_bytes"], 155);
    assert_eq!(b["oldest_added_at"], "2026-01-01T00:00:00.000Z");
    let kinds: Vec<_> = b["by_kind"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["discarded_duplicate", "original", "reject"]);
}
