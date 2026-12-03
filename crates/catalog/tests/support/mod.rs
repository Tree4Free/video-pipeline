//! Gemeinsame Testhilfen: Test-App, Login und Contract-Validierung gegen `docs/api/openapi.yaml`.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use vp_catalog::api::auth::{Auth, AuthConfig, Clock};
use vp_catalog::api::commands::{BoxFuture, CommandPublisher};
use vp_catalog::api::{self, AppState};
use vp_catalog::db::videos::SharedStuckPolicy;
use vp_catalog::db::{self, Writer};
use vp_catalog::thumbnails::{FrameExtractor, FrameFuture, ThumbnailService};
use vp_common::generated::Envelope;
use vp_common::nats::NatsError;
use vp_common::paths::StorageRoot;

pub const USER: &str = "admin";
pub const PASSWORD: &str = "correct horse";
pub const TTL: Duration = Duration::from_secs(3600);

/// Steuerbare Uhr für Rate-Limit- und Ablauf-Tests.
#[derive(Clone)]
pub struct TestClock(Arc<AtomicU64>);

impl TestClock {
    pub fn advance(&self, d: Duration) {
        self.0.fetch_add(d.as_secs(), Ordering::SeqCst);
    }

    fn as_clock(&self) -> Clock {
        let secs = Arc::clone(&self.0);
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(secs.load(Ordering::SeqCst)))
    }
}

/// Ersatz für ffmpeg: liefert ein Mini-JPEG und zählt die Aufrufe.
#[derive(Default)]
pub struct MockExtractor {
    pub calls: std::sync::atomic::AtomicUsize,
}

impl FrameExtractor for MockExtractor {
    fn extract<'a>(&'a self, _: &'a std::path::Path, _: f64, _: u32) -> FrameFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec![0xFF, 0xD8, 0xFF, 0xD9]) })
    }
}

/// Simuliert eine ffmpeg-Zeitüberschreitung.
pub struct TimeoutExtractor;

impl FrameExtractor for TimeoutExtractor {
    fn extract<'a>(&'a self, _: &'a std::path::Path, _: f64, _: u32) -> FrameFuture<'a> {
        Box::pin(async { Err(vp_catalog::thumbnails::ThumbError::Timeout) })
    }
}

/// Sammelt die veröffentlichten Umschläge `(subject, stream, envelope)`; kann Fehler simulieren.
pub struct MockPublisher {
    source: vp_common::nats::Source,
    pub sent: std::sync::Mutex<Vec<(String, Option<&'static str>, Envelope)>>,
    pub fail: std::sync::atomic::AtomicBool,
}

impl CommandPublisher for MockPublisher {
    fn source(&self) -> &vp_common::nats::Source {
        &self.source
    }

    fn publish(
        &self,
        subject: String,
        stream: Option<&'static str>,
        envelope: Envelope,
    ) -> BoxFuture<'_, Result<(), NatsError>> {
        Box::pin(async move {
            if self.fail.load(Ordering::SeqCst) {
                return Err(NatsError::Publish("mock: down".into()));
            }
            self.sent.lock().unwrap().push((subject, stream, envelope));
            Ok(())
        })
    }
}

impl MockPublisher {
    pub fn commands(&self) -> Vec<(String, Option<&'static str>, Envelope)> {
        self.sent.lock().unwrap().clone()
    }
}

trait DefaultWs {
    fn unwrap_or_default_ws(self) -> (api::ws::WsConfig, usize);
}

impl DefaultWs for Option<(api::ws::WsConfig, usize)> {
    fn unwrap_or_default_ws(self) -> (api::ws::WsConfig, usize) {
        self.unwrap_or_else(|| {
            (
                api::ws::WsConfig::default(),
                vp_catalog::live::events::DEFAULT_CAPACITY,
            )
        })
    }
}

pub struct TestApp {
    pub router: Router,
    pub writer: Writer,
    pub clock: TestClock,
    pub extractor: Arc<MockExtractor>,
    pub publisher: Arc<MockPublisher>,
    pub services: Arc<vp_catalog::live::services::ServiceRegistry>,
    pub progress: Arc<vp_catalog::live::progress::LiveProgress>,
    pub naming: vp_catalog::naming::SharedNaming,
    pub stuck_policy: vp_catalog::db::videos::SharedStuckPolicy,
    pub events: vp_catalog::live::events::EventBus,
    pub logs: vp_catalog::logs::LogBus,
    /// Same state the router uses (for components that run outside HTTP, e.g. the watchdog).
    pub state: AppState,
    /// KV bucket `vp-config` (in memory) behind the settings API.
    pub config_store: Arc<vp_catalog::settings::MemoryConfigStore>,
    _thumb_dir: tempfile::TempDir,
}

