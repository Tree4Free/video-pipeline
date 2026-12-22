//! Functions that scripts can call.
//!
//! Module and function names match the source scripts of video-downloader where both have them.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use reqwest::header::HeaderMap;
use rune::{ContextError, Module, Value};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};
use vp_catalog::artists;
use vp_catalog::external_data::{self, Entity, EntityKind};
use vp_catalog::videos::{self, VideoFilter};
use vp_core::VideoId;
use vp_core::ids::ArtistId;

use super::convert::{display, json_to_rune, rune_to_json};
use super::{host, time};
use crate::manifest::read_asset;
use crate::{entity, schema};

type R<T> = Result<T, String>;

pub fn install(context: &mut rune::Context) -> Result<(), ContextError> {
    for module in [
        http_module()?,
        graphql_module()?,
        catalog_module()?,
        json_module()?,
        log_module()?,
        time_module()?,
        url_module()?,
        regex_module()?,
        assets_module()?,
        util_module()?,
    ] {
        context.install(module)?;
    }
    Ok(())
}

// --- http ---------------------------------------------------------------------------------

/// Largest response body.
const MAX_BODY: usize = 32 * 1024 * 1024;
const DEFAULT_REQUEST_TIMEOUT: u64 = 30;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RequestOptions {
    method: Option<String>,
    url: String,
    headers: Map<String, Json>,
    query: Map<String, Json>,
    body: Option<String>,
    json: Option<Json>,
    form: Option<Map<String, Json>>,
    timeout_secs: Option<u64>,
}

struct Response {
    status: u16,
    url: String,
    headers: Map<String, Json>,
    body: String,
}

/// Header, query and form values may be numbers or booleans; `null` leaves the entry out.
fn pairs(map: &Map<String, Json>) -> Vec<(&str, String)> {
    map.iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| {
            let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
            (k.as_str(), text)
        })
        .collect()
}

fn header_json(headers: &HeaderMap) -> Map<String, Json> {
    headers
        .iter()
        .map(|(k, v)| {
            let value = String::from_utf8_lossy(v.as_bytes()).into_owned();
            (k.as_str().to_owned(), Json::String(value))
        })
        .collect()
}

/// An error with its causes; reqwest alone only says "error sending request".
fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    let mut text = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(c) = cause {
        text.push_str(&format!(": {c}"));
        cause = c.source();
    }
    text
}

fn execute(options: RequestOptions) -> R<Response> {
    let method = options.method.as_deref().unwrap_or("GET").to_uppercase();
    let client = host::with_run(|_, r| r.client.clone())?;
    let target = options.url.clone();
    let mut request = client
        .request(
            reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|_| format!("invalid HTTP method {method:?}"))?,
            &options.url,
        )
        .timeout(Duration::from_secs(
            options
                .timeout_secs
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT)
                .max(1),
        ));
    if !options.query.is_empty() {
        request = request.query(&pairs(&options.query));
    }
    if let Some(json) = &options.json {
        request = request.json(json);
    } else if let Some(form) = &options.form {
        request = request.form(&pairs(form));
    } else if let Some(body) = options.body {
        request = request.body(body);
    }
    for (name, value) in pairs(&options.headers) {
        request = request.header(name, value);
    }
    let started = std::time::Instant::now();
    let result = host::block_on(async move {
        let mut response = request.send().await.map_err(describe)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(describe)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err("the response is larger than 32 MB".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Response {
            status: response.status().as_u16(),
            url: response.url().to_string(),
            headers: header_json(response.headers()),
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    });
    let ms = started.elapsed().as_millis();
    match result {
        Ok(r) => {
            host::log(
                "debug",
                &format!("{method} {target} → {} ({ms} ms)", r.status),
            );
            Ok(r)
        }
        Err(e) => Err(format!("{method} {target} failed: {e}")),
    }
}

fn snippet(body: &str) -> String {
    body.chars().take(300).collect()
}

fn ensure_ok(r: Response) -> R<Response> {
    if (200..300).contains(&r.status) {
        Ok(r)
    } else {
        Err(format!(
            "HTTP {} for {}: {}",
            r.status,
            r.url,
            snippet(&r.body)
        ))
    }
}

fn parse_body(r: &Response) -> R<Json> {
    serde_json::from_str(&r.body)
        .map_err(|e| format!("{} did not return JSON ({e}): {}", r.url, snippet(&r.body)))
}

fn options<T: serde::de::DeserializeOwned>(value: &Value) -> R<T> {
    serde_json::from_value(rune_to_json(value)?).map_err(|e| format!("invalid options: {e}"))
}

fn http_get(url: &str) -> R<String> {
    let r = execute(RequestOptions {
        url: url.to_owned(),
        ..Default::default()
    })?;
    Ok(ensure_ok(r)?.body)
}

fn http_get_json(url: &str) -> R<Value> {
    let headers = [("accept".to_owned(), json!("application/json"))];
    let r = execute(RequestOptions {
        url: url.to_owned(),
        headers: headers.into_iter().collect(),
        ..Default::default()
    })?;
    json_to_rune(parse_body(&ensure_ok(r)?)?)
}

fn http_post_json(url: &str, payload: Value) -> R<Value> {
    let r = ensure_ok(execute(RequestOptions {
        method: Some("POST".into()),
        url: url.to_owned(),
        json: Some(rune_to_json(&payload)?),
        ..Default::default()
    })?)?;
    if r.body.trim().is_empty() {
        return json_to_rune(Json::Null);
    }
    json_to_rune(parse_body(&r)?)
}

fn http_request(opts: Value) -> R<Value> {
    let r = execute(options(&opts)?)?;
    json_to_rune(json!({
        "status": r.status,
        "ok": (200..300).contains(&r.status),
        "url": r.url,
        "headers": r.headers,
        "body": r.body,
    }))
}

fn http_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("http")?;
    m.function("get", http_get).build()?;
    m.function("get_json", http_get_json).build()?;
    m.function("post_json", http_post_json).build()?;
    m.function("request", http_request).build()?;
    Ok(m)
}

