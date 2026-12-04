//! Ende-zu-Ende: echtes Sorter-Binary gegen `nats-server` mit Temp-`/data` und einem
//! Catalog-Responder (#125). Ohne `nats-server` übersprungen (mit `VP_REQUIRE_NATS_SERVER=1` ein Fehler).
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use vp_common::generated::{
    CatalogArtistsListResponseV1, DuplicateResolveV1, RejectTrashV1, SortRequestedV1, TrashPurgeV1,
    TrashRestoreV1, VerifyCompletedV1,
};
use vp_common::nats::{EventContext, Publisher, Source, StreamSetup, ensure_streams};

/// Owns the sorter process: a panicking test must not leave `vp-sorter` running.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    /// Graceful stop (SIGTERM, then wait).
    fn stop(mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn(url: &str, storage: &std::path::Path) -> ChildGuard {
    ChildGuard(Some(
        Command::new(env!("CARGO_BIN_EXE_vp-sorter"))
            .env("VP_NATS_URL", url)
            .env("VP_INSTANCE", "e2e")
            .env("VP_STORAGE_ROOT", storage)
            .env("VP_HEARTBEAT_INTERVAL_S", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    ))
}

fn stop(child: ChildGuard) {
    child.stop();
}

fn verify_event(video_id: &str) -> VerifyCompletedV1 {
    let example: Value = serde_json::from_str(include_str!(
        "../../../schemas/examples/verify.completed.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["video_id"] = video_id.into();
    data["original_name"] = "Lena Muster - Sommerlied.mkv".into();
    data["path"] = format!("staging/{video_id}/out.mp4").into();
    data["original_path"] = format!("work/{video_id}/original.mkv").into();
    let obj = data.as_object_mut().unwrap();
    obj.remove("inbox_relpath");
    obj.remove("replaces_video_id");
    serde_json::from_value(data).unwrap()
}

#[tokio::test]
async fn verify_completed_places_file_trashes_original_and_emits_events() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    for (rel, content) in [
        (format!("staging/{id}/out.mp4"), "encoded"),
        (format!("work/{id}/original.mkv"), "original"),
    ] {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    // Catalog-Attrappe: Künstlerliste mit einem Eintrag.
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [{ "id": 1, "name": "Lena Muster", "aliases": [],
                              "match_key": "lena muster", "source": "import" }],
                "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let publisher = Publisher::new(client.clone(), Source::new("encoder", "e2e").unwrap());
    let verify = verify_event(id);
    publisher
        .publish(&verify, &EventContext::for_video(&verify.video_id))
        .await
        .unwrap();

    let mut types = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            let ty = env["type"].as_str().unwrap_or_default().to_owned();
            if ty.starts_with("sort.") || ty == "trash.added" {
                types.push(ty);
            }
            if types.iter().any(|t| t == "sort.completed")
                && types.iter().any(|t| t == "trash.added")
            {
                break;
            }
        }
    })
    .await;
    stop(child);
    result.unwrap_or_else(|_| panic!("keine Sort-Events innerhalb von 60 s: {types:?}"));

    assert!(
        dir.path()
            .join("library/jkl/Lena Muster/Sommerlied.mp4")
            .is_file(),
        "Datei fehlt in der Bibliothek"
    );
    assert!(!dir.path().join(format!("staging/{id}/out.mp4")).exists());
    assert!(
        dir.path()
            .join(format!("trash/{id}/original/original.mkv"))
            .is_file(),
        "Original nicht im Papierkorb"
    );
}

#[tokio::test]
async fn sort_requested_places_file_from_work_and_reports_sha256() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join(format!("work/{id}/original.mkv"));
    std::fs::create_dir_all(work.parent().unwrap()).unwrap();
    std::fs::write(&work, "original").unwrap();

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [{ "id": 1, "name": "Lena Muster", "aliases": [],
                              "match_key": "lena muster", "source": "import" }],
                "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let example: Value = serde_json::from_str(include_str!(
        "../../../schemas/examples/sort.requested.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["video_id"] = id.into();
    data["path"] = format!("work/{id}/original.mkv").into();
    data["original_name"] = "Lena Muster - Sommerlied.mkv".into();
    let obj = data.as_object_mut().unwrap();
    obj.remove("inbox_relpath");
    obj.remove("replaces_video_id");
    obj.remove("sha256");
    let request: SortRequestedV1 = serde_json::from_value(data).unwrap();
    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    publisher
        .publish(&request, &EventContext::for_video(&request.video_id))
        .await
        .unwrap();

    let done = next_of(&mut sub, "sort.completed").await;
    stop(child);
    assert_eq!(done["path"], "library/jkl/Lena Muster/Sommerlied.mkv");
    assert_eq!(done["remuxed"], false);
    // The example probe has PGS subtitles: the container stays and the video carries a warning.
    assert_eq!(done["warnings"][0]["code"], "REMUX_SKIPPED");
    assert!(
        done["warnings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("hdmv_pgs_subtitle")
    );
    // SHA-256 of "original"
    assert_eq!(
        done["sha256"],
        "0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5"
    );
    assert!(
        dir.path()
            .join("library/jkl/Lena Muster/Sommerlied.mkv")
            .is_file()
    );
    assert!(!work.exists());
    assert!(!dir.path().join("trash").exists());
}

#[tokio::test]
async fn reencode_verify_completed_replaces_library_file_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join(format!("work/{id}/original.mkv"));
    std::fs::create_dir_all(work.parent().unwrap()).unwrap();
    std::fs::write(&work, "original").unwrap();

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [{ "id": 1, "name": "Lena Muster", "aliases": [],
                              "match_key": "lena muster", "source": "import" }],
                "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let example: Value = serde_json::from_str(include_str!(
        "../../../schemas/examples/sort.requested.v1.json"
    ))
    .unwrap();
    let mut data = example["data"].clone();
    data["video_id"] = id.into();
    data["path"] = format!("work/{id}/original.mkv").into();
    data["original_name"] = "Lena Muster - Sommerlied.mkv".into();
    let obj = data.as_object_mut().unwrap();
    obj.remove("inbox_relpath");
    obj.remove("replaces_video_id");
    obj.remove("sha256");
    let request: SortRequestedV1 = serde_json::from_value(data).unwrap();
    let publisher = Publisher::new(client.clone(), Source::new("analyzer", "e2e").unwrap());
    publisher
        .publish(&request, &EventContext::for_video(&request.video_id))
        .await
        .unwrap();
    next_of(&mut sub, "sort.completed").await;

    // The encoder's result for the placed file: `source_sha256` = SHA-256 of "original".
    std::fs::write(dir.path().join(format!("staging/{id}/out.mp4")), "encoded").unwrap();
    let mut verify = verify_event(id);
    verify.source_sha256 = Some(
        "0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5"
            .try_into()
            .unwrap(),
    );
    publisher
        .publish(&verify, &EventContext::for_video(&verify.video_id))
        .await
        .unwrap();

    let trashed = next_of(&mut sub, "trash.added").await;
    let reencoded = next_of(&mut sub, "library.reencoded").await;
    stop(child);
    assert_eq!(trashed["kind"], "original");
    assert_eq!(
        trashed["original_path"],
        "library/jkl/Lena Muster/Sommerlied.mkv"
    );
    assert_eq!(reencoded["outcome"], "applied");
    assert_eq!(reencoded["path"], "library/jkl/Lena Muster/Sommerlied.mp4");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("library/jkl/Lena Muster/Sommerlied.mp4")).unwrap(),
        "encoded"
    );
    assert!(
        dir.path()
            .join(format!("trash/{id}/original/Sommerlied.mkv"))
            .is_file()
    );
}