pub fn test_app() -> TestApp {
    build_app(None, None, None, None, None, None)
}

/// App with custom WebSocket timing and an event bus of `bus_capacity` messages.
pub fn test_app_with_ws(ws: api::ws::WsConfig, bus_capacity: usize) -> TestApp {
    build_app(None, None, None, None, Some((ws, bus_capacity)), None)
}

/// Like [`test_app_with_ws`], with a log bus of `log_capacity` records.
pub fn test_app_with_ws_logs(
    ws: api::ws::WsConfig,
    bus_capacity: usize,
    log_capacity: usize,
) -> TestApp {
    build_app_with_store(
        None,
        None,
        None,
        None,
        Some((ws, bus_capacity)),
        None,
        None,
        Some(log_capacity),
    )
}

pub fn test_app_with_web(web_dir: Option<std::path::PathBuf>) -> TestApp {
    build_app(web_dir, None, None, None, None, None)
}

/// App mit eigenem Command-Publisher (z. B. echtes NATS); `TestApp::publisher` bleibt leer.
pub fn test_app_with_commands(commands: Arc<dyn CommandPublisher>) -> TestApp {
    build_app(None, None, None, Some(commands), None, None)
}

/// App mit eigenem Client für die Matcher-Query „Erneut prüfen“ (z. B. `QueryRecheck<MockQueryClient>`).
pub fn test_app_with_recheck(recheck: Arc<dyn api::recheck::RecheckClient>) -> TestApp {
    build_app(None, None, None, None, None, Some(recheck))
}

/// App mit Medienwurzel `storage_root` für die Vorschaubilder.
pub fn test_app_with_storage(storage_root: &std::path::Path) -> TestApp {
    build_app(
        None,
        Some(StorageRoot::new(storage_root).unwrap()),
        None,
        None,
        None,
        None,
    )
}

/// Wie [`test_app_with_storage`], aber mit eigenem Extractor (`TestApp::extractor` zählt dann nicht).
pub fn test_app_with_storage_extractor(
    storage_root: &std::path::Path,
    extractor: Arc<dyn FrameExtractor>,
) -> TestApp {
    build_app(
        None,
        Some(StorageRoot::new(storage_root).unwrap()),
        Some(extractor),
        None,
        None,
        None,
    )
}

/// App whose settings store fails every access (no NATS): `503`.
pub fn test_app_without_config_store() -> TestApp {
    build_app_with_store(
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Arc::new(vp_catalog::settings::UnavailableStore)),
        None,
    )
}