// --- graphql ------------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GraphqlOptions {
    url: String,
    query: String,
    variables: Json,
    operation_name: Option<String>,
    headers: Map<String, Json>,
    timeout_secs: Option<u64>,
}

struct GraphqlResponse {
    status: u16,
    data: Json,
    errors: Vec<Json>,
    extensions: Json,
}

fn graphql_send(options: GraphqlOptions) -> R<GraphqlResponse> {
    if options.query.trim().is_empty() {
        return Err("graphql: `query` is empty".into());
    }
    let mut payload = json!({"query": options.query});
    if !options.variables.is_null() {
        payload["variables"] = options.variables;
    }
    if let Some(name) = options.operation_name {
        payload["operationName"] = json!(name);
    }
    let mut headers = options.headers;
    if !headers.keys().any(|k| k.eq_ignore_ascii_case("accept")) {
        headers.insert(
            "accept".into(),
            json!("application/graphql-response+json, application/json;q=0.9"),
        );
    }
    let response = execute(RequestOptions {
        method: Some("POST".into()),
        url: options.url,
        headers,
        json: Some(payload),
        timeout_secs: options.timeout_secs,
        ..Default::default()
    })?;
    // Servers may answer a GraphQL error with status 4xx, so the body decides.
    let mut body = match parse_body(&response) {
        Ok(Json::Object(o)) if o.contains_key("data") || o.contains_key("errors") => o,
        _ => {
            return Err(format!(
                "HTTP {} for {}: not a GraphQL response: {}",
                response.status,
                response.url,
                snippet(&response.body)
            ));
        }
    };
    let errors = match body.remove("errors") {
        Some(Json::Array(e)) => e,
        None | Some(Json::Null) => Vec::new(),
        Some(other) => vec![other],
    };
    Ok(GraphqlResponse {
        status: response.status,
        data: body.remove("data").unwrap_or_default(),
        errors,
        extensions: body.remove("extensions").unwrap_or_default(),
    })
}

/// `message (at path.to.field)`
fn graphql_error(e: &Json) -> String {
    let message = e
        .get("message")
        .and_then(Json::as_str)
        .map_or_else(|| e.to_string(), str::to_owned);
    let path: Vec<String> = e
        .get("path")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|p| p.as_str().map_or_else(|| p.to_string(), str::to_owned))
        .collect();
    if path.is_empty() {
        message
    } else {
        format!("{message} (at {})", path.join("."))
    }
}

