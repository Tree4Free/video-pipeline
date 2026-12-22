//! Extensions: overview, settings, script editor and runs, and the panels with actions and
//! external data on the video and artist pages.

use std::collections::HashMap;

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use vp_catalog::extensions::{self as repo, Run, RunState, TriggerKind};
use vp_catalog::external_data::{self, Entity};
use vp_core::VideoId;
use vp_core::ids::ArtistId;
use vp_extensions::{Action, ExtensionInfo, FileInfo, TEMPLATES, Target};

use super::{Layout, Notice, back, render};
use crate::forms::{self, Field, Input};
use crate::{WebError, WebState};

/// Schema for data of an extension that does not describe it: edited as one JSON object.
fn any_object() -> Value {
    json!({"type": "object"})
}

/// A button with its parameters.
#[derive(Debug)]
pub struct ActionForm {
    pub url: String,
    pub title: String,
    pub description: String,
    pub confirm: String,
    pub fields: Vec<Field>,
}

impl ActionForm {
    fn new(prefix: &str, action: &Action) -> Self {
        let defaults = vp_extensions::schema::with_defaults(&action.params, &Value::Null);
        let no_params = action.params["properties"]
            .as_object()
            .is_none_or(Map::is_empty);
        Self {
            url: format!("{prefix}/actions/{}", action.id),
            title: action.title.clone(),
            description: action.description.clone(),
            confirm: action.confirm.clone().unwrap_or_default(),
            fields: if no_params {
                Vec::new()
            } else {
                forms::fields(&action.params, &defaults)
            },
        }
    }
}

/// One extension on a video or artist page.
#[derive(Debug)]
pub struct Panel {
    pub id: String,
    pub name: String,
    /// The extension is installed.
    pub installed: bool,
    pub actions: Vec<ActionForm>,
    pub data_url: String,
    pub has_data: bool,
    /// Form with the external data; empty if there is none and none is described.
    pub fields: Vec<Field>,
}

fn entity_path(entity: Entity) -> String {
    match entity {
        Entity::Video(id) => format!("/videos/{id}"),
        Entity::Artist(id) => format!("/artists/{id}"),
    }
}

/// Panels of all extensions that have something to show for a video or artist.
pub async fn panels(state: &WebState, entity: Entity) -> Result<Vec<Panel>, WebError> {
    let mut data = state
        .db
        .call(move |c| external_data::all(c, entity))
        .await?;
    let target = match entity {
        Entity::Video(_) => Target::Video,
        Entity::Artist(_) => Target::Artist,
    };
    let panel = |id: &str, info: Option<&ExtensionInfo>, value: Option<Value>| {
        let base = format!("{}/extensions/{id}", entity_path(entity));
        let enabled = info.filter(|i| i.enabled);
        let manifest = info.and_then(|i| i.manifest.as_deref());
        let actions: Vec<ActionForm> = enabled
            .and(manifest)
            .into_iter()
            .flat_map(|m| &m.actions)
            .filter(|a| a.target == target)
            .map(|a| ActionForm::new(&base, a))
            .collect();
        let schema = manifest.and_then(|m| m.data_schema(entity.kind()));
        let fields = match (schema, &value) {
            (Some(s), v) if enabled.is_some() || v.is_some() => {
                forms::fields(s, v.as_ref().unwrap_or(&Value::Null))
            }
            (None, Some(v)) => forms::fields(&any_object(), v),
            _ => Vec::new(),
        };
        (!actions.is_empty() || !fields.is_empty()).then(|| Panel {
            id: id.to_owned(),
            name: info.map_or(id, |i| i.name()).to_owned(),
            installed: info.is_some_and(|i| i.installed),
            actions,
            data_url: format!("{base}/data"),
            has_data: value.is_some(),
            fields,
        })
    };
    let mut out = Vec::new();
    for info in state.extensions.list().await? {
        out.extend(panel(&info.id, Some(&info), data.remove(&info.id)));
    }
    // Data of extensions without settings and folder.
    for (id, value) in data {
        out.extend(panel(&id, None, Some(value)));
    }
    Ok(out)
}

/// A run in a table.
#[derive(Debug)]
pub struct RunLine {
    pub id: i64,
    pub extension: String,
    pub trigger: String,
    pub state: String,
    pub class: &'static str,
    pub message: String,
    pub time: String,
    pub video_id: Option<i64>,
    pub artist_id: Option<i64>,
    pub active: bool,
}

/// `2026-01-31 12:34:56` from a stored timestamp.
fn short_time(t: &str) -> String {
    t.get(..19).unwrap_or(t).replace('T', " ")
}

