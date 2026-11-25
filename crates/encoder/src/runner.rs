//! Ausführung eines [`EncodePlan`]: Prozesse starten und per Pipe verbinden,
//! Fortschritt lesen, sauber abbrechen, stderr-Auszug für Fehlermeldungen.
//!
//! Die Ausführung liegt hinter [`ProcessRunner`], damit Job-Logik ohne echte
//! Prozesse getestet werden kann. [`TokioProcessRunner`] ist die echte
//! Implementierung.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;

use serde::Serialize;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};

use crate::plan::{EncodePlan, ProgressSource, Step, Tool};
use crate::profile::ToolPaths;
use crate::progress::{FfmpegProgressParser, StepProgress, SvtAv1ProgressParser};

/// Anzahl der stderr-Zeilen, die je Prozess für Fehlermeldungen behalten werden.
pub const DEFAULT_STDERR_TAIL_LINES: usize = 20;
const MAX_LINE_CHARS: usize = 500;

/// Abbruchsignal für laufende Schritte. Klonbar; `cancel()` wirkt auf alle Klone.
#[derive(Debug, Clone)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self {
            tx: Arc::new(watch::channel(false).0),
        }
    }

    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Wartet, bis [`Self::cancel`] aufgerufen wurde.
    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        // Fehler nur, wenn der Sender fehlt – unmöglich, solange `self` lebt.
        let _ = rx.wait_for(|c| *c).await;
    }
}

/// Fehlgeschlagener Prozess innerhalb eines Schritts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcessFailure {
    pub tool: Tool,
    /// Exit-Code; `None` bei Beendigung durch ein Signal.
    pub exit_code: Option<i32>,
    /// Letzte Zeilen von stderr.
    pub stderr_tail: String,
}

impl fmt::Display for ProcessFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.exit_code {
            Some(code) => write!(f, "{} endete mit Code {code}", self.tool.name())?,
            None => write!(f, "{} wurde durch ein Signal beendet", self.tool.name())?,
        }
        if !self.stderr_tail.is_empty() {
            write!(f, ": {}", self.stderr_tail)?;
        }
        Ok(())
    }
}

/// Fehler bei der Ausführung.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("{tool} konnte nicht gestartet werden: {source}")]
    Spawn {
        tool: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("Schritt `{step}` fehlgeschlagen: {}", join_failures(.failures))]
    Failed {
        step: String,
        failures: Vec<ProcessFailure>,
    },
    #[error("abgebrochen")]
    Cancelled,
    #[error("Ein-/Ausgabefehler: {0}")]
    Io(#[from] io::Error),
    #[error("ungültiger Schritt: {0}")]
    InvalidStep(String),
}

impl RunError {
    /// Kurzer Auszug für `rejects.reason_detail` (5.2).
    pub fn detail(&self) -> String {
        self.to_string()
    }
}

fn join_failures(f: &[ProcessFailure]) -> String {
    f.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Gesamtfortschritt eines Plans.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlanProgress {
    pub step_index: usize,
    pub step_count: usize,
    pub step_label: String,
    pub step: StepProgress,
    /// Gesamtanteil 0.0–1.0 über alle Schritte (gewichtet), falls bekannt.
    pub overall: Option<f64>,
}

/// Führt einzelne Schritte aus. In Tests durch eine Attrappe ersetzbar.
pub trait ProcessRunner: Sync {
    fn run_step<'a>(
        &'a self,
        step: &'a Step,
        on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
        cancel: &'a CancelToken,
    ) -> impl Future<Output = Result<(), RunError>> + Send + 'a;
}

/// Führt alle Schritte eines Plans nacheinander aus.
pub async fn execute_plan<R: ProcessRunner>(
    runner: &R,
    plan: &EncodePlan,
    on_progress: &mut (dyn FnMut(PlanProgress) + Send),
    cancel: &CancelToken,
) -> Result<(), RunError> {
    let total_weight: f64 = plan.steps.iter().map(|s| s.weight.max(0.0)).sum();
    let mut done_weight = 0.0;
    let step_count = plan.steps.len();

    for (step_index, step) in plan.steps.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        let weight = step.weight.max(0.0);
        let base = done_weight;
        let mut forward = |p: StepProgress| {
            let overall = (total_weight > 0.0)
                .then(|| p.fraction.map(|f| (base + weight * f) / total_weight))
                .flatten();
            on_progress(PlanProgress {
                step_index,
                step_count,
                step_label: step.label.clone(),
                step: p,
                overall,
            });
        };
        runner.run_step(step, &mut forward, cancel).await?;
        done_weight += weight;
    }
    Ok(())
}