/// Runs a query or mutation and returns `data`. Any GraphQL error is an error.
fn graphql_execute(opts: Value) -> R<Value> {
    let r = graphql_send(options(&opts)?)?;
    if !r.errors.is_empty() {
        let messages: Vec<String> = r.errors.iter().map(graphql_error).collect();
        return Err(format!("GraphQL error: {}", messages.join("; ")));
    }
    if !(200..300).contains(&r.status) {
        return Err(format!("GraphQL request failed with HTTP {}", r.status));
    }
    json_to_rune(r.data)
}

/// Like [`graphql_execute`], but returns GraphQL errors next to partial data.
fn graphql_request(opts: Value) -> R<Value> {
    let r = graphql_send(options(&opts)?)?;
    json_to_rune(json!({
        "status": r.status,
        "data": r.data,
        "errors": r.errors,
        "extensions": r.extensions,
    }))
}

fn graphql_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("graphql")?;
    m.function("execute", graphql_execute).build()?;
    m.function("request", graphql_request).build()?;
    Ok(m)
}

// --- catalog ------------------------------------------------------------------------------

const DEFAULT_PAGE: usize = 100;
const MAX_PAGE: usize = 1000;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct VideoQuery {
    status: Option<String>,
    artist_id: Option<i64>,
    search: Option<String>,
    limit: Option<usize>,
    offset: usize,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ArtistQuery {
    search: Option<String>,
    limit: Option<usize>,
    offset: usize,
}

fn page(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE)
}

/// Runs `f` with the database connection, the extension id and its manifest.
fn with_db<T>(
    f: impl FnOnce(
        &rusqlite::Connection,
        &str,
        &crate::manifest::Manifest,
    ) -> Result<T, vp_catalog::DbError>,
) -> R<T> {
    host::with_run(|h, r| {
        r.db.call_blocking(|c| f(c, &h.extension_id, &r.manifest))
            .map_err(|e| e.to_string())
    })?
}

fn catalog_video(id: i64) -> R<Value> {
    json_to_rune(with_db(|c, ext, m| {
        entity::find_video(c, VideoId(id), ext, m)
    })?)
}

fn catalog_artist(id: i64) -> R<Value> {
    json_to_rune(with_db(|c, ext, m| {
        entity::find_artist(c, ArtistId(id), ext, m)
    })?)
}

fn catalog_videos(opts: Value) -> R<Value> {
    let q: VideoQuery = options(&opts)?;
    let filter = VideoFilter {
        status: q.status.map(|s| s.parse()).transpose()?,
        artist_id: q.artist_id.map(ArtistId),
        search: q.search.filter(|s| !s.trim().is_empty()),
        limit: page(q.limit),
        offset: q.offset,
    };
    json_to_rune(with_db(|c, ext, m| {
        videos::list(c, &filter)?
            .iter()
            .map(|v| entity::video(c, v, ext, m))
            .collect::<Result<Vec<_>, _>>()
            .map(Json::Array)
    })?)
}

fn catalog_artists(opts: Value) -> R<Value> {
    let q: ArtistQuery = options(&opts)?;
    let needle = artists::key(&q.search.unwrap_or_default());
    json_to_rune(with_db(|c, ext, m| {
        artists::list(c)?
            .iter()
            .filter(|a| {
                needle.is_empty()
                    || std::iter::once(&a.name)
                        .chain(&a.aliases)
                        .any(|n| artists::key(n).contains(&needle))
            })
            .skip(q.offset)
            .take(page(q.limit))
            .map(|a| entity::artist(c, a, ext, m))
            .collect::<Result<Vec<_>, _>>()
            .map(Json::Array)
    })?)
}

/// First video or artist on which this extension stored `value` under `key`.
fn find_by_data(kind: EntityKind, key: &str, value: &Value) -> R<Value> {
    let value = rune_to_json(value)?;
    json_to_rune(with_db(|c, ext, m| {
        let ids = external_data::find(c, kind, ext, key, &value)?;
        match (ids.first(), kind) {
            (None, _) => Ok(Json::Null),
            (Some(id), EntityKind::Video) => entity::find_video(c, VideoId(*id), ext, m),
            (Some(id), EntityKind::Artist) => entity::find_artist(c, ArtistId(*id), ext, m),
        }
    })?)
}