/// Wartet auf das erste Event vom Typ `ty` und liefert dessen `data`.
async fn next_of(sub: &mut async_nats::Subscriber, ty: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            if env["type"] == ty {
                return env["data"].clone();
            }
        }
        panic!("subscription ended before {ty}");
    })
    .await
    .unwrap_or_else(|_| panic!("kein {ty} innerhalb von 60 s"))
}

#[tokio::test]
async fn new_artist_suggests_and_assign_moves_from_unorganized() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    for (rel, content) in [
        (format!("staging/{id}/out.mp4"), "encoded"),
        (format!("work/{id}/original.mkv"), "original"),
    ] {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    // Catalog-Attrappe: leere Künstlerliste, damit das Video in `_Unsortiert` landet.
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [], "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let encoder = Publisher::new(client.clone(), Source::new("encoder", "e2e").unwrap());
    let mut verify = verify_event(id);
    verify.original_name = "Lena Muster Winterlied.mkv".try_into().unwrap();
    encoder
        .publish(&verify, &EventContext::for_video(&verify.video_id))
        .await
        .unwrap();
    next_of(&mut sub, "sort.unorganized").await;

    // Neuer Künstler → Vorschlag, Datei bleibt in `_Unsortiert`.
    let catalog = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    let added: vp_common::generated::ArtistAddedV1 = serde_json::from_value(json!({
        "name": "Lena Muster", "match_key": "lena muster", "source": "import"
    }))
    .unwrap();
    catalog
        .publish(&added, &EventContext::default())
        .await
        .unwrap();
    let suggested = next_of(&mut sub, "sort.suggested").await;
    assert_eq!(suggested["video_id"], id);
    assert_eq!(suggested["artist"], "Lena Muster");
    assert!(
        dir.path()
            .join("library/_Unsortiert/Lena Muster Winterlied.mp4")
            .is_file()
    );

    // Bestätigung per `sort.assign` mit Titelkorrektur.
    let assign: vp_common::generated::SortAssignV1 = serde_json::from_value(json!({
        "video_id": id, "artist": "Lena Muster", "title": "Winterlied", "requested_by": "admin"
    }))
    .unwrap();
    catalog
        .publish(&assign, &EventContext::for_video(&assign.video_id))
        .await
        .unwrap();
    let done = next_of(&mut sub, "sort.completed").await;
    stop(child);
    assert_eq!(done["rule"], "manual");
    assert!(
        dir.path()
            .join("library/jkl/Lena Muster/Winterlied.mp4")
            .is_file()
    );
}

