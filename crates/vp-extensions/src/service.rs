//! Runs extensions: queue, timers, hooks and what the web UI needs.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use vp_catalog::extensions::{self as repo, ExtensionRow, NewRun, Run, RunState, TriggerKind};
use vp_catalog::external_data::{self, Entity};
use vp_catalog::{Db, DbError, artists, events, videos};
use vp_core::events::Event;

use crate::files::{self, FileInfo};
use crate::manifest::{Manifest, Target, valid_id};
use crate::registry::{Loaded, Registry};
use crate::script::Engine;
use crate::script::host::{self, HostCtx, RunCtx};
use crate::{ExtensionError, entity, schema};

/// Runs of different extensions at the same time.
const MAX_PARALLEL: usize = 4;
/// How often timers, retries and changed files are checked.
const TICK: Duration = Duration::from_secs(5);
/// How long deleting an extension waits for its cancelled run to stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// An extension as the web UI shows it.
#[derive(Debug, Clone)]
pub struct ExtensionInfo {
    pub id: String,
    /// `None` if the script never loaded or the folder is gone.
    pub manifest: Option<Arc<Manifest>>,
    /// Why the current files cannot be used.
    pub error: Option<String>,
    /// The folder exists.
    pub installed: bool,
    pub enabled: bool,
    /// Saved settings, without defaults.
    pub config: Value,
}

impl ExtensionInfo {
    pub fn name(&self) -> &str {
        self.manifest.as_ref().map_or(&self.id, |m| &m.name)
    }

    /// What is wrong with the saved settings.
    pub fn config_problem(&self) -> Option<String> {
        let m = self.manifest.as_ref()?;
        let config = schema::with_defaults(&m.config_schema, &self.config);
        schema::validate(&m.config_schema, &config).err()
    }
}

struct Inner {
    db: Db,
    registry: Registry,
    /// Cancellation of the runs in progress, by run id.
    running: Mutex<HashMap<i64, CancellationToken>>,
    wake: Notify,
}

/// The extension service. Cheap to clone.
#[derive(Clone)]
pub struct Extensions {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Extensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Extensions")
            .field("dir", &self.inner.registry.dir)
            .finish_non_exhaustive()
    }
}