/// Stores this extension's data of an entity; with `merge`, keys that are not given stay.
/// `null` values are left out, so a script removes a key by setting it to `None`.
fn store_data(entity: Entity, data: &Value, merge: bool) -> R<()> {
    let Json::Object(new) = rune_to_json(data)? else {
        return Err("external data must be an object".into());
    };
    host::with_run(|h, r| {
        let ext = h.extension_id.as_str();
        r.db.call_blocking(|c| {
            let mut all = match external_data::get(c, entity, ext)? {
                Some(Json::Object(old)) if merge => old,
                _ => Map::new(),
            };
            all.extend(new);
            all.retain(|_, v| !v.is_null());
            let all = Json::Object(all);
            if let Some(s) = r.manifest.data_schema(entity.kind())
                && let Err(e) = schema::validate(s, &all)
            {
                return Ok(Err(format!(
                    "the data does not fit the {} schema: {e}",
                    entity.kind().as_str()
                )));
            }
            external_data::set(c, entity, ext, all.as_object().expect("built above"))?;
            Ok(Ok(()))
        })
        .map_err(|e| e.to_string())?
    })?
}

fn remove_data(entity: Entity) -> R<()> {
    with_db(|c, ext, _| external_data::remove(c, entity, ext))
}

fn catalog_module() -> Result<Module, ContextError> {
    let video = |id| Entity::Video(VideoId(id));
    let artist = |id| Entity::Artist(ArtistId(id));
    let mut m = Module::with_crate("catalog")?;
    m.function("video", catalog_video).build()?;
    m.function("artist", catalog_artist).build()?;
    m.function("videos", catalog_videos).build()?;
    m.function("artists", catalog_artists).build()?;
    m.function("find_video", |key: &str, value: Value| {
        find_by_data(EntityKind::Video, key, &value)
    })
    .build()?;
    m.function("find_artist", |key: &str, value: Value| {
        find_by_data(EntityKind::Artist, key, &value)
    })
    .build()?;
    m.function("set_video_data", move |id: i64, data: Value| {
        store_data(video(id), &data, false)
    })
    .build()?;
    m.function("update_video_data", move |id: i64, data: Value| {
        store_data(video(id), &data, true)
    })
    .build()?;
    m.function("remove_video_data", move |id: i64| remove_data(video(id)))
        .build()?;
    m.function("set_artist_data", move |id: i64, data: Value| {
        store_data(artist(id), &data, false)
    })
    .build()?;
    m.function("update_artist_data", move |id: i64, data: Value| {
        store_data(artist(id), &data, true)
    })
    .build()?;
    m.function("remove_artist_data", move |id: i64| remove_data(artist(id)))
        .build()?;
    Ok(m)
}

// --- json ---------------------------------------------------------------------------------

fn json_parse(s: &str) -> R<Value> {
    json_to_rune(serde_json::from_str(s).map_err(|e| format!("invalid JSON: {e}"))?)
}

fn json_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("json")?;
    m.function("parse", json_parse).build()?;
    m.function("stringify", |v: Value| -> R<String> {
        Ok(rune_to_json(&v)?.to_string())
    })
    .build()?;
    m.function("stringify_pretty", |v: Value| -> R<String> {
        serde_json::to_string_pretty(&rune_to_json(&v)?).map_err(|e| e.to_string())
    })
    .build()?;
    Ok(m)
}

// --- log ----------------------------------------------------------------------------------

fn log_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("log")?;
    m.function("debug", |v: Value| host::log("debug", &display(&v)))
        .build()?;
    m.function("info", |v: Value| host::log("info", &display(&v)))
        .build()?;
    m.function("warn", |v: Value| host::log("warn", &display(&v)))
        .build()?;
    m.function("error", |v: Value| host::log("error", &display(&v)))
        .build()?;
    Ok(m)
}

// --- time ---------------------------------------------------------------------------------

fn time_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("time")?;
    m.function("now", || time::fmt(chrono::Utc::now()))
        .build()?;
    m.function("now_unix", || chrono::Utc::now().timestamp())
        .build()?;
    m.function("from_unix", |s: i64| time::from_unix(s).map(time::fmt))
        .build()?;
    m.function("unix", |s: &str| time::parse(s).map(|t| t.timestamp()))
        .build()?;
    m.function("parse", |s: &str| time::parse(s).map(time::fmt))
        .build()?;
    m.function("format", time::format).build()?;
    m.function("add_seconds", |s: &str, n: i64| {
        time::parse(s)?
            .checked_add_signed(chrono::Duration::try_seconds(n)?)
            .map(time::fmt)
    })
    .build()?;
    m.function("age_days", |s: &str| {
        time::parse(s).map(|t| (chrono::Utc::now() - t).num_seconds() as f64 / 86_400.0)
    })
    .build()?;
    Ok(m)
}