/// Echte Ausführung mit `tokio::process`.
#[derive(Debug, Clone)]
pub struct TokioProcessRunner {
    pub tools: ToolPaths,
    pub stderr_tail_lines: usize,
}

impl TokioProcessRunner {
    pub fn new(tools: ToolPaths) -> Self {
        Self {
            tools,
            stderr_tail_lines: DEFAULT_STDERR_TAIL_LINES,
        }
    }

    fn program(&self, tool: Tool) -> &std::path::Path {
        match tool {
            Tool::Ffmpeg => &self.tools.ffmpeg,
            Tool::SvtAv1EncApp => &self.tools.svtav1,
        }
    }
}

impl ProcessRunner for TokioProcessRunner {
    fn run_step<'a>(
        &'a self,
        step: &'a Step,
        on_progress: &'a mut (dyn FnMut(StepProgress) + Send),
        cancel: &'a CancelToken,
    ) -> impl Future<Output = Result<(), RunError>> + Send + 'a {
        run_pipeline(self, step, on_progress, cancel)
    }
}

/// Welcher Parser auf welchem Kanal eines Prozesses läuft.
enum Parser {
    Ffmpeg(FfmpegProgressParser),
    Svt(SvtAv1ProgressParser),
}

impl Parser {
    fn push_line(&mut self, line: &str) -> Option<StepProgress> {
        match self {
            Self::Ffmpeg(p) => p.push_line(line),
            Self::Svt(p) => p.push_line(line),
        }
    }
}