fn build_app(
    web_dir: Option<std::path::PathBuf>,
    storage_root: Option<StorageRoot>,
    custom: Option<Arc<dyn FrameExtractor>>,
    commands: Option<Arc<dyn CommandPublisher>>,
    ws: Option<(api::ws::WsConfig, usize)>,
    recheck: Option<Arc<dyn api::recheck::RecheckClient>>,
) -> TestApp {
    build_app_with_store(
        web_dir,
        storage_root,
        custom,
        commands,
        ws,
        recheck,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_app_with_store(
    web_dir: Option<std::path::PathBuf>,
    storage_root: Option<StorageRoot>,
    custom: Option<Arc<dyn FrameExtractor>>,
    commands: Option<Arc<dyn CommandPublisher>>,
    ws: Option<(api::ws::WsConfig, usize)>,
    recheck: Option<Arc<dyn api::recheck::RecheckClient>>,
    store: Option<Arc<dyn vp_catalog::settings::ConfigStore>>,
    log_capacity: Option<usize>,
) -> TestApp {
    let memory_store = Arc::new(vp_catalog::settings::MemoryConfigStore::default());
    let config_store: Arc<dyn vp_catalog::settings::ConfigStore> =
        store.unwrap_or_else(|| memory_store.clone());
    let (ws, bus_capacity) = ws.unwrap_or_default_ws();
    let (writer, readers) = db::open_in_memory(2).unwrap();
    // Schwache Parameter, damit die Tests schnell bleiben; der Hash enthält sie selbst.
    let salt = SaltString::encode_b64(b"0123456789abcdef").unwrap();
    let hash = Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(8, 1, 1, None).unwrap(),
    )
    .hash_password(PASSWORD.as_bytes(), &salt)
    .unwrap()
    .to_string();
    let clock = TestClock(Arc::new(AtomicU64::new(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )));
    let auth = Auth::new(
        AuthConfig {
            user: USER.into(),
            password_hash: hash,
            ttl: TTL,
            secure_cookie: false,
        },
        clock.as_clock(),
    );
    let extractor = Arc::new(MockExtractor::default());
    let publisher = Arc::new(MockPublisher {
        source: vp_common::nats::Source::new("catalog", "testhost").unwrap(),
        sent: Default::default(),
        fail: Default::default(),
    });
    let thumb_dir = tempfile::tempdir().unwrap();
    let readers = Arc::new(readers);
    let live_clock: vp_catalog::live::Clock = {
        let c = clock.clone();
        Arc::new(move || UNIX_EPOCH + Duration::from_secs(c.0.load(Ordering::SeqCst)))
    };
    let services = Arc::new(vp_catalog::live::services::ServiceRegistry::new(
        live_clock.clone(),
        3.0,
    ));
    let progress = Arc::new(vp_catalog::live::progress::LiveProgress::new(
        readers.clone(),
        live_clock,
    ));
    let naming = vp_catalog::naming::SharedNaming::default();
    let stuck_policy = SharedStuckPolicy::default();
    let events = vp_catalog::live::events::EventBus::new(bus_capacity);
    let logs = log_capacity.map_or_else(
        vp_catalog::logs::LogBus::default,
        vp_catalog::logs::LogBus::new,
    );
    let state = AppState {
        readers,
        writer: writer.clone(),
        auth: Arc::new(auth),
        // Pretend the catalog has been up for an hour (the orphan check needs uptime).
        started_at: std::time::Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .unwrap_or_else(std::time::Instant::now),
        thumbnails: Arc::new(ThumbnailService::new(
            custom.unwrap_or_else(|| extractor.clone()),
            thumb_dir.path().to_owned(),
            storage_root,
        )),
        stuck_policy: stuck_policy.clone(),
        recheck: recheck.unwrap_or_else(|| Arc::new(api::recheck::NoNats)),
        progress: progress.clone(),
        services: services.clone(),
        commands: commands.unwrap_or_else(|| publisher.clone()),
        config_store: config_store.clone(),
        idempotency: Arc::default(),
        naming: naming.clone(),
        events: events.clone(),
        logs: logs.clone(),
        ws,
    };
    TestApp {
        router: api::router(state.clone(), web_dir),
        state,
        writer,
        clock,
        extractor,
        publisher,
        services,
        progress,
        naming,
        stuck_policy,
        events,
        logs,
        config_store: memory_store,
        _thumb_dir: thumb_dir,
    }
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

pub async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Resp {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let resp: Response<Body> = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = resp.into_parts();
    Resp {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes().to_vec(),
    }
}

pub async fn get(app: &Router, uri: &str, cookie: Option<&str>) -> Resp {
    send(app, Method::GET, uri, cookie, None).await
}

pub async fn post_login(app: &Router, user: &str, password: &str) -> Resp {
    send(
        app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(serde_json::json!({ "username": user, "password": password })),
    )
    .await
}

/// Meldet an und liefert den `Cookie`-Header-Wert (`vp_session=…`).
pub async fn login(app: &Router) -> String {
    let r = post_login(app, USER, PASSWORD).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    cookie_from(&r)
}

pub fn cookie_from(r: &Resp) -> String {
    r.header("set-cookie")
        .expect("Set-Cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// Die OpenAPI-Datei als JSON; prüft Antworten gegen das Response-Schema der Operation.
pub struct OpenApi {
    doc: Value,
}

const ROOT: &str = "https://openapi.invalid/root";

impl OpenApi {
    pub fn load() -> Self {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api/openapi.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        Self {
            doc: serde_yaml::from_str(&text).unwrap(),
        }
    }

    /// Alle `(Methode, Pfad, Operation)`.
    pub fn operations(&self) -> Vec<(String, String, &Value)> {
        let mut out = Vec::new();
        for (path, item) in self.doc["paths"].as_object().unwrap() {
            for (method, op) in item.as_object().unwrap() {
                if ["get", "post", "put", "patch", "delete"].contains(&method.as_str()) {
                    out.push((method.to_uppercase(), path.clone(), op));
                }
            }
        }
        out
    }

    fn find(&self, operation_id: &str) -> &Value {
        self.operations()
            .into_iter()
            .map(|(_, _, op)| op)
            .find(|op| op["operationId"] == operation_id)
            .unwrap_or_else(|| panic!("unknown operationId {operation_id}"))
    }

    /// Validiert `body` gegen das Schema der Antwort `status` der Operation.
    pub fn validate_response(&self, operation_id: &str, status: u16, body: &Value) {
        let op = self.find(operation_id);
        let mut resp = &op["responses"][status.to_string()];
        assert!(
            !resp.is_null(),
            "{operation_id}: status {status} not documented"
        );
        if let Some(r) = resp["$ref"].as_str() {
            resp = self.doc.pointer(r.trim_start_matches('#')).unwrap();
        }
        let content = resp["content"]
            .as_object()
            .unwrap_or_else(|| panic!("{operation_id}/{status}: no content documented"));
        let (_, media) = content
            .iter()
            .find(|(mt, _)| *mt == "application/json" || *mt == "application/problem+json")
            .expect("JSON media type");
        // Das Schema hängt unter einem Hilfsschlüssel am Dokument, damit
        // `#/components/schemas/*` relativ zur Wurzel aufgelöst wird.
        let mut root = self.doc.clone();
        root["x-schema"] = media["schema"].clone();
        let registry = jsonschema::Registry::new()
            .add(ROOT, root)
            .unwrap()
            .prepare()
            .unwrap();
        let validator = jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .with_registry(&registry)
            .build(&serde_json::json!({ "$ref": format!("{ROOT}#/x-schema") }))
            .unwrap();
        let errors: Vec<String> = validator
            .iter_errors(body)
            .map(|e| format!("{e} at {}", e.instance_path()))
            .collect();
        assert!(
            errors.is_empty(),
            "{operation_id} {status} violates the OpenAPI schema: {errors:#?}\n{body:#}"
        );
    }
}

/// Prüft Status und Contract in einem Schritt.
pub fn check(api: &OpenApi, operation_id: &str, r: &Resp, status: StatusCode) -> Value {
    assert_eq!(r.status, status, "{operation_id}: {}", r.text());
    let body = r.json();
    api.validate_response(operation_id, status.as_u16(), &body);
    body
}
// ───────────────────────────── Command-Validierung ─────────────────────────────

const SCHEMA_BASE: &str = "https://schemas.video-pipeline.invalid/";

fn collect_schemas(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            if p.file_name()
                .is_some_and(|n| n != "examples" && n != "tests")
            {
                collect_schemas(&p, out);
            }
        } else if p.to_string_lossy().ends_with(".schema.json") {
            out.push(p);
        }
    }
}

fn schema_validator(rel: &str) -> jsonschema::Validator {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas");
    let mut files = Vec::new();
    collect_schemas(&root, &mut files);
    let mut registry = jsonschema::Registry::new();
    for f in files {
        let r = f
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        registry = registry.add(format!("{SCHEMA_BASE}{r}"), doc).unwrap();
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::json!({ "$ref": format!("{SCHEMA_BASE}{rel}") }))
        .unwrap()
}

fn assert_schema(v: &jsonschema::Validator, what: &str, value: &Value) {
    let errors: Vec<String> = v
        .iter_errors(value)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{what}: {errors:#?}\n{value:#}");
}

/// Umschlag gegen `envelope.schema.json`, `data` gegen das Command-Schema (`commands/<type>.v1`).
pub fn assert_valid_command(subject: &str, env: &Envelope) {
    let v = serde_json::to_value(env).unwrap();
    assert_schema(&schema_validator("envelope.schema.json"), "envelope", &v);
    let ty = subject.strip_prefix("vp.").unwrap();
    assert_eq!(v["type"], ty);
    assert_schema(
        &schema_validator(&format!("commands/{ty}.v1.schema.json")),
        "command data",
        &v["data"],
    );
}

/// Umschlag gegen `envelope.schema.json`, `data` gegen das Event-Schema (`events/<type>.v1`).
pub fn assert_valid_event(env: &Envelope) {
    let v = serde_json::to_value(env).unwrap();
    assert_schema(&schema_validator("envelope.schema.json"), "envelope", &v);
    let ty = v["type"].as_str().unwrap().to_owned();
    assert_schema(
        &schema_validator(&format!("events/{ty}.v1.schema.json")),
        "event data",
        &v["data"],
    );
}

/// Nur ein Problem-JSON (für Statuscodes, die die OpenAPI nicht dokumentiert: 501/503).
pub fn assert_problem(r: &Resp, status: StatusCode) -> Value {
    assert_eq!(r.status, status, "{}", r.text());
    assert_eq!(r.header("content-type"), Some("application/problem+json"));
    let b = r.json();
    assert_eq!(b["status"], status.as_u16());
    assert!(b["title"].is_string());
    b
}