// --- url ----------------------------------------------------------------------------------

fn parse_url(u: &str) -> R<url::Url> {
    url::Url::parse(u).map_err(|e| format!("invalid URL {u:?}: {e}"))
}

fn url_set_query_param(u: &str, key: &str, value: Value) -> R<String> {
    let mut parsed = parse_url(u)?;
    let mut all: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != key)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    all.push((key.to_owned(), display(&value)));
    parsed.query_pairs_mut().clear().extend_pairs(all);
    Ok(parsed.to_string())
}

fn url_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("url")?;
    m.function("join", |base: &str, rel: &str| -> R<String> {
        let joined = parse_url(base)?.join(rel);
        joined
            .map(|u| u.to_string())
            .map_err(|e| format!("cannot join {rel:?} to {base:?}: {e}"))
    })
    .build()?;
    m.function("encode", |s: &str| {
        url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>()
    })
    .build()?;
    m.function("query_param", |u: &str, key: &str| {
        let u = url::Url::parse(u).ok()?;
        let found = u.query_pairs().find(|(k, _)| k == key);
        found.map(|(_, v)| v.into_owned())
    })
    .build()?;
    m.function("set_query_param", url_set_query_param).build()?;
    Ok(m)
}

// --- regex --------------------------------------------------------------------------------

fn with_regex<T>(pattern: &str, f: impl FnOnce(&regex::Regex) -> T) -> R<T> {
    thread_local! {
        static CACHE: RefCell<HashMap<String, regex::Regex>> = RefCell::new(HashMap::new());
    }
    CACHE.with_borrow_mut(|cache| {
        if !cache.contains_key(pattern) {
            if cache.len() >= 256 {
                cache.clear();
            }
            let re = regex::Regex::new(pattern)
                .map_err(|e| format!("invalid regex {pattern:?}: {e}"))?;
            cache.insert(pattern.to_owned(), re);
        }
        Ok(f(&cache[pattern]))
    })
}

fn groups(c: regex::Captures<'_>) -> Vec<Option<String>> {
    c.iter().map(|m| m.map(|m| m.as_str().to_owned())).collect()
}

fn regex_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("regex")?;
    m.function("is_match", |p: &str, t: &str| {
        with_regex(p, |re| re.is_match(t))
    })
    .build()?;
    m.function("find", |p: &str, t: &str| {
        with_regex(p, |re| re.find(t).map(|m| m.as_str().to_owned()))
    })
    .build()?;
    m.function("find_all", |p: &str, t: &str| {
        with_regex(p, |re| {
            re.find_iter(t)
                .map(|m| m.as_str().to_owned())
                .collect::<Vec<_>>()
        })
    })
    .build()?;
    m.function("captures", |p: &str, t: &str| {
        with_regex(p, |re| re.captures(t).map(groups))
    })
    .build()?;
    m.function("replace_all", |p: &str, t: &str, rep: &str| {
        with_regex(p, |re| re.replace_all(t, rep).into_owned())
    })
    .build()?;
    Ok(m)
}

// --- assets -------------------------------------------------------------------------------

fn asset(name: &str) -> R<String> {
    let dir = host::with_host(|h| h.dir.clone())?;
    read_asset(&dir, name)
}

fn assets_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("assets")?;
    m.function("read", asset).build()?;
    m.function("read_json", |name: &str| json_parse(&asset(name)?))
        .build()?;
    Ok(m)
}

// --- util ---------------------------------------------------------------------------------

fn util_module() -> Result<Module, ContextError> {
    let mut m = Module::with_crate("util")?;
    m.function("sleep_ms", |ms: i64| {
        let duration = Duration::from_millis(ms.max(0) as u64);
        host::block_on(async move {
            tokio::time::sleep(duration).await;
            Ok(())
        })
    })
    .build()?;
    m.function("to_string", |v: Value| display(&v)).build()?;
    Ok(m)
}