async fn run_pipeline(
    runner: &TokioProcessRunner,
    step: &Step,
    on_progress: &mut (dyn FnMut(StepProgress) + Send),
    cancel: &CancelToken,
) -> Result<(), RunError> {
    let n = step.pipeline.len();
    if n == 0 {
        return Err(RunError::InvalidStep(format!(
            "Schritt `{}` ohne Prozesse",
            step.label
        )));
    }
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    let (stdout_progress, stderr_progress) = match step.progress {
        ProgressSource::None => (None, None),
        ProgressSource::FfmpegProgress {
            process,
            duration_s,
        } => {
            if process != n - 1 {
                return Err(RunError::InvalidStep(
                    "FFmpeg-Fortschritt nur auf dem letzten Prozess der Pipe möglich".into(),
                ));
            }
            (Some((process, FfmpegProgressParser::new(duration_s))), None)
        }
        ProgressSource::SvtAv1 {
            process,
            total_frames,
        } => (
            None,
            Some((process, SvtAv1ProgressParser::new(total_frames))),
        ),
    };
    let mut stdout_progress = stdout_progress;
    let mut stderr_progress = stderr_progress;

    let (tx, mut rx) = mpsc::unbounded_channel::<StepProgress>();
    let mut children: Vec<Child> = Vec::with_capacity(n);
    let mut stderr_tasks = Vec::with_capacity(n);
    let mut stdout_task = None;
    let mut upstream: Option<Stdio> = None;

    for (i, spec) in step.pipeline.iter().enumerate() {
        let is_last = i == n - 1;
        let progress_on_stdout = stdout_progress.as_ref().is_some_and(|(p, _)| *p == i);
        let mut cmd = Command::new(runner.program(spec.tool));
        cmd.args(&spec.args)
            .kill_on_drop(true)
            .stdin(upstream.take().unwrap_or_else(Stdio::null))
            .stdout(if !is_last || progress_on_stdout {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(Stdio::piped());
        tracing::debug!(step = %step.label, command = %spec.command_line(), "starte Prozess");
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(source) => {
                kill_all(&mut children).await;
                return Err(RunError::Spawn {
                    tool: spec.tool.name(),
                    source,
                });
            }
        };

        if !is_last {
            let out = child.stdout.take().expect("stdout ist gepipet");
            upstream = Some(out.try_into()?);
        } else if progress_on_stdout {
            let out = child.stdout.take().expect("stdout ist gepipet");
            let (_, parser) = stdout_progress.take().expect("Parser vorhanden");
            stdout_task = Some(tokio::spawn(read_lines(
                out,
                Some(Parser::Ffmpeg(parser)),
                tx.clone(),
                0,
            )));
        }

        let err = child.stderr.take().expect("stderr ist gepipet");
        let parser = match stderr_progress.take() {
            Some((p, parser)) if p == i => Some(Parser::Svt(parser)),
            other => {
                stderr_progress = other;
                None
            }
        };
        stderr_tasks.push(tokio::spawn(read_lines(
            err,
            parser,
            tx.clone(),
            runner.stderr_tail_lines,
        )));
        children.push(child);
    }
    drop(tx);

    let outcome = {
        let wait_all = async {
            let mut statuses = Vec::with_capacity(children.len());
            for child in children.iter_mut() {
                statuses.push(child.wait().await?);
            }
            Ok::<Vec<ExitStatus>, io::Error>(statuses)
        };
        tokio::pin!(wait_all);
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break None,
                res = &mut wait_all => break Some(res),
                Some(p) = rx.recv() => on_progress(p),
            }
        }
    };

    let statuses = match outcome {
        None => {
            kill_all(&mut children).await;
            for t in stderr_tasks {
                let _ = t.await;
            }
            tracing::info!(step = %step.label, "Schritt abgebrochen");
            return Err(RunError::Cancelled);
        }
        Some(Err(e)) => {
            kill_all(&mut children).await;
            return Err(RunError::Io(e));
        }
        Some(Ok(statuses)) => statuses,
    };

    if let Some(t) = stdout_task {
        let _ = t.await;
    }
    let mut tails = Vec::with_capacity(n);
    for t in stderr_tasks {
        tails.push(t.await.unwrap_or_default());
    }
    while let Ok(p) = rx.try_recv() {
        on_progress(p);
    }

    let failures: Vec<ProcessFailure> = statuses
        .iter()
        .zip(step.pipeline.iter())
        .zip(tails)
        .filter(|((status, _), _)| !status.success())
        .map(|((status, spec), tail)| ProcessFailure {
            tool: spec.tool,
            exit_code: status.code(),
            stderr_tail: tail,
        })
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(RunError::Failed {
            step: step.label.clone(),
            failures,
        })
    }
}

/// Beendet alle Kindprozesse und wartet auf sie (keine Zombies).
async fn kill_all(children: &mut [Child]) {
    for c in children.iter_mut() {
        let _ = c.start_kill();
    }
    for c in children.iter_mut() {
        let _ = c.wait().await;
    }
}

