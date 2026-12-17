//! Library import from the settings page: a preview (dry run) and the import itself, the same
//! as `vp-server import`. A run walks the whole library and can take a while, so it runs in the
//! background and the page polls its state.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use askama::Template;
use axum::extract::{Extension, Form, State};
use axum::response::Response;
use serde::Deserialize;
use vp_sorter::import::{ImportOptions, ImportReport, import_library};

use super::{back, render};
use crate::{WebError, WebState};

/// At most this many entries of each list are shown.
const SHOWN: usize = 200;

/// State of the latest import run, shared by the handlers.
#[derive(Debug, Clone, Default)]
pub struct ImportRunner {
    state: Arc<Mutex<RunState>>,
}

#[derive(Debug, Clone, Default)]
enum RunState {
    #[default]
    Idle,
    Running {
        dry_run: bool,
        started: Instant,
    },
    Done {
        dry_run: bool,
        elapsed: Duration,
        report: Box<ImportReport>,
    },
    Failed {
        dry_run: bool,
        error: String,
    },
}

impl ImportRunner {
    fn get(&self) -> RunState {
        self.state.lock().expect("import state").clone()
    }

    fn set(&self, s: RunState) {
        *self.state.lock().expect("import state") = s;
    }

    /// Marks a run as started; `false` if one is running already.
    fn try_start(&self, dry_run: bool) -> bool {
        let mut s = self.state.lock().expect("import state");
        if matches!(*s, RunState::Running { .. }) {
            return false;
        }
        *s = RunState::Running {
            dry_run,
            started: Instant::now(),
        };
        true
    }

    /// The import section of the settings page.
    pub fn view(&self) -> ImportView {
        let mut v = ImportView::default();
        match self.get() {
            RunState::Idle => {}
            RunState::Running { dry_run, started } => {
                v.running = true;
                v.dry_run = dry_run;
                v.seconds = started.elapsed().as_secs();
            }
            RunState::Failed { dry_run, error } => {
                v.dry_run = dry_run;
                v.error = error;
            }
            RunState::Done {
                dry_run,
                elapsed,
                report: r,
            } => {
                v.dry_run = dry_run;
                v.seconds = elapsed.as_secs();
                v.report = Some(ReportView {
                    found: r.found,
                    with_artist: r.with_artist,
                    unorganized: r.unorganized,
                    no_artist: r.no_artist,
                    imported: r.imported,
                    already_known: r.already_known,
                    other_files: r.other_files,
                    new_artist_count: r.new_artists.len(),
                    new_artists: r.new_artists.iter().take(SHOWN).cloned().collect(),
                    renamed_count: r.renamed.len(),
                    renamed: r.renamed.iter().take(SHOWN).cloned().collect(),
                    skipped_count: r.skipped.len(),
                    skipped: r.skipped.iter().take(SHOWN).cloned().collect(),
                });
            }
        }
        v
    }
}

/// What the template shows of the latest run.
#[derive(Debug, Default)]
pub struct ImportView {
    pub running: bool,
    pub dry_run: bool,
    pub seconds: u64,
    pub error: String,
    pub report: Option<ReportView>,
}

#[derive(Debug)]
pub struct ReportView {
    pub found: usize,
    pub with_artist: usize,
    pub unorganized: usize,
    pub no_artist: usize,
    pub imported: usize,
    pub already_known: usize,
    pub other_files: usize,
    pub new_artist_count: usize,
    pub new_artists: Vec<String>,
    pub renamed_count: usize,
    pub renamed: Vec<(String, String)>,
    pub skipped_count: usize,
    pub skipped: Vec<(String, String)>,
}

#[derive(Template)]
#[template(path = "import_section.html")]
pub struct ImportSection {
    pub library_import: ImportView,
}

/// The import section alone, polled while a run is in progress.
pub async fn status(Extension(runner): Extension<ImportRunner>) -> Result<Response, WebError> {
    render(&ImportSection {
        library_import: runner.view(),
    })
}

#[derive(Debug, Deserialize)]
pub struct StartForm {
    /// `preview` or `import`.
    pub mode: String,
}

/// Starts a preview or an import in the background.
pub async fn start(
    State(state): State<WebState>,
    Extension(runner): Extension<ImportRunner>,
    Form(form): Form<StartForm>,
) -> Result<Response, WebError> {
    let dry_run = match form.mode.as_str() {
        "preview" => true,
        "import" => false,
        other => return Err(WebError::BadRequest(format!("unknown import mode {other}"))),
    };
    if !runner.try_start(dry_run) {
        return Ok(back("/settings", "An import is already running."));
    }
    let (analyzer, sorter) = match state
        .db
        .call(|c| {
            Ok((
                vp_analyzer::settings::load(c)?,
                vp_sorter::settings::load(c)?,
            ))
        })
        .await
    {
        Ok(s) => s,
        Err(e) => {
            runner.set(RunState::Failed {
                dry_run,
                error: e.to_string(),
            });
            return Err(e.into());
        }
    };
    let options = ImportOptions {
        dry_run,
        extensions: analyzer.inbox.extensions.clone(),
    };
    tracing::info!(dry_run, "library import started in the web UI");
    tokio::spawn(async move {
        let started = Instant::now();
        let result = import_library(&state.db, &state.bus, &state.storage, &sorter, &options).await;
        runner.set(match result {
            Ok(report) => {
                tracing::info!(
                    dry_run,
                    found = report.found,
                    imported = report.imported,
                    already_known = report.already_known,
                    skipped = report.skipped.len(),
                    "library import finished"
                );
                RunState::Done {
                    dry_run,
                    elapsed: started.elapsed(),
                    report: Box::new(report),
                }
            }
            Err(e) => {
                tracing::warn!(dry_run, error = %e, "library import failed");
                RunState::Failed {
                    dry_run,
                    error: e.to_string(),
                }
            }
        });
    });
    let msg = if dry_run {
        "Preview started."
    } else {
        "Import started."
    };
    Ok(back("/settings", msg))
}