impl RunLine {
    fn new(r: &Run) -> Self {
        Self {
            id: r.id,
            extension: r.extension_id.clone(),
            trigger: match r.trigger {
                TriggerKind::Hook => r.name.clone(),
                t => format!("{} {}", t.as_str(), r.name),
            },
            state: match r.state {
                RunState::Queued if r.attempts > 0 => "waiting to retry".to_owned(),
                s => s.to_string(),
            },
            class: match r.state {
                RunState::Done => "bg-emerald-100 text-emerald-800",
                RunState::Failed => "bg-red-100 text-red-800",
                RunState::Cancelled => "bg-slate-200 text-slate-700",
                RunState::Queued | RunState::Running => "bg-sky-100 text-sky-800",
            },
            // The first line; the run's page has the rest.
            message: r
                .message
                .as_deref()
                .and_then(|m| m.lines().next())
                .unwrap_or_default()
                .to_owned(),
            time: short_time(r.started_at.as_deref().unwrap_or(&r.created_at)),
            video_id: r.video_id.map(|v| v.0),
            artist_id: r.artist_id.map(|a| a.0),
            active: r.state.is_active(),
        }
    }
}

async fn run_lines(
    state: &WebState,
    extension: Option<String>,
    limit: usize,
) -> Result<Vec<RunLine>, WebError> {
    let runs = state
        .db
        .call(move |c| repo::list_runs(c, extension.as_deref(), limit))
        .await?;
    Ok(runs.iter().map(RunLine::new).collect())
}

#[derive(Debug)]
pub struct Card {
    pub info: ExtensionInfo,
    pub actions: Vec<ActionForm>,
}

fn global_actions(info: &ExtensionInfo) -> Vec<ActionForm> {
    let manifest = info.manifest.as_deref().filter(|_| info.enabled);
    let prefix = format!("/extensions/{}", info.id);
    manifest
        .into_iter()
        .flat_map(|m| &m.actions)
        .filter(|a| a.target == Target::Global)
        .map(|a| ActionForm::new(&prefix, a))
        .collect()
}

#[derive(Template)]
#[template(path = "extensions.html")]
pub struct ListPage {
    pub layout: Layout,
    pub extensions: Vec<Card>,
    pub runs: Vec<RunLine>,
    pub templates: Vec<(&'static str, &'static str)>,
    pub dir: String,
    pub editor: bool,
}

pub async fn list(
    State(state): State<WebState>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/extensions", n.msg).await?;
    let extensions = state.extensions.list().await?;
    render(&ListPage {
        layout,
        extensions: extensions
            .into_iter()
            .map(|info| Card {
                actions: global_actions(&info),
                info,
            })
            .collect(),
        runs: run_lines(&state, None, 20).await?,
        templates: TEMPLATES.iter().map(|t| (t.id, t.title)).collect(),
        dir: state.extensions.dir().display().to_string(),
        editor: state.extension_editor,
    })
}