/// Liest Zeilen (getrennt an `\n` oder `\r`), gibt Fortschritt weiter und
/// liefert die letzten `tail_lines` Zeilen ohne Fortschrittszeilen.
async fn read_lines<R: AsyncRead + Unpin>(
    mut reader: R,
    mut parser: Option<Parser>,
    tx: mpsc::UnboundedSender<StepProgress>,
    tail_lines: usize,
) -> String {
    let mut tail: VecDeque<String> = VecDeque::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];

    let mut handle = |raw: &[u8], tail: &mut VecDeque<String>| {
        let line = String::from_utf8_lossy(raw);
        let line = line.trim_end();
        if line.trim().is_empty() {
            return;
        }
        if let Some(p) = parser.as_mut().and_then(|p| p.push_line(line)) {
            let _ = tx.send(p);
            return;
        }
        if tail_lines > 0 {
            if tail.len() == tail_lines {
                tail.pop_front();
            }
            tail.push_back(line.chars().take(MAX_LINE_CHARS).collect());
        }
    };

    loop {
        let read = match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &buf[..read] {
            if b == b'\n' || b == b'\r' {
                handle(&pending, &mut tail);
                pending.clear();
            } else {
                pending.push(b);
            }
        }
    }
    if !pending.is_empty() {
        handle(&pending, &mut tail);
    }
    tail.into_iter().collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{ProcessSpec, Tool};
    use std::sync::Mutex;

    /// Attrappe: meldet je Schritt 50 % und 100 % oder schlägt fehl.
    struct FakeRunner {
        fail_label: Option<&'static str>,
        calls: Mutex<Vec<String>>,
    }

    impl ProcessRunner for FakeRunner {
        async fn run_step(
            &self,
            step: &Step,
            on_progress: &mut (dyn FnMut(StepProgress) + Send),
            _cancel: &CancelToken,
        ) -> Result<(), RunError> {
            self.calls.lock().unwrap().push(step.label.clone());
            if self.fail_label == Some(step.label.as_str()) {
                return Err(RunError::Failed {
                    step: step.label.clone(),
                    failures: vec![ProcessFailure {
                        tool: Tool::Ffmpeg,
                        exit_code: Some(1),
                        stderr_tail: "boom".into(),
                    }],
                });
            }
            for f in [0.5, 1.0] {
                on_progress(StepProgress {
                    fraction: Some(f),
                    ..Default::default()
                });
            }
            Ok(())
        }
    }

    fn plan_with_steps(steps: &[(&str, f64)]) -> EncodePlan {
        let probe = crate::probe::ProbeInfo {
            streams: vec![crate::probe::ProbeStream::new(
                0,
                crate::probe::StreamKind::Video,
                "h264",
            )],
            ..Default::default()
        };
        let mut plan = crate::plan::plan(
            &crate::profile::EncoderProfile::Remux,
            &probe,
            &Default::default(),
            &crate::plan::PlanIo {
                input: "/in.mkv".into(),
                workdir: "/w".into(),
            },
        )
        .unwrap();
        plan.steps = steps
            .iter()
            .map(|(label, weight)| Step {
                label: label.to_string(),
                pipeline: vec![ProcessSpec::new(Tool::Ffmpeg, vec![])],
                progress: ProgressSource::None,
                weight: *weight,
            })
            .collect();
        plan
    }

    #[tokio::test]
    async fn overall_progress_is_weighted() {
        let runner = FakeRunner {
            fail_label: None,
            calls: Mutex::new(vec![]),
        };
        let plan = plan_with_steps(&[("encode", 0.9), ("mux", 0.1)]);
        let mut seen = Vec::new();
        execute_plan(
            &runner,
            &plan,
            &mut |p| seen.push(p.overall.unwrap()),
            &CancelToken::new(),
        )
        .await
        .unwrap();
        let rounded: Vec<f64> = seen.iter().map(|v| (v * 100.0).round() / 100.0).collect();
        assert_eq!(rounded, [0.45, 0.9, 0.95, 1.0]);
    }

    #[tokio::test]
    async fn stops_at_first_failed_step() {
        let runner = FakeRunner {
            fail_label: Some("encode"),
            calls: Mutex::new(vec![]),
        };
        let plan = plan_with_steps(&[("encode", 0.9), ("mux", 0.1)]);
        let err = execute_plan(&runner, &plan, &mut |_| {}, &CancelToken::new())
            .await
            .unwrap_err();
        assert!(err.detail().contains("boom"), "{err}");
        assert_eq!(*runner.calls.lock().unwrap(), ["encode"]);
    }

    #[tokio::test]
    async fn cancelled_token_prevents_start() {
        let runner = FakeRunner {
            fail_label: None,
            calls: Mutex::new(vec![]),
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let plan = plan_with_steps(&[("encode", 1.0)]);
        let err = execute_plan(&runner, &plan, &mut |_| {}, &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, RunError::Cancelled));
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn read_lines_splits_on_cr_and_keeps_tail() {
        let input: &[u8] = b"a\r\nEncoding:  10/ 20 Frames @ 5.0 fps\rb\nc\nd";
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tail = read_lines(
            input,
            Some(Parser::Svt(SvtAv1ProgressParser::new(None))),
            tx,
            3,
        )
        .await;
        assert_eq!(tail, "b\nc\nd");
        assert_eq!(rx.recv().await.unwrap().fraction, Some(0.5));
    }
}