async fn next_event(sub: &mut async_nats::Subscriber, ty: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(msg) = sub.next().await {
            let env: Value = serde_json::from_slice(&msg.payload).unwrap_or_default();
            if env["type"] == ty {
                return env;
            }
        }
        panic!("subscription ended while waiting for {ty}");
    })
    .await
    .unwrap_or_else(|_| panic!("kein {ty} innerhalb von 60 s"))
}

/// Papierkorb Ende-zu-Ende (#40): Duplikat verwerfen → wiederherstellen → erneut verwerfen →
/// endgültig löschen. Verifizierbar erst mit `nats-server` (am 1.12.).
#[tokio::test]
async fn trash_discard_restore_and_purge_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let dup = dir.path().join(format!("duplicates/{id}/original.mkv"));
    std::fs::create_dir_all(dup.parent().unwrap()).unwrap();
    std::fs::write(&dup, "dup").unwrap();

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [], "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let publisher = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    let ctx = EventContext::default();
    let discard: DuplicateResolveV1 = serde_json::from_value(json!({
        "action": "discard", "existing_video_id": "01J9QH2B4C6D8E0F1G3H5J7K9M",
        "requested_by": "tester", "video_id": id
    }))
    .unwrap();
    publisher.publish(&discard, &ctx).await.unwrap();
    let added = next_event(&mut sub, "trash.added").await;
    let trash_id = added["data"]["trash_id"].as_str().unwrap().to_owned();
    assert!(!dup.exists());
    assert!(
        dir.path()
            .join(format!("trash/{id}/discarded_duplicate/original.mkv"))
            .is_file()
    );

    let restore: TrashRestoreV1 =
        serde_json::from_value(json!({ "requested_by": "tester", "trash_id": trash_id })).unwrap();
    publisher.publish(&restore, &ctx).await.unwrap();
    let restored = next_event(&mut sub, "trash.restored").await;
    assert_eq!(restored["data"]["trash_id"], trash_id.as_str());
    assert!(dup.is_file(), "Duplikat nicht zurückgekehrt");

    publisher.publish(&discard, &ctx).await.unwrap();
    let added = next_event(&mut sub, "trash.added").await;
    assert_ne!(added["data"]["trash_id"], trash_id.as_str());
    let purge: TrashPurgeV1 =
        serde_json::from_value(json!({ "requested_by": "tester", "all": true })).unwrap();
    publisher.publish(&purge, &ctx).await.unwrap();
    let purged = next_event(&mut sub, "trash.purged").await;
    assert_eq!(purged["data"]["trash_id"], added["data"]["trash_id"]);
    stop(child);
    assert!(!dir.path().join(format!("trash/{id}")).exists());
}

