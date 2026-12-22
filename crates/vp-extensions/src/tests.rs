//! Whole runs: script, host functions, queue, timers and hooks against a local HTTP server.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use vp_catalog::extensions::{self as repo, Run, RunState};
use vp_catalog::external_data::{self, Entity};
use vp_catalog::{Db, artists};
use vp_core::events::{Event, EventKind};
use vp_core::ids::ArtistId;

use crate::{ExtensionError, Extensions};

/// Requests the test server got: the authorization header and the body.
type Requests = Arc<Mutex<Vec<(String, Value)>>>;

/// Answers GraphQL queries for artists; the name "Broken" gives a GraphQL error.
async fn graphql(
    State(requests): State<Requests>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let auth = headers.get("authorization");
    let auth = auth.map(|h| h.to_str().unwrap().to_owned());
    let name = body["variables"]["name"].as_str().unwrap_or_default();
    let answer = match name {
        "Broken" => json!({
            "data": {"results": null},
            "errors": [{"message": "backend down", "path": ["results", 0]}],
        }),
        "Unknown" => json!({"data": {"results": []}}),
        name => json!({"data": {"results": [
            {"remote_id": format!("id-{name}"), "url": "https://x.org/1", "country": null, "tags": ["pop"]}
        ]}}),
    };
    requests
        .lock()
        .unwrap()
        .push((auth.unwrap_or_default(), body));
    Json(answer)
}