fn check_editor(state: &WebState) -> Result<(), WebError> {
    if state.extension_editor {
        Ok(())
    } else {
        Err(WebError::BadRequest(
            "editing extensions in the browser is switched off (VP_EXTENSION_EDITOR)".into(),
        ))
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateForm {
    pub id: String,
    pub template: String,
}

pub async fn create(
    State(state): State<WebState>,
    Form(form): Form<CreateForm>,
) -> Result<Response, WebError> {
    check_editor(&state)?;
    let id = form.id.trim();
    state.extensions.create(id, &form.template).await?;
    tracing::info!(extension = id, "extension created in the web UI");
    Ok(back(
        &format!("/extensions/{id}"),
        "Created. Fill in the settings and switch it on.",
    ))
}

/// A timer with the time of its next run.
#[derive(Debug)]
pub struct TimerLine {
    pub id: String,
    pub title: String,
    pub schedule: String,
    pub next: String,
}

#[derive(Template)]
#[template(path = "extension.html")]
pub struct DetailPage {
    pub layout: Layout,
    pub info: ExtensionInfo,
    pub problem: String,
    pub config: Vec<Field>,
    pub actions: Vec<ActionForm>,
    pub timers: Vec<TimerLine>,
    pub files: Vec<FileInfo>,
    pub runs: Vec<RunLine>,
    pub editor: bool,
}

pub async fn detail(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/extensions", n.msg).await?;
    let info = state.extensions.get(&id).await?;
    let files = if info.installed {
        state.extensions.files(&id).await?
    } else {
        Vec::new()
    };
    let mut config = Vec::new();
    let mut timers = Vec::new();
    if let Some(m) = info.manifest.clone() {
        let value = vp_extensions::schema::with_defaults(&m.config_schema, &info.config);
        if m.config_schema["properties"]
            .as_object()
            .is_some_and(|p| !p.is_empty())
        {
            config = forms::fields(&m.config_schema, &value);
        }
        let (enabled, key) = (info.enabled, id.clone());
        timers = state
            .db
            .call(move |c| {
                let now = chrono::Utc::now();
                m.timers
                    .iter()
                    .map(|t| {
                        let next = if enabled {
                            let last = repo::timer_last_run(c, &key, &t.id, now)?;
                            t.schedule.next(last).map(vp_catalog::time::fmt)
                        } else {
                            None
                        };
                        Ok(TimerLine {
                            id: t.id.clone(),
                            title: t.title.clone(),
                            schedule: t.schedule.to_string(),
                            next: next.map(|n| short_time(&n)).unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .await?;
    }
    render(&DetailPage {
        layout,
        problem: info.config_problem().unwrap_or_default(),
        actions: global_actions(&info),
        config,
        timers,
        files,
        runs: run_lines(&state, Some(id), 20).await?,
        editor: state.extension_editor,
        info,
    })
}

#[derive(Debug, Deserialize)]
pub struct EnableForm {
    pub enabled: bool,
}

pub async fn enable(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Form(form): Form<EnableForm>,
) -> Result<Response, WebError> {
    state.extensions.set_enabled(&id, form.enabled).await?;
    let msg = if form.enabled {
        "Switched on."
    } else {
        "Switched off."
    };
    Ok(back(&format!("/extensions/{id}"), msg))
}

pub async fn config(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let info = state.extensions.get(&id).await?;
    let manifest = info
        .manifest
        .as_ref()
        .ok_or_else(|| WebError::BadRequest("the script has an error; fix it first".into()))?;
    let config =
        forms::parse(&manifest.config_schema, &form, &info.config).map_err(WebError::BadRequest)?;
    state.extensions.save_config(&id, config).await?;
    tracing::info!(extension = %id, "extension settings changed in the web UI");
    Ok(back(&format!("/extensions/{id}"), "Settings saved."))
}

pub async fn forget(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    state.extensions.forget(&id).await?;
    Ok(back("/extensions", &format!("Removed the data of {id}.")))
}

/// Deletes the folder and everything stored for an extension.
pub async fn delete(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Result<Response, WebError> {
    check_editor(&state)?;
    state.extensions.delete(&id).await?;
    Ok(back("/extensions", &format!("Deleted {id}.")))
}

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    pub name: String,
    pub msg: Option<String>,
}

#[derive(Template)]
#[template(path = "extension_file.html")]
pub struct FilePage {
    pub layout: Layout,
    pub info: ExtensionInfo,
    pub name: String,
    pub text: String,
    pub rows: usize,
    pub editor: bool,
}

/// Editor for a file. A name that does not exist yet starts an empty file.
pub async fn file(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/extensions", query.msg).await?;
    let info = state.extensions.get(&id).await?;
    let text = match state.extensions.read_file(&id, &query.name).await {
        Ok(text) => text,
        Err(vp_extensions::ExtensionError::NotFound(_)) if info.installed => String::new(),
        Err(e) => return Err(e.into()),
    };
    render(&FilePage {
        layout,
        info,
        name: query.name,
        rows: (text.lines().count() + 3).clamp(12, 45),
        text,
        editor: state.extension_editor,
    })
}

#[derive(Debug, Deserialize)]
pub struct SaveFileForm {
    pub name: String,
    pub text: String,
}

pub async fn save_file(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Form(form): Form<SaveFileForm>,
) -> Result<Response, WebError> {
    check_editor(&state)?;
    state
        .extensions
        .write_file(&id, &form.name, form.text)
        .await?;
    tracing::info!(extension = %id, file = %form.name, "extension file changed in the web UI");
    let msg = match state.extensions.get(&id).await?.error {
        None => "Saved and loaded.",
        Some(_) => "Saved, but the extension has an error.",
    };
    let name = super::encode(&form.name);
    Ok(back(&format!("/extensions/{id}/files?name={name}"), msg))
}

/// Queues an action and shows its run.
async fn start_action(
    state: &WebState,
    entity: Option<Entity>,
    extension: &str,
    action: &str,
    form: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let info = state.extensions.get(extension).await?;
    let declared = info.manifest.as_ref().and_then(|m| m.action(action));
    let declared =
        declared.ok_or_else(|| WebError::NotFound(format!("action {extension}/{action}")))?;
    let params = if declared.params["properties"]
        .as_object()
        .is_some_and(|p| !p.is_empty())
    {
        forms::parse(&declared.params, form, &Value::Null).map_err(WebError::BadRequest)?
    } else {
        json!({})
    };
    let run = state
        .extensions
        .run_action(extension, action, entity, params)
        .await?;
    Ok(back(&format!("/extension-runs/{run}"), "Started."))
}

pub async fn global_action(
    State(state): State<WebState>,
    Path((id, action)): Path<(String, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    start_action(&state, None, &id, &action, &form).await
}

pub async fn video_action(
    State(state): State<WebState>,
    Path((id, extension, action)): Path<(i64, String, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let entity = Some(Entity::Video(VideoId(id)));
    start_action(&state, entity, &extension, &action, &form).await
}

pub async fn artist_action(
    State(state): State<WebState>,
    Path((id, extension, action)): Path<(i64, String, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    let entity = Some(Entity::Artist(ArtistId(id)));
    start_action(&state, entity, &extension, &action, &form).await
}

pub async fn timer(
    State(state): State<WebState>,
    Path((id, timer)): Path<(String, String)>,
) -> Result<Response, WebError> {
    let run = state.extensions.run_timer(&id, &timer).await?;
    Ok(back(&format!("/extension-runs/{run}"), "Started."))
}

/// Saves the external data form; the button `clear` removes the data.
async fn save_data(
    state: &WebState,
    entity: Entity,
    extension: &str,
    form: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let data = if form.contains_key("clear") {
        Map::new()
    } else {
        let info = state.extensions.get(extension).await.ok();
        let manifest = info.and_then(|i| i.manifest);
        let schema = manifest
            .as_ref()
            .and_then(|m| m.data_schema(entity.kind()))
            .cloned()
            .unwrap_or_else(any_object);
        let key = extension.to_owned();
        let old = state
            .db
            .call(move |c| external_data::get(c, entity, &key))
            .await?;
        match forms::parse(&schema, form, &old.unwrap_or_default()) {
            Ok(Value::Object(data)) => data,
            Ok(_) => Map::new(),
            Err(e) => return Err(WebError::BadRequest(e)),
        }
    };
    let msg = if data.is_empty() {
        "External data removed."
    } else {
        "External data saved."
    };
    state.extensions.save_data(entity, extension, data).await?;
    Ok(back(&entity_path(entity), msg))
}

pub async fn video_data(
    State(state): State<WebState>,
    Path((id, extension)): Path<(i64, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    save_data(&state, Entity::Video(VideoId(id)), &extension, &form).await
}

pub async fn artist_data(
    State(state): State<WebState>,
    Path((id, extension)): Path<(i64, String)>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Response, WebError> {
    save_data(&state, Entity::Artist(ArtistId(id)), &extension, &form).await
}

#[derive(Debug, Deserialize)]
pub struct LogLine {
    pub at: String,
    pub level: String,
    pub message: String,
}

#[derive(Template)]
#[template(path = "extension_run.html")]
pub struct RunPage {
    pub layout: Layout,
    pub run: RunLine,
    /// The whole message.
    pub message: String,
    pub failed: bool,
    pub payload: String,
    pub log: Vec<LogLine>,
}

pub async fn run(
    State(state): State<WebState>,
    Path(id): Path<i64>,
    Query(n): Query<Notice>,
) -> Result<Response, WebError> {
    let layout = Layout::new(&state, "/extensions", n.msg).await?;
    let run = state.db.call(move |c| repo::get_run(c, id)).await?;
    let mut log: Vec<LogLine> = serde_json::from_value(run.log.clone())?;
    for line in &mut log {
        line.at = line.at.get(11..23).unwrap_or(&line.at).to_owned();
    }
    let empty = run.payload.as_object().is_some_and(Map::is_empty);
    render(&RunPage {
        layout,
        run: RunLine::new(&run),
        failed: run.state == RunState::Failed || run.state == RunState::Queued,
        message: run.message.unwrap_or_default(),
        payload: if empty {
            String::new()
        } else {
            serde_json::to_string_pretty(&run.payload)?
        },
        log,
    })
}

pub async fn cancel(
    State(state): State<WebState>,
    Path(id): Path<i64>,
) -> Result<Response, WebError> {
    state.extensions.cancel(id).await?;
    Ok(back(&format!("/extension-runs/{id}"), "Cancelled."))
}