/// Running sorter with an artist-list responder; events are observed on `vp.>`.
struct Stack {
    _server: nats_server::NatsServer,
    dir: tempfile::TempDir,
    sub: async_nats::Subscriber,
    publisher: Publisher,
    child: ChildGuard,
}

async fn start_stack(server: nats_server::NatsServer, dir: tempfile::TempDir) -> Stack {
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [], "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();
    let child = spawn(&server.url(), dir.path());
    let publisher = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    Stack {
        _server: server,
        dir,
        sub,
        publisher,
        child,
    }
}

fn purge_cmd(value: Value) -> TrashPurgeV1 {
    let mut v = json!({ "requested_by": "tester" });
    v.as_object_mut()
        .unwrap()
        .extend(value.as_object().unwrap().clone());
    serde_json::from_value(v).unwrap()
}

/// Single purge of a reject entry (#363): `trash.purge { trash_ids }` removes the file and is
/// confirmed with `trash.purged`; purging the same ID again re-sends the confirmation.
#[tokio::test]
async fn trash_purge_single_file_entry_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let rel = format!("rejected/{id}/original.mkv");
    let file = dir.path().join(&rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "bad").unwrap();
    let mut st = start_stack(server, dir).await;
    let ctx = EventContext::default();
    let trash: RejectTrashV1 = serde_json::from_value(json!({
        "path": rel, "requested_by": "tester", "video_id": id
    }))
    .unwrap();
    st.publisher.publish(&trash, &ctx).await.unwrap();
    let added = next_event(&mut st.sub, "trash.added").await;
    let trash_id = added["data"]["trash_id"].as_str().unwrap().to_owned();
    let in_trash = st
        .dir
        .path()
        .join(format!("trash/{id}/reject/original.mkv"));
    assert!(in_trash.is_file());

    st.publisher
        .publish(&purge_cmd(json!({ "trash_ids": [trash_id] })), &ctx)
        .await
        .unwrap();
    let purged = next_event(&mut st.sub, "trash.purged").await;
    assert_eq!(purged["data"]["trash_id"], trash_id.as_str());
    assert_eq!(
        purged["data"]["path"],
        format!("trash/{id}/reject/original.mkv").as_str()
    );
    assert!(!in_trash.exists());
    assert!(!st.dir.path().join(format!("trash/{id}")).exists());
    stop(st.child);
}