impl Extensions {
    /// Loads the extensions below `dir`. Nothing runs before [`Extensions::run`].
    pub fn open(db: Db, dir: PathBuf) -> Result<Self, ExtensionError> {
        let engine = Engine::new().map_err(ExtensionError::Invalid)?;
        let registry = Registry::new(engine, dir);
        registry.scan();
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                registry,
                running: Mutex::default(),
                wake: Notify::new(),
            }),
        })
    }

    /// Folder with the extensions.
    pub fn dir(&self) -> &std::path::Path {
        &self.inner.registry.dir
    }

    // --- Listing and settings ---

    /// All extensions: installed ones and those that only have stored data.
    pub async fn list(&self) -> Result<Vec<ExtensionInfo>, ExtensionError> {
        let rows = self.inner.db.call(|c| repo::list(c)).await?;
        let mut rows: HashMap<String, ExtensionRow> =
            rows.into_iter().map(|r| (r.id.clone(), r)).collect();
        let entries = self.inner.registry.entries();
        let ids: BTreeSet<String> = entries.keys().chain(rows.keys()).cloned().collect();
        Ok(ids
            .into_iter()
            .map(|id| {
                let row = rows.remove(&id).unwrap_or_else(|| ExtensionRow::new(&id));
                let entry = entries.get(&id);
                ExtensionInfo {
                    installed: entry.is_some(),
                    manifest: entry
                        .and_then(|e| e.loaded.as_ref())
                        .map(|l| l.manifest.clone()),
                    error: entry.and_then(|e| e.error.clone()),
                    enabled: row.enabled,
                    config: row.config,
                    id,
                }
            })
            .collect())
    }

    pub async fn get(&self, id: &str) -> Result<ExtensionInfo, ExtensionError> {
        self.list()
            .await?
            .into_iter()
            .find(|e| e.id == id)
            .ok_or_else(|| ExtensionError::NotFound(format!("extension {id}")))
    }

    fn loaded(&self, id: &str) -> Result<Arc<Loaded>, ExtensionError> {
        let entry = self
            .inner
            .registry
            .entry(id)
            .ok_or_else(|| ExtensionError::NotFound(format!("extension {id}")))?;
        entry.loaded.ok_or_else(|| {
            ExtensionError::Invalid(format!("the script of {id} has an error; fix it first"))
        })
    }

    /// The loaded extension, if it is switched on.
    async fn enabled(&self, id: &str) -> Result<Arc<Loaded>, ExtensionError> {
        let loaded = self.loaded(id)?;
        let key = id.to_owned();
        if self
            .inner
            .db
            .call(move |c| repo::get(c, &key))
            .await?
            .enabled
        {
            Ok(loaded)
        } else {
            Err(ExtensionError::Invalid(format!(
                "{} is switched off",
                loaded.manifest.name
            )))
        }
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), ExtensionError> {
        let info = self.get(id).await?;
        if enabled {
            self.loaded(id)?;
            if let Some(problem) = info.config_problem() {
                return Err(ExtensionError::Invalid(format!(
                    "fill in the settings first: {problem}"
                )));
            }
        }
        let id = id.to_owned();
        tracing::info!(extension = %id, enabled, "extension switched");
        self.inner
            .db
            .call(move |c| repo::set_enabled(c, &id, enabled))
            .await?;
        self.inner.wake.notify_one();
        Ok(())
    }

    /// Checks the settings against the extension's schema and saves them.
    pub async fn save_config(&self, id: &str, config: Value) -> Result<(), ExtensionError> {
        let loaded = self.loaded(id)?;
        let s = &loaded.manifest.config_schema;
        schema::validate(s, &schema::with_defaults(s, &config)).map_err(ExtensionError::Invalid)?;
        let id = id.to_owned();
        self.inner
            .db
            .call(move |c| repo::set_config(c, &id, &config))
            .await?;
        Ok(())
    }

    /// Removes settings, runs and external data of an extension whose folder is gone.
    pub async fn forget(&self, id: &str) -> Result<(), ExtensionError> {
        if self.get(id).await?.installed {
            return Err(ExtensionError::Invalid(format!(
                "{id} is still installed; remove its folder first"
            )));
        }
        let id = id.to_owned();
        self.inner.db.call(move |c| repo::forget(c, &id)).await?;
        Ok(())
    }

    /// Switches an extension off, deletes its folder and removes everything stored for it.
    pub async fn delete(&self, id: &str) -> Result<(), ExtensionError> {
        if self.get(id).await?.installed {
            self.set_enabled(id, false).await?;
            self.stop_runs(id).await?;
            let folder = id.to_owned();
            self.with_files(move |dir| files::delete(dir, &folder))
                .await?;
        }
        self.forget(id).await?;
        tracing::info!(extension = id, "extension deleted");
        Ok(())
    }

    /// Cancels the runs in progress and waits for their end, so none stores data afterwards.
    async fn stop_runs(&self, id: &str) -> Result<(), ExtensionError> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            let key = id.to_owned();
            let running = self.inner.db.call(move |c| repo::running(c, &key)).await?;
            if running.is_empty() {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(ExtensionError::Invalid(format!(
                    "{id} is switched off, but a run is still stopping; delete it again in a moment"
                )));
            }
            // Repeated, because a run that just started may not be cancellable yet.
            for run in running {
                self.cancel(run).await?;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // --- Files ---

    /// Runs a blocking function on the extensions folder, then reloads what changed.
    async fn with_files<T: Send + 'static>(
        &self,
        f: impl FnOnce(&std::path::Path) -> Result<T, ExtensionError> + Send + 'static,
    ) -> Result<T, ExtensionError> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let result = f(&inner.registry.dir);
            inner.registry.scan();
            result
        })
        .await
        .map_err(|_| ExtensionError::Db(DbError::Join))?
    }

    pub async fn create(&self, id: &str, template: &str) -> Result<(), ExtensionError> {
        let (id, template) = (id.to_owned(), template.to_owned());
        self.with_files(move |dir| files::create(dir, &id, &template))
            .await
    }

    pub async fn files(&self, id: &str) -> Result<Vec<FileInfo>, ExtensionError> {
        let id = id.to_owned();
        self.with_files(move |dir| files::list(dir, &id)).await
    }

    pub async fn read_file(&self, id: &str, name: &str) -> Result<String, ExtensionError> {
        let (id, name) = (id.to_owned(), name.to_owned());
        self.with_files(move |dir| files::read(dir, &id, &name))
            .await
    }

    /// Saves a file, also when the extension does not load with it: the last version that
    /// worked stays in use, and the extension shows the error.
    pub async fn write_file(
        &self,
        id: &str,
        name: &str,
        text: String,
    ) -> Result<(), ExtensionError> {
        let (id, name) = (id.to_owned(), name.to_owned());
        self.with_files(move |dir| files::write(dir, &id, &name, &text))
            .await
    }

    // --- External data ---

    /// Stores external data that was edited by hand. An empty object removes it.
    pub async fn save_data(
        &self,
        entity: Entity,
        id: &str,
        data: Map<String, Value>,
    ) -> Result<(), ExtensionError> {
        if !valid_id(id) {
            return Err(ExtensionError::NotFound(format!("extension {id}")));
        }
        let data = Value::Object(data);
        let empty = data.as_object().is_some_and(Map::is_empty);
        if !empty
            && let Ok(loaded) = self.loaded(id)
            && let Some(s) = loaded.manifest.data_schema(entity.kind())
        {
            schema::validate(s, &data).map_err(ExtensionError::Invalid)?;
        }
        let id = id.to_owned();
        self.inner
            .db
            .call(move |c| match data {
                Value::Object(data) if !empty => external_data::set(c, entity, &id, &data),
                _ => external_data::remove(c, entity, &id),
            })
            .await?;
        Ok(())
    }

    // --- Runs ---

    /// Queues an action with parameters from the web UI. Returns the run's id.
    pub async fn run_action(
        &self,
        id: &str,
        action: &str,
        entity: Option<Entity>,
        params: Value,
    ) -> Result<i64, ExtensionError> {
        let loaded = self.enabled(id).await?;
        let action = loaded
            .manifest
            .action(action)
            .ok_or_else(|| ExtensionError::NotFound(format!("action {id}/{action}")))?;
        let (video_id, artist_id) = match (action.target, entity) {
            (Target::Global, None) => (None, None),
            (Target::Video, Some(Entity::Video(v))) => (Some(v), None),
            (Target::Artist, Some(Entity::Artist(a))) => (None, Some(a)),
            _ => {
                return Err(ExtensionError::Invalid(format!(
                    "the action {} does not work on this",
                    action.id
                )));
            }
        };
        let params = schema::with_defaults(&action.params, &params);
        schema::validate(&action.params, &params).map_err(ExtensionError::Invalid)?;
        let run = NewRun {
            extension_id: id.to_owned(),
            trigger: TriggerKind::Action,
            name: action.id.clone(),
            handler: action.handler.clone(),
            video_id,
            artist_id,
            payload: params,
        };
        let run_id = self
            .inner
            .db
            .call(move |c| {
                if let Some(v) = video_id {
                    videos::get(c, v)?;
                }
                if let Some(a) = artist_id {
                    artists::get(c, a)?;
                }
                repo::enqueue(c, &run)
            })
            .await?;
        self.inner.wake.notify_one();
        Ok(run_id)
    }

    /// Queues a timer now, outside its schedule.
    pub async fn run_timer(&self, id: &str, timer: &str) -> Result<i64, ExtensionError> {
        let loaded = self.enabled(id).await?;
        let timer = loaded
            .manifest
            .timer(timer)
            .ok_or_else(|| ExtensionError::NotFound(format!("timer {id}/{timer}")))?;
        let run = timer_run(id, &timer.id, &timer.handler);
        let run_id = self.inner.db.call(move |c| repo::enqueue(c, &run)).await?;
        self.inner.wake.notify_one();
        Ok(run_id)
    }

    /// Cancels a queued or running run.
    pub async fn cancel(&self, run_id: i64) -> Result<(), ExtensionError> {
        let queued = self
            .inner
            .db
            .call(move |c| repo::cancel_queued(c, run_id))
            .await?;
        if !queued && let Some(token) = lock(&self.inner.running).get(&run_id) {
            token.cancel();
        }
        Ok(())
    }

    /// Stores an event together with the runs of the extensions that listen to it.
    pub fn store_event(&self, conn: &rusqlite::Connection, event: &Event) -> Result<(), DbError> {
        if event.kind.is_transient() {
            return Ok(());
        }
        let tx = conn.unchecked_transaction()?;
        let mut listeners = Vec::new();
        if events::append(&tx, event)? {
            let kind = event.kind.type_name();
            for (id, entry) in self.inner.registry.entries() {
                if let Some(loaded) = entry.loaded
                    && let Some(handler) = loaded.manifest.hooks.get(&kind)
                    && repo::get(&tx, &id)?.enabled
                {
                    listeners.push((id, handler.clone()));
                }
            }
            repo::enqueue_hooks(&tx, event, &listeners)?;
        }
        tx.commit()?;
        if !listeners.is_empty() {
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    /// Starts queued runs and timers until `shutdown`.
    pub async fn run(self, shutdown: CancellationToken) {
        match self.inner.db.call(|c| repo::recover_interrupted(c)).await {
            Ok(0) => {}
            Ok(n) => tracing::warn!(runs = n, "extension runs were interrupted by the last stop"),
            Err(e) => tracing::error!(error = %e, "recovering extension runs failed"),
        }
        let mut tasks = JoinSet::new();
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => {
                    // Picks up files that were changed outside the web UI.
                    let _ = self.with_files(|_| Ok(())).await;
                    if let Err(e) = self.queue_due_timers().await {
                        tracing::error!(error = %e, "checking extension timers failed");
                    }
                }
                () = self.inner.wake.notified() => {}
                Some(_) = tasks.join_next() => {}
            }
            while tasks.len() < MAX_PARALLEL {
                match self.claim().await {
                    Ok(Some((run, loaded, row))) => {
                        let this = self.clone();
                        let shutdown = shutdown.clone();
                        tasks.spawn(async move { this.execute(run, loaded, row, shutdown).await });
                    }
                    Ok(None) => break,
                    Err(e) => {
                        tracing::error!(error = %e, "starting an extension run failed");
                        break;
                    }
                }
            }
        }
        while tasks.join_next().await.is_some() {}
    }

    /// Loaded extensions that are switched on.
    async fn active(&self) -> Result<HashMap<String, (Arc<Loaded>, ExtensionRow)>, DbError> {
        let rows = self.inner.db.call(|c| repo::list(c)).await?;
        Ok(rows
            .into_iter()
            .filter(|r| r.enabled)
            .filter_map(|r| {
                let loaded = self.inner.registry.entry(&r.id)?.loaded?;
                Some((r.id.clone(), (loaded, r)))
            })
            .collect())
    }

    async fn queue_due_timers(&self) -> Result<(), DbError> {
        let active = self.active().await?;
        self.inner
            .db
            .call(move |c| {
                let now = Utc::now();
                for (id, (loaded, _)) in &active {
                    for timer in &loaded.manifest.timers {
                        let last = repo::timer_last_run(c, id, &timer.id, now)?;
                        if !timer.schedule.next(last).is_some_and(|due| due <= now) {
                            continue;
                        }
                        repo::timer_ran(c, id, &timer.id, now)?;
                        // A run that takes longer than the interval is not queued twice.
                        if !repo::has_active_run(c, id, TriggerKind::Timer, &timer.id)? {
                            repo::enqueue(c, &timer_run(id, &timer.id, &timer.handler))?;
                        }
                    }
                }
                Ok(())
            })
            .await
    }

    async fn claim(&self) -> Result<Option<(Run, Arc<Loaded>, ExtensionRow)>, DbError> {
        let mut active = self.active().await?;
        if active.is_empty() {
            return Ok(None);
        }
        let ids: Vec<String> = active.keys().cloned().collect();
        let run = self
            .inner
            .db
            .call(move |c| repo::claim(c, &ids, Utc::now()))
            .await?;
        Ok(run.and_then(|run| {
            let (loaded, row) = active.remove(&run.extension_id)?;
            Some((run, loaded, row))
        }))
    }

    async fn execute(
        &self,
        run: Run,
        loaded: Arc<Loaded>,
        row: ExtensionRow,
        shutdown: CancellationToken,
    ) {
        let cancel = shutdown.child_token();
        lock(&self.inner.running).insert(run.id, cancel.clone());
        let (id, extension) = (run.id, run.extension_id.clone());
        let inner = self.inner.clone();
        let handle = Handle::current();
        let token = cancel.clone();
        let result = tokio::task::spawn_blocking(move || {
            run_script(&inner, &run, &loaded, &row, handle, token)
        })
        .await
        .unwrap_or_else(|_| Err("the run crashed; see the server log".to_owned()));
        lock(&self.inner.running).remove(&id);

        if result.is_err() && shutdown.is_cancelled() {
            // Stays `running`; the next start handles it as interrupted.
            return;
        }
        let (state, message) = match result {
            Ok(message) => (RunState::Done, message),
            Err(_) if cancel.is_cancelled() => (RunState::Cancelled, None),
            Err(e) => {
                tracing::warn!(%extension, run = id, error = %e, "extension run failed");
                (RunState::Failed, Some(e))
            }
        };
        let finished = self
            .inner
            .db
            .call(move |c| repo::finish(c, id, state, message.as_deref(), Utc::now()))
            .await;
        if let Err(e) = finished {
            tracing::error!(%extension, run = id, error = %e, "storing the run's result failed");
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn timer_run(extension_id: &str, timer: &str, handler: &str) -> NewRun {
    NewRun {
        extension_id: extension_id.to_owned(),
        trigger: TriggerKind::Timer,
        name: timer.to_owned(),
        handler: handler.to_owned(),
        video_id: None,
        artist_id: None,
        payload: json!({}),
    }
}

/// The `ctx` argument of a script function.
fn context(
    db: &Db,
    run: &Run,
    manifest: &Manifest,
    row: &ExtensionRow,
    config: &Value,
) -> Result<Value, DbError> {
    let id = run.extension_id.as_str();
    let (video, artist) = db.call_blocking(|c| {
        let video = match run.video_id {
            Some(v) => entity::find_video(c, v, id, manifest)?,
            None => Value::Null,
        };
        let artist = match run.artist_id {
            Some(a) => entity::find_artist(c, a, id, manifest)?,
            None => video.get("artist").cloned().unwrap_or_default(),
        };
        Ok((video, artist))
    })?;
    let (params, event) = match run.trigger {
        TriggerKind::Action => {
            let schema = manifest.action(&run.name).map(|a| &a.params);
            let params = match schema {
                Some(s) => schema::with_nulls(s, &run.payload),
                None => run.payload.clone(),
            };
            (params, Value::Null)
        }
        TriggerKind::Hook => (json!({}), run.payload.clone()),
        TriggerKind::Timer => (json!({}), Value::Null),
    };
    Ok(json!({
        "extension_id": id,
        "run_id": run.id,
        "attempt": run.attempts,
        "trigger": {"kind": run.trigger.as_str(), "name": run.name},
        "config": schema::with_nulls(&manifest.config_schema, config),
        "state": row.state,
        "params": params,
        "event": event,
        "video": video,
        "artist": artist,
    }))
}

/// Calls the script function of a run and stores its log and state. Returns the message.
fn run_script(
    inner: &Inner,
    run: &Run,
    loaded: &Loaded,
    row: &ExtensionRow,
    handle: Handle,
    cancel: CancellationToken,
) -> Result<Option<String>, String> {
    let manifest = &loaded.manifest;
    let config = schema::with_defaults(&manifest.config_schema, &row.config);
    schema::validate(&manifest.config_schema, &config)
        .map_err(|e| format!("the settings are incomplete: {e}"))?;
    let ctx =
        context(&inner.db, run, manifest, row, &config).map_err(|e| format!("database: {e}"))?;
    let secrets = schema::secrets(&manifest.config_schema, &config);
    let user_agent = manifest
        .user_agent
        .clone()
        .unwrap_or_else(|| concat!("video-pipeline/", env!("CARGO_PKG_VERSION")).to_owned());
    let client = reqwest::Client::builder()
        .user_agent(user_agent)
        .cookie_store(true)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP client: {e}"))?;
    let host_ctx = HostCtx::new(
        &run.extension_id,
        loaded.dir.clone(),
        Some(RunCtx {
            run_id: run.id,
            manifest: manifest.clone(),
            db: inner.db.clone(),
            client,
            handle,
            cancel,
            deadline: Instant::now() + manifest.timeout,
            secrets: secrets.clone(),
        }),
    );
    let engine = &inner.registry.engine;
    let (result, host_ctx) = host::with_installed(host_ctx, || {
        engine.call(&loaded.script, &run.handler, Some(ctx))
    });

    let log = json!(host_ctx.log);
    let result = result.and_then(Outcome::parse);
    let state = result.as_ref().ok().and_then(|o| o.state.clone());
    inner
        .db
        .call_blocking(|c| {
            repo::set_log(c, run.id, &log)?;
            match &state {
                Some(state) => repo::set_state(c, &run.extension_id, state),
                None => Ok(()),
            }
        })
        .map_err(|e| format!("database: {e}"))?;
    match result {
        Ok(o) => Ok(o.message.map(|m| host::redact(&m, &secrets))),
        Err(e) => Err(host::redact(&e, &secrets)),
    }
}

/// What a script function returns: nothing, a message, or `#{ message, state }`.
struct Outcome {
    message: Option<String>,
    state: Option<Value>,
}

impl Outcome {
    fn parse(value: Value) -> Result<Self, String> {
        let text = |v: Value| match v {
            Value::Null => None,
            Value::String(s) => Some(s),
            other => Some(other.to_string()),
        };
        match value {
            Value::Object(mut o) => {
                let message = o.remove("message").and_then(text);
                let state = o.remove("state").filter(|s| !s.is_null());
                match o.keys().next() {
                    Some(key) => Err(format!(
                        "unknown key {key:?} in the result; return a message or \
                         #{{ message, state }}"
                    )),
                    None => Ok(Self { message, state }),
                }
            }
            // `()` is an empty array in JSON.
            Value::Array(a) if a.is_empty() => Ok(Self {
                message: None,
                state: None,
            }),
            other => Ok(Self {
                message: text(other),
                state: None,
            }),
        }
    }
}