struct Fixture {
    _dir: tempfile::TempDir,
    ext: Extensions,
    db: Db,
    url: String,
    requests: Requests,
    shutdown: CancellationToken,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Fixture {
    /// Starts the service with the extensions that `setup` puts into the folder.
    async fn new(setup: impl FnOnce(&Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        setup(dir.path());
        let requests = Requests::default();
        let app = Router::new()
            .route("/graphql", post(graphql))
            .with_state(requests.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/graphql", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let db = Db::open_in_memory().unwrap();
        let ext = Extensions::open(db.clone(), dir.path().to_owned()).unwrap();
        let shutdown = CancellationToken::new();
        tokio::spawn(ext.clone().run(shutdown.clone()));
        Self {
            _dir: dir,
            ext,
            db,
            url,
            requests,
            shutdown,
        }
    }

    fn artist(&self, name: &str) -> ArtistId {
        self.db
            .call_blocking(|c| artists::find_or_create(c, name))
            .unwrap()
            .0
    }

    fn data(&self, id: ArtistId, ext: &str) -> Option<Value> {
        self.db
            .call_blocking(|c| external_data::get(c, Entity::Artist(id), ext))
            .unwrap()
    }

    fn runs(&self) -> Vec<Run> {
        self.db
            .call_blocking(|c| repo::list_runs(c, None, 50))
            .unwrap()
    }

    /// Waits until the run is no longer queued for the first time or running.
    async fn finished(&self, id: i64) -> Run {
        for _ in 0..500 {
            let run = self.db.call(move |c| repo::get_run(c, id)).await.unwrap();
            if !run.state.is_active() || (run.state == RunState::Queued && run.attempts > 0) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("run {id} did not finish");
    }
}

fn script(dir: &Path, id: &str, text: &str) {
    std::fs::create_dir_all(dir.join(id)).unwrap();
    std::fs::write(dir.join(id).join("extension.rn"), text).unwrap();
}

#[test]
fn templates_load() {
    let dir = tempfile::tempdir().unwrap();
    for t in &crate::TEMPLATES {
        crate::files::create(dir.path(), t.id, t.id).unwrap();
    }
    let ext = Extensions::open(Db::open_in_memory().unwrap(), dir.path().to_owned()).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let list = rt.block_on(ext.list()).unwrap();
    assert_eq!(list.len(), crate::TEMPLATES.len());
    for e in list {
        assert_eq!(e.error, None, "{}", e.id);
        assert!(e.manifest.is_some() && !e.enabled);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_results_become_external_data() {
    let f = Fixture::new(|d| crate::files::create(d, "meta", "graphql-metadata").unwrap()).await;
    let lena = f.artist("Lena");

    // Required settings are missing.
    let error = f.ext.set_enabled("meta", true).await.unwrap_err();
    assert!(error.to_string().contains("url"), "{error}");
    f.ext
        .save_config("meta", json!({"url": f.url, "token": "s3cret"}))
        .await
        .unwrap();
    let action = |artist, params| {
        f.ext.run_action(
            "meta",
            "lookup_artist",
            Some(Entity::Artist(artist)),
            params,
        )
    };
    assert!(matches!(
        action(lena, json!({})).await,
        Err(ExtensionError::Invalid(_))
    ));
    f.ext.set_enabled("meta", true).await.unwrap();

    let run = f.finished(action(lena, json!({})).await.unwrap()).await;
    assert_eq!(run.state, RunState::Done, "{run:?}");
    assert_eq!(run.message.as_deref(), Some("Found Lena"));
    let data = f.data(lena, "meta").unwrap();
    assert_eq!(data["remote_id"], "id-Lena");
    assert_eq!(data.get("country"), None, "null values are not stored");
    let (auth, body) = f.requests.lock().unwrap().remove(0);
    assert_eq!(auth, "Bearer s3cret");
    assert!(
        body["query"]
            .as_str()
            .unwrap()
            .starts_with("query FindArtist")
    );

    // With a parameter; GraphQL errors fail the run.
    let id = action(lena, json!({"name": "Broken"})).await.unwrap();
    let run = f.finished(id).await;
    assert_eq!(run.state, RunState::Failed);
    let message = run.message.unwrap();
    assert!(message.contains("backend down (at results.0)"), "{message}");
    assert!(action(lena, json!({"name": 5})).await.is_err());

    // The hook runs for new artists and the timer fills in the rest.
    let anna = f.artist("Anna");
    let event = Event::new(
        None,
        EventKind::ArtistAdded {
            artist_id: anna,
            name: "Anna".into(),
        },
    );
    f.db.call_blocking(|c| {
        f.ext.store_event(c, &event)?;
        // The same event again changes nothing.
        f.ext.store_event(c, &event)
    })
    .unwrap();
    let hooks: Vec<Run> = f
        .runs()
        .into_iter()
        .filter(|r| r.name == "artist_added")
        .collect();
    assert_eq!(hooks.len(), 1);
    assert_eq!(f.finished(hooks[0].id).await.state, RunState::Done);
    assert_eq!(f.data(anna, "meta").unwrap()["remote_id"], "id-Anna");
    let (bea, _) = (f.artist("Bea"), f.artist("Unknown"));
    let run = f
        .finished(f.ext.run_timer("meta", "nightly").await.unwrap())
        .await;
    assert_eq!(run.message.as_deref(), Some("Found 1 artist(s)"), "{run:?}");
    assert_eq!(f.data(bea, "meta").unwrap()["remote_id"], "id-Bea");
}

const TOOLS: &str = r#"
pub fn meta() {
    #{
        name: "Tools",
        timeout: "2s",
        config_schema: #{ "type": "object", properties: #{ key: #{ "type": "string", format: "password" } } },
        artist_schema: #{ "type": "object", properties: #{ n: #{ "type": "integer" } } },
        actions: [
            #{ id: "count" }, #{ id: "leak" }, #{ id: "nothing" }, #{ id: "slow" }, #{ id: "spin" },
            #{ id: "store", target: "artist" }, #{ id: "outside" },
        ],
    }
}
pub fn count(ctx) {
    let n = match ctx.state { None => 0, s => s.n };
    Ok(#{ message: `was ${n}`, state: #{ n: n + 1 } })
}
pub fn leak(ctx) {
    log::info(`key ${ctx.config.key}`);
    let r = http::get(`http://127.0.0.1:1/?key=${ctx.config.key}`);
    Err(`${ctx.config.key} failed`)
}
pub fn nothing(ctx) {}
pub fn slow(ctx) { util::sleep_ms(60000)?; }
pub fn spin(ctx) { loop {} }
pub fn store(ctx) {
    let id = ctx.artist.id;
    catalog::set_artist_data(id, #{ n: 1, other: "x" })?;
    catalog::update_artist_data(id, #{ n: 2, other: None })?;
    let found = catalog::find_artist("n", 2)?;
    log::info(`${found.name} ${found.data.n} ${found.external.tools.n}`);
    catalog::set_artist_data(id, #{ n: "wrong" })
}
pub fn outside(ctx) { assets::read("../../etc/passwd") }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn state_secrets_limits_and_schemas() {
    let f = Fixture::new(|d| script(d, "tools", TOOLS)).await;
    f.ext
        .save_config("tools", json!({"key": "hunter2"}))
        .await
        .unwrap();
    f.ext.set_enabled("tools", true).await.unwrap();
    let run = async |action: &str| {
        let id = f.ext.run_action("tools", action, None, json!({})).await;
        f.finished(id.unwrap()).await
    };

    assert_eq!(run("count").await.message.as_deref(), Some("was 0"));
    assert_eq!(run("count").await.message.as_deref(), Some("was 1"));
    let r = run("nothing").await;
    assert_eq!((r.state, r.message), (RunState::Done, None));

    let r = run("leak").await;
    assert_eq!(r.message.as_deref(), Some("*** failed"));
    assert!(r.log.to_string().contains("key ***"), "{}", r.log);
    assert!(!r.log.to_string().contains("hunter2"), "{}", r.log);

    let r = run("slow").await;
    assert_eq!(r.state, RunState::Failed);
    assert!(r.message.unwrap().contains("longer than 2 s"));
    let r = run("spin").await;
    assert_eq!(r.state, RunState::Failed);
    assert!(r.message.unwrap().contains("limited"));
    let r = run("outside").await;
    assert!(r.message.unwrap().contains("invalid asset path"));

    let lena = f.artist("Lena");
    let id = f
        .ext
        .run_action("tools", "store", Some(Entity::Artist(lena)), json!({}))
        .await
        .unwrap();
    let r = f.finished(id).await;
    assert!(r.message.unwrap().contains("artist schema: n: "));
    assert!(r.log.to_string().contains("Lena 2 2"), "{}", r.log);
    assert_eq!(f.data(lena, "tools"), Some(json!({"n": 2})));

    let id = f
        .ext
        .run_action("tools", "slow", None, json!({}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    f.ext.cancel(id).await.unwrap();
    assert_eq!(f.finished(id).await.state, RunState::Cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_edit_keeps_the_last_working_version() {
    let f = Fixture::new(|d| script(d, "tools", TOOLS)).await;
    f.ext.set_enabled("tools", true).await.unwrap();
    f.ext
        .write_file("tools", "extension.rn", "pub fn meta() { #{ name: }".into())
        .await
        .unwrap();
    let info = f.ext.get("tools").await.unwrap();
    assert!(info.error.is_some());
    assert_eq!(info.name(), "Tools");
    let id = f
        .ext
        .run_action("tools", "count", None, json!({}))
        .await
        .unwrap();
    assert_eq!(f.finished(id).await.state, RunState::Done);

    f.ext
        .write_file(
            "tools",
            "extension.rn",
            "pub fn meta() { #{ name: \"New\" } }".into(),
        )
        .await
        .unwrap();
    let info = f.ext.get("tools").await.unwrap();
    assert_eq!((info.name(), info.error.clone()), ("New", None));

    assert!(f.ext.forget("tools").await.is_err(), "still installed");
    std::fs::remove_dir_all(f.ext.dir().join("tools")).unwrap();
    let _ = f.ext.files("tools").await;
    f.ext.forget("tools").await.unwrap();
    assert!(f.ext.list().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn delete_stops_the_runs_and_removes_everything() {
    let f = Fixture::new(|d| {
        for id in ["doomed", "kept"] {
            script(
                d,
                id,
                r#"
pub fn meta() { #{ name: "X", actions: [#{ id: "slow" }], hooks: #{ artist_added: "slow" } } }
pub fn slow(ctx) { util::sleep_ms(60000)?; }
"#,
            );
        }
    })
    .await;
    let lena = f.artist("Lena");
    let value = json!({"a": 1});
    let data = value.as_object().unwrap();
    for id in ["doomed", "kept"] {
        f.db.call_blocking(|c| external_data::set(c, Entity::Artist(lena), id, data))
            .unwrap();
    }
    f.ext.set_enabled("doomed", true).await.unwrap();
    // One run in progress, one waiting for it.
    for _ in 0..2 {
        f.ext
            .run_action("doomed", "slow", None, json!({}))
            .await
            .unwrap();
    }
    for _ in 0..500 {
        if f.runs().iter().any(|r| r.state == RunState::Running) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(f.runs().iter().any(|r| r.state == RunState::Running));

    f.ext.delete("doomed").await.unwrap();
    assert!(!f.ext.dir().join("doomed").exists());
    let left = f.ext.list().await.unwrap();
    assert_eq!(left.iter().map(|e| &e.id).collect::<Vec<_>>(), ["kept"]);
    assert_eq!(f.runs(), []);
    assert_eq!(f.data(lena, "doomed"), None);
    assert_eq!(f.data(lena, "kept"), Some(value));
    assert!(matches!(
        f.ext.delete("doomed").await,
        Err(ExtensionError::NotFound(_))
    ));
}
