//! Ende-zu-Ende: echtes Sorter-Binary gegen `nats-server` mit Temp-`/data` und einem
//! Catalog-Responder (#125). Ohne `nats-server` übersprungen (mit `VP_REQUIRE_NATS_SERVER=1` ein Fehler).
#![cfg(unix)]

#[path = "../../common/tests/support/nats_server.rs"]
mod nats_server;

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use vp_common::generated::{CatalogArtistsListResponseV1, VerifyCompletedV1};
use vp_common::nats::{EventContext, Publisher, Source, StreamSetup, ensure_streams};

fn spawn(url: &str, storage: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_vp-sorter"))
        .env("VP_NATS_URL", url)
        .env("VP_INSTANCE", "e2e")
        .env("VP_STORAGE_ROOT", storage)
        .env("VP_HEARTBEAT_INTERVAL_S", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap()
}

fn stop(mut child: Child) {
    let _ = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let _ = child.wait();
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
