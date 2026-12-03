//! Mock of [`RemuxTools`] for tests (no ffmpeg needed).

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use vp_common::generated::ProbeInfo;

use super::{RemuxSpec, RemuxTools, ToolError};

/// What a mocked tool call does.
#[derive(Debug, Clone)]
pub(crate) enum Mode {
    Ok,
    /// `ToolError::Failed` (after writing a partial output, like a crashed ffmpeg).
    Fail(String),
    /// `ToolError::Unavailable`.
    Unavailable,
}

pub(crate) struct MockRemuxTools {
    pub(crate) remux_mode: Mutex<Mode>,
    pub(crate) packet_mode: Mutex<Mode>,
    /// What `probe` returns.
    pub(crate) probe_result: Mutex<ProbeInfo>,
    pub(crate) remux_calls: AtomicUsize,
    pub(crate) packet_calls: AtomicUsize,
    pub(crate) specs: Mutex<Vec<RemuxSpec>>,
}

impl MockRemuxTools {
    /// Remux succeeds and yields an MP4 with the streams of `source`.
    pub(crate) fn for_source(source: &ProbeInfo) -> Self {
        let mut result = source.clone();
        result.container = "mov,mp4,m4a,3gp,3g2,mj2"
            .try_into()
            .expect("valid container");
        Self {
            remux_mode: Mutex::new(Mode::Ok),
            packet_mode: Mutex::new(Mode::Ok),
            probe_result: Mutex::new(result),
            remux_calls: AtomicUsize::new(0),
            packet_calls: AtomicUsize::new(0),
            specs: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn set_remux(&self, mode: Mode) {
        *self.remux_mode.lock().unwrap() = mode;
    }

    pub(crate) fn set_packet(&self, mode: Mode) {
        *self.packet_mode.lock().unwrap() = mode;
    }

    pub(crate) fn remuxes(&self) -> usize {
        self.remux_calls.load(Ordering::SeqCst)
    }
}

fn outcome(mode: &Mode) -> Result<(), ToolError> {
    match mode {
        Mode::Ok => Ok(()),
        Mode::Fail(m) => Err(ToolError::Failed(m.clone())),
        Mode::Unavailable => Err(ToolError::Unavailable("mock: no ffmpeg".into())),
    }
}

impl RemuxTools for MockRemuxTools {
    async fn remux(
        &self,
        _src: &Path,
        out: &Path,
        spec: &RemuxSpec,
        _timeout: Duration,
    ) -> Result<(), ToolError> {
        self.remux_calls.fetch_add(1, Ordering::SeqCst);
        self.specs.lock().unwrap().push(*spec);
        let mode = self.remux_mode.lock().unwrap().clone();
        if !matches!(mode, Mode::Unavailable) {
            std::fs::create_dir_all(out.parent().unwrap()).unwrap();
            std::fs::write(out, "remuxed").unwrap();
        }
        outcome(&mode)
    }

    async fn packet_check(&self, _path: &Path, _timeout: Duration) -> Result<(), ToolError> {
        self.packet_calls.fetch_add(1, Ordering::SeqCst);
        let mode = self.packet_mode.lock().unwrap().clone();
        outcome(&mode)
    }

    async fn probe(&self, _path: &Path) -> Result<ProbeInfo, ToolError> {
        Ok(self.probe_result.lock().unwrap().clone())
    }
}

/// Tools that must not be reached: every call reports `Unavailable`. Used where the remux is
/// switched off or not applicable.
pub(crate) struct NoRemux;

impl RemuxTools for NoRemux {
    async fn remux(
        &self,
        _src: &Path,
        _out: &Path,
        _spec: &RemuxSpec,
        _timeout: Duration,
    ) -> Result<(), ToolError> {
        Err(ToolError::Unavailable("no remux tools in this test".into()))
    }

    async fn packet_check(&self, _path: &Path, _timeout: Duration) -> Result<(), ToolError> {
        Err(ToolError::Unavailable("no remux tools in this test".into()))
    }

    async fn probe(&self, _path: &Path) -> Result<ProbeInfo, ToolError> {
        Err(ToolError::Unavailable("no remux tools in this test".into()))
    }
}
