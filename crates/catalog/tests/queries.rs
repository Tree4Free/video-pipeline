//! Abfrage-Fachlogik (Issue #12) gegen eine echte SQLite-Datei, ohne NATS.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use vp_catalog::db::artists::{self, NewArtist};
use vp_catalog::db::frames::{self, PDQ_HASH_LEN, VpdqFrame};
use vp_catalog::db::videos::{self, EncodeStatus, MediaInfo, NewVideo, VideoStatus};
use vp_catalog::db::{self, Readers, Writer};
use vp_catalog::queries::{self, MAX_REPLY_BYTES, QueryError};

const BASE: &str = "https://schemas.video-pipeline.invalid/";
const TS: &str = "2026-01-01T00:00:00.000Z";

fn schemas_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
}

/// Validiert `value` gegen `schemas/queries/<name>.schema.json`.
fn assert_schema(name: &str, value: &Value) {
    let root = schemas_dir();
    let mut registry = jsonschema::Registry::new();
    for dir in ["defs", "queries"] {
        for e in std::fs::read_dir(root.join(dir)).unwrap() {
            let p = e.unwrap().path();
            let doc: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
            let rel = format!("{dir}/{}", p.file_name().unwrap().to_str().unwrap());
            registry = registry.add(format!("{BASE}{rel}"), doc).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    let v = jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": format!("{BASE}queries/{name}.schema.json") }))
        .unwrap();
    let errors: Vec<String> = v.iter_errors(value).map(|e| e.to_string()).collect();
    assert!(errors.is_empty(), "{name}: {errors:?}");
}

fn ulid(n: u64) -> String {
    ulid::Ulid::from(u128::from(n) + 1).to_string()
}

fn setup() -> (tempfile::TempDir, Writer, Readers) {
    let dir = tempfile::tempdir().unwrap();
    let (w, r) = db::open(dir.path().join("catalog.db"), 2).unwrap();
    (dir, w, r)
}

fn new_video(n: u64, status: VideoStatus) -> NewVideo {
    NewVideo {
        correlation_id: ulid(n),
        original_name: format!("v{n}.mkv"),
        origin: "manual".into(),
        origin_ref: None,
        status,
        sha256_original: format!("{n:064x}"),
        created_at: TS.into(),
    }
}

/// Legt `videos` Videos mit je `frames_each` Frames an (eine Transaktion).
fn fill(w: &Writer, videos_n: u64, frames_each: i64) {
    w.call_blocking(move |conn| {
        conn.execute_batch("BEGIN")?;
        for n in 0..videos_n {
            let id = videos::insert(conn, &new_video(n, VideoStatus::Hashed))?;
            let list: Vec<_> = (0..frames_each)
                .map(|f| VpdqFrame {
                    frame_number: f,
                    timestamp_s: f as f64 * 0.5,
                    quality: 90,
                    pdq_hash: [(n as u8).wrapping_add(f as u8); PDQ_HASH_LEN],
                })
                .collect();
            frames::insert_many(conn, id, &list)?;
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    })
    .unwrap();
}

fn export_all(readers: &Readers, max_frames: u64, videos_n: u64, frames_each: i64) {
    let mut cursor: Option<String> = None;
    let (mut next_video, mut next_frame, mut pages) = (0u64, 0i64, 0);
    loop {
        let body = json!({ "cursor": cursor, "max_frames": max_frames }).to_string();
        let bytes = readers
            .read_blocking(|c| {
                Ok(queries::dispatch("vp.catalog.hashes.export", body.as_bytes(), c).unwrap())
            })
            .unwrap();
        assert!(bytes.len() < MAX_REPLY_BYTES, "{} bytes", bytes.len());
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        if pages == 0 {
            assert_schema("catalog.hashes.export.response.v1", &page);
            assert_eq!(page["total_videos"], videos_n);
        }
        pages += 1;
        let list = page["videos"].as_array().unwrap();
        for (i, v) in list.iter().enumerate() {
            assert_eq!(v["video_id"], ulid(next_video));
            let frames = v["frames"].as_array().unwrap();
            for f in frames {
                assert_eq!(f["frame_number"], next_frame);
                next_frame += 1;
            }
            let last_of_page = i == list.len() - 1;
            if next_frame == frames_each {
                assert_eq!(v["complete"], true);
                (next_video, next_frame) = (next_video + 1, 0);
            } else {
                assert!(last_of_page, "incomplete video must end the page");
                assert_eq!(v["complete"], false);
            }
        }
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(
        (next_video, next_frame),
        (videos_n, 0),
        "all frames exactly once"
    );
}

#[test]
fn export_fifty_thousand_frames_all_pages() {
    let (_d, w, r) = setup();
    fill(&w, 50, 1000);
    export_all(&r, 7_000, 50, 1000);
}

#[test]
#[ignore = "1 Mio. Frames: nur im Release-Build sinnvoll"]
fn export_one_million_frames() {
    let (_d, w, r) = setup();
    fill(&w, 1000, 1000);
    export_all(&r, 20_000, 1000, 1000);
}

#[test]
fn video_get_fields() {
    let (_d, w, r) = setup();
    let vid = ulid(1);
    w.call_blocking(|conn| {
        let id = videos::insert(conn, &new_video(1, VideoStatus::Stored))?;
        let src = MediaInfo {
            container: Some("matroska".into()),
            video_codec: Some("h264".into()),
            audio_codecs: Some("aac, opus".into()),
            width: Some(1920),
            height: Some(1080),
            fps: Some(25.0),
            bit_depth: Some(8),
            size_bytes: Some(1000),
            bitrate: Some(500),
            audio_channels: Some(6),
            audio_bitrate: Some(384_000),
            video_bitrate: Some(4_488_000),
        };
        videos::set_source_info(conn, id, &src, Some("sdr"), Some(12.5), TS)?;
        let res = MediaInfo {
            video_codec: Some("av1".into()),
            audio_codecs: Some(r#"["opus"]"#.into()),
            ..Default::default()
        };
        let enc = videos::EncodeInfo {
            encode_profile: Some("av1_default".into()),
            ..Default::default()
        };
        videos::set_encode_result(conn, id, &res, &enc, TS)?;
        videos::set_stored(
            conn,
            id,
            Some("library/a/v1.mkv"),
            Some(&"b".repeat(64)),
            TS,
        )?;
        Ok(())
    })
    .unwrap();
    let body = json!({ "video_id": vid }).to_string();
    let bytes = r
        .read_blocking(|c| {
            Ok(queries::dispatch("vp.catalog.video.get", body.as_bytes(), c).unwrap())
        })
        .unwrap();
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_schema("catalog.video.get.response.v1", &v);
    assert_eq!(v["video_id"], vid);
    assert_eq!(v["status"], "STORED");
    assert_eq!(v["origin"], "manual");
    assert_eq!(v["source"]["audio_codecs"], json!(["aac", "opus"]));
    assert_eq!(v["source"]["hdr"], "sdr");
    assert_eq!(v["source"]["width"], 1920);
    assert_eq!(v["source"]["audio_channels"], 6);
    assert_eq!(v["source"]["audio_bitrate"], 384_000);
    assert_eq!(v["source"]["video_bitrate"], 4_488_000);
    assert_eq!(v["result"]["audio_codecs"], json!(["opus"]));
    for k in ["audio_channels", "audio_bitrate", "video_bitrate"] {
        assert!(v["result"].get(k).is_none(), "{k} is source-only");
    }
    assert_eq!(v["duration_s"], 12.5);
    assert_eq!(v["stored_path"], "library/a/v1.mkv");
    assert_eq!(v["sha256_stored"], "b".repeat(64));
    assert!(
        v.get("status_event_id").is_none(),
        "legacy row has no status_event_id"
    );
}

#[test]
fn video_get_status_event_id() {
    let (_d, w, r) = setup();
    let vid = ulid(1);
    let ev = ulid(77);
    let get = |r: &Readers| {
        let body = json!({ "video_id": vid }).to_string();
        let bytes = r
            .read_blocking(|c| {
                Ok(queries::dispatch("vp.catalog.video.get", body.as_bytes(), c).unwrap())
            })
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let ev2 = ev.clone();
    w.call_blocking(move |conn| {
        let id = videos::insert(conn, &new_video(1, VideoStatus::Ingested))?;
        videos::set_status(conn, id, VideoStatus::Probed, TS, Some(&ev2))?;
        Ok(())
    })
    .unwrap();
    let v = get(&r);
    assert_schema("catalog.video.get.response.v1", &v);
    assert_eq!(v["status_event_id"], json!(ev));

    // A corrupt value is omitted instead of failing the query.
    w.call_blocking(|conn| {
        conn.execute("UPDATE videos SET status_event_id = 'not-a-ulid'", [])?;
        Ok(())
    })
    .unwrap();
    let v = get(&r);
    assert_schema("catalog.video.get.response.v1", &v);
    assert!(v.get("status_event_id").is_none());
}

#[test]
fn video_get_encode_status() {
    let (_d, w, r) = setup();
    let vid = ulid(1);
    let ev = ulid(78);
    let get = |r: &Readers| {
        let body = json!({ "video_id": vid }).to_string();
        let bytes = r
            .read_blocking(|c| {
                Ok(queries::dispatch("vp.catalog.video.get", body.as_bytes(), c).unwrap())
            })
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    w.call_blocking(move |conn| {
        videos::insert(conn, &new_video(1, VideoStatus::Stored))?;
        Ok(())
    })
    .unwrap();
    let v = get(&r);
    assert_schema("catalog.video.get.response.v1", &v);
    assert_eq!(v["encode_status"], json!("NONE"));
    assert!(v.get("encode_status_event_id").is_none());

    let ev2 = ev.clone();
    w.call_blocking(move |conn| {
        let id = videos::get_by_correlation(conn, &ulid(1))?.unwrap().id;
        videos::set_encode_status(conn, id, EncodeStatus::Queued, None, TS, Some(&ev2))?;
        Ok(())
    })
    .unwrap();
    let v = get(&r);
    assert_schema("catalog.video.get.response.v1", &v);
    assert_eq!(v["encode_status"], json!("QUEUED"));
    assert_eq!(v["encode_status_event_id"], json!(ev));

    // A corrupt value is omitted instead of failing the query.
    w.call_blocking(|conn| {
        conn.execute("UPDATE videos SET encode_status_event_id = 'nope'", [])?;
        Ok(())
    })
    .unwrap();
    let v = get(&r);
    assert!(v.get("encode_status_event_id").is_none());
}

#[test]
fn video_get_drops_invalid_source_rates() {
    let (_d, w, r) = setup();
    w.call_blocking(|conn| {
        let id = videos::insert(conn, &new_video(1, VideoStatus::Probed))?;
        let src = MediaInfo {
            audio_channels: Some(0),
            audio_bitrate: Some(-1),
            video_bitrate: Some(-5),
            ..Default::default()
        };
        videos::set_source_info(conn, id, &src, None, None, TS)?;
        Ok(())
    })
    .unwrap();
    let body = json!({ "video_id": ulid(1) }).to_string();
    let v: Value = serde_json::from_slice(
        &r.read_blocking(|c| {
            Ok(queries::dispatch("vp.catalog.video.get", body.as_bytes(), c).unwrap())
        })
        .unwrap(),
    )
    .unwrap();
    assert_schema("catalog.video.get.response.v1", &v);
    for k in ["audio_channels", "audio_bitrate", "video_bitrate"] {
        assert!(v["source"].get(k).is_none(), "{k} must be dropped");
    }
}

#[test]
fn video_get_without_probe_has_minimal_source() {
    let (_d, w, r) = setup();
    w.call_blocking(|c| videos::insert(c, &new_video(1, VideoStatus::Ingested)).map(|_| ()))
        .unwrap();
    let body = json!({ "video_id": ulid(1) }).to_string();
    let v: Value = serde_json::from_slice(
        &r.read_blocking(|c| {
            Ok(queries::dispatch("vp.catalog.video.get", body.as_bytes(), c).unwrap())
        })
        .unwrap(),
    )
    .unwrap();
    assert_schema("catalog.video.get.response.v1", &v);
    assert!(v.get("result").is_none());
    assert_eq!(v["source"], json!({ "audio_codecs": [] }));
}

fn err(r: &Readers, subject: &str, body: &str) -> QueryError {
    r.read_blocking(|c| Ok(queries::dispatch(subject, body.as_bytes(), c).unwrap_err()))
        .unwrap()
}

#[test]
fn video_get_unknown_404() {
    let (_d, _w, r) = setup();
    let e = err(
        &r,
        "vp.catalog.video.get",
        &json!({ "video_id": ulid(9) }).to_string(),
    );
    assert_eq!(e.code(), 404);
}

#[test]
fn video_get_bad_ulid_400() {
    let (_d, _w, r) = setup();
    assert_eq!(
        err(&r, "vp.catalog.video.get", r#"{"video_id":"nope"}"#).code(),
        400
    );
    assert_eq!(err(&r, "vp.catalog.video.get", "{}").code(), 400);
}

fn add_artists(w: &Writer, n: u64, aliases: bool) {
    w.call_blocking(move |conn| {
        conn.execute_batch("BEGIN")?;
        for i in 0..n {
            let id = artists::insert(
                conn,
                &NewArtist {
                    name: format!("Artist Number {i:05}"),
                    match_key: format!("artist number {i:05}"),
                    source: "import".into(),
                    created_at: TS.into(),
                },
            )?;
            if aliases {
                artists::add_alias(conn, &format!("alias {i:05}"), id)?;
            }
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    })
    .unwrap();
}

fn artists_reply(r: &Readers) -> Vec<u8> {
    r.read_blocking(|c| Ok(queries::dispatch("vp.catalog.artists.list", b"{}", c).unwrap()))
        .unwrap()
}

#[test]
fn artists_list_with_aliases() {
    let (_d, w, r) = setup();
    add_artists(&w, 2, true);
    let v: Value = serde_json::from_slice(&artists_reply(&r)).unwrap();
    assert_schema("catalog.artists.list.response.v1", &v);
    let list = v["artists"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], "Artist Number 00000");
    assert_eq!(list[0]["aliases"], json!(["alias 00000"]));
    assert_eq!(list[0]["source"], "import");
}

#[test]
fn artists_list_size_20k() {
    let (_d, w, r) = setup();
    add_artists(&w, 20_000, true);
    let bytes = artists_reply(&r);
    assert!(bytes.len() < MAX_REPLY_BYTES, "{} bytes", bytes.len());
    let v: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["artists"].as_array().unwrap().len(), 20_000);
}

#[test]
fn responses_match_schemas() {
    let (_d, w, r) = setup();
    fill(&w, 3, 5);
    add_artists(&w, 1, false);
    let page = |b: &str| -> Value {
        serde_json::from_slice(
            &r.read_blocking(|c| {
                Ok(queries::dispatch("vp.catalog.hashes.export", b.as_bytes(), c).unwrap())
            })
            .unwrap(),
        )
        .unwrap()
    };
    // Erste Seite (mit Seitengrenze), Folgeseite und leere Anfrage.
    let first = page(r#"{"max_frames":7}"#);
    assert_schema("catalog.hashes.export.response.v1", &first);
    let c = first["next_cursor"].as_str().unwrap();
    assert_schema(
        "catalog.hashes.export.response.v1",
        &page(&json!({"cursor": c}).to_string()),
    );
    assert_schema("catalog.hashes.export.response.v1", &page(""));
    // Requests aus den Beispielen der Clients sind gültig gegen ihre Request-Schemas.
    assert_schema(
        "catalog.hashes.export.request.v1",
        &json!({"max_frames": 7}),
    );
}

#[test]
fn dispatch_errors() {
    let (_d, _w, r) = setup();
    let e = err(&r, "vp.catalog.nope", "{}");
    assert_eq!(e.code(), 404);
    let e = err(&r, "vp.catalog.video.get", "not json");
    assert_eq!(e.code(), 400);
    let h = e.headers();
    assert_eq!(h[0].0, "Nats-Service-Error");
    assert!(h[0].1.starts_with("bad request"));
    assert_eq!(h[1], ("Nats-Service-Error-Code", "400".to_owned()));
    let e = err(&r, "vp.catalog.hashes.export", r#"{"max_frames":50000}"#);
    assert_eq!(e.code(), 400);
    let h = QueryError::Internal("x".into()).headers();
    assert_eq!(h[1].1, "500");
}

#[test]
fn readers_are_independent_of_writer() {
    // Smoke: eine Abfrage blockiert den Writer nicht (WAL).
    let (_d, w, r) = setup();
    fill(&w, 2, 10);
    r.read_blocking(|c| {
        c.execute_batch("BEGIN")?;
        let _ = queries::dispatch("vp.catalog.artists.list", b"{}", c).unwrap();
        w.call_blocking(|c| videos::insert(c, &new_video(99, VideoStatus::Hashed)).map(|_| ()))
            .unwrap(); // Writer läuft währenddessen weiter (wirft nicht, blockiert nicht)
        c.execute_batch("COMMIT")?;
        Ok(())
    })
    .unwrap();
}