/// "Delete all" with a reject entry and a discarded duplicate: both are confirmed, `trash/`
/// is empty apart from `.index`.
#[tokio::test]
async fn trash_purge_all_mixed_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let (rid, did) = ("01JD7W3K5Q8Z9X2M4N6P8R0T1V", "01JD7W3K5Q8Z9X2M4N6P8R0T2W");
    let dir = tempfile::tempdir().unwrap();
    let rel = format!("rejected/{rid}/original.mkv");
    let dup = dir.path().join(format!("duplicates/{did}/original.mkv"));
    for (path, body) in [(dir.path().join(&rel), "bad"), (dup, "dup")] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
    }
    let mut st = start_stack(server, dir).await;
    let ctx = EventContext::default();
    let trash: RejectTrashV1 = serde_json::from_value(json!({
        "path": rel, "requested_by": "tester", "video_id": rid
    }))
    .unwrap();
    st.publisher.publish(&trash, &ctx).await.unwrap();
    let a = next_event(&mut st.sub, "trash.added").await;
    let discard: DuplicateResolveV1 = serde_json::from_value(json!({
        "action": "discard", "existing_video_id": "01J9QH2B4C6D8E0F1G3H5J7K9M",
        "requested_by": "tester", "video_id": did
    }))
    .unwrap();
    st.publisher.publish(&discard, &ctx).await.unwrap();
    let b = next_event(&mut st.sub, "trash.added").await;
    let mut want = vec![
        a["data"]["trash_id"].as_str().unwrap().to_owned(),
        b["data"]["trash_id"].as_str().unwrap().to_owned(),
    ];
    want.sort();

    st.publisher
        .publish(&purge_cmd(json!({ "all": true })), &ctx)
        .await
        .unwrap();
    let mut got = vec![
        next_event(&mut st.sub, "trash.purged").await["data"]["trash_id"]
            .as_str()
            .unwrap()
            .to_owned(),
        next_event(&mut st.sub, "trash.purged").await["data"]["trash_id"]
            .as_str()
            .unwrap()
            .to_owned(),
    ];
    got.sort();
    assert_eq!(got, want);
    stop(st.child);
    let left: Vec<_> = std::fs::read_dir(st.dir.path().join("trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, [".index"]);
}

/// A second purge of the same ID sends `trash.purged` again with the original event ID, so a
/// catalog that missed the first confirmation catches up. Sent after the 120 s dedupe window
/// of the stream it would not be dropped; here the core subscription sees it either way.
#[tokio::test]
async fn trash_purge_already_purged_reemits_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let rel = format!("rejected/{id}/original.mkv");
    let file = dir.path().join(&rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "bad").unwrap();
    let mut st = start_stack(server, dir).await;
    let ctx = EventContext::default();
    let trash: RejectTrashV1 = serde_json::from_value(json!({
        "path": rel, "requested_by": "tester", "video_id": id
    }))
    .unwrap();
    st.publisher.publish(&trash, &ctx).await.unwrap();
    let added = next_event(&mut st.sub, "trash.added").await;
    let trash_id = added["data"]["trash_id"].as_str().unwrap().to_owned();
    let cmd = purge_cmd(json!({ "trash_ids": [trash_id] }));
    st.publisher.publish(&cmd, &ctx).await.unwrap();
    let first = next_event(&mut st.sub, "trash.purged").await;
    st.publisher
        .publish(&cmd, &EventContext::default())
        .await
        .unwrap();
    let second = next_event(&mut st.sub, "trash.purged").await;
    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["data"]["trash_id"], trash_id.as_str());
    stop(st.child);
}

/// Reject in den Papierkorb (#149) und zurück. Verifizierbar erst mit `nats-server` (am 1.12.).
#[tokio::test]
async fn reject_trash_and_restore_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    let rel = format!("rejected/{id}/original.mkv");
    let file = dir.path().join(&rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "bad").unwrap();

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();
    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [], "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let publisher = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    let ctx = EventContext::default();
    let trash: RejectTrashV1 = serde_json::from_value(json!({
        "path": rel, "requested_by": "tester", "video_id": id
    }))
    .unwrap();
    publisher.publish(&trash, &ctx).await.unwrap();
    let added = next_event(&mut sub, "trash.added").await;
    assert_eq!(added["data"]["kind"], "reject");
    assert_eq!(added["data"]["original_path"], rel.as_str());
    let trash_id = added["data"]["trash_id"].as_str().unwrap().to_owned();
    assert!(!file.exists());
    assert!(
        dir.path()
            .join(format!("trash/{id}/reject/original.mkv"))
            .is_file()
    );

    let restore: TrashRestoreV1 =
        serde_json::from_value(json!({ "requested_by": "tester", "trash_id": trash_id })).unwrap();
    publisher.publish(&restore, &ctx).await.unwrap();
    next_event(&mut sub, "trash.restored").await;
    stop(child);
    assert!(file.is_file(), "reject did not return to rejected/");
}

#[tokio::test]
async fn artist_renamed_moves_library_file_and_emits_library_moved() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    for (rel, content) in [
        (format!("staging/{id}/out.mp4"), "encoded"),
        (format!("work/{id}/original.mkv"), "original"),
    ] {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [{ "id": 1, "name": "Lena Muster", "aliases": [],
                              "match_key": "lena muster", "source": "import" }],
                "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let encoder = Publisher::new(client.clone(), Source::new("encoder", "e2e").unwrap());
    let verify = verify_event(id);
    encoder
        .publish(&verify, &EventContext::for_video(&verify.video_id))
        .await
        .unwrap();
    next_of(&mut sub, "sort.completed").await;

    let catalog = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    let renamed: vp_common::generated::ArtistRenamedV1 = serde_json::from_value(json!({
        "old_name": "Lena Muster", "new_name": "Zappa", "match_key": "zappa"
    }))
    .unwrap();
    catalog
        .publish(&renamed, &EventContext::default())
        .await
        .unwrap();
    let moved = next_of(&mut sub, "library.moved").await;
    stop(child);
    assert_eq!(moved["reason"], "artist_renamed");
    assert_eq!(moved["video_id"], id);
    assert_eq!(moved["to"], "library/wxyz/Zappa/Sommerlied.mp4");
    assert!(
        dir.path()
            .join("library/wxyz/Zappa/Sommerlied.mp4")
            .is_file()
    );
    assert!(
        !dir.path()
            .join("library/jkl/Lena Muster/Sommerlied.mp4")
            .exists()
    );
}

#[tokio::test]
async fn library_rename_moves_file_and_emits_library_moved_over_nats() {
    let Some(server) = nats_server::NatsServer::start() else {
        return;
    };
    let id = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    let dir = tempfile::tempdir().unwrap();
    for (rel, content) in [
        (format!("staging/{id}/out.mp4"), "encoded"),
        (format!("work/{id}/original.mkv"), "original"),
    ] {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    let client = async_nats::connect(server.url()).await.unwrap();
    let js = async_nats::jetstream::new(client.clone());
    ensure_streams(&js, StreamSetup::CreateOrUpdate)
        .await
        .unwrap();

    let mut list = client.subscribe("vp.catalog.artists.list").await.unwrap();
    let responder = client.clone();
    tokio::spawn(async move {
        while let Some(msg) = list.next().await {
            let resp: CatalogArtistsListResponseV1 = serde_json::from_value(json!({
                "artists": [{ "id": 1, "name": "Lena Muster", "aliases": [],
                              "match_key": "lena muster", "source": "import" }],
                "generated_at": "2026-12-01T10:00:00Z"
            }))
            .unwrap();
            if let Some(reply) = msg.reply {
                responder
                    .publish(reply, serde_json::to_vec(&resp).unwrap().into())
                    .await
                    .unwrap();
            }
        }
    });
    let mut sub = client.subscribe("vp.>").await.unwrap();
    client.flush().await.unwrap();

    let child = spawn(&server.url(), dir.path());
    let encoder = Publisher::new(client.clone(), Source::new("encoder", "e2e").unwrap());
    let verify = verify_event(id);
    encoder
        .publish(&verify, &EventContext::for_video(&verify.video_id))
        .await
        .unwrap();
    next_of(&mut sub, "sort.completed").await;

    let catalog = Publisher::new(client.clone(), Source::new("catalog", "e2e").unwrap());
    let rename: vp_common::generated::LibraryRenameV1 = serde_json::from_value(json!({
        "video_id": id, "title": "Winterlied", "requested_by": "admin"
    }))
    .unwrap();
    catalog
        .publish(&rename, &EventContext::for_video(&rename.video_id))
        .await
        .unwrap();
    let moved = next_of(&mut sub, "library.moved").await;
    stop(child);
    assert_eq!(moved["reason"], "rename");
    assert_eq!(moved["video_id"], id);
    assert_eq!(moved["artist"], "Lena Muster");
    assert_eq!(moved["title"], "Winterlied");
    assert_eq!(moved["to"], "library/jkl/Lena Muster/Winterlied.mp4");
    assert!(
        dir.path()
            .join("library/jkl/Lena Muster/Winterlied.mp4")
            .is_file()
    );
    assert!(
        !dir.path()
            .join("library/jkl/Lena Muster/Sommerlied.mp4")
            .exists()
    );
}
