//! Vorschaubilder: ein Frame per `ffmpeg` (externer Prozess), zwischengespeichert als JPEG.
//!
//! Quelle ist `stored_path`, solange das Video noch nicht abgelegt ist die Datei aus
//! `video.ingested` (`work/<id>/…`). Pfade sind logisch und werden über [`StorageRoot`]
//! aufgelöst, damit nichts aus der Wurzel ausbricht (Design-Doc 3.3).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Semaphore;
use vp_common::paths::StorageRoot;

use crate::db::videos::Video;

/// Zulässige Breiten (OpenAPI `width`).
pub const WIDTHS: [u32; 3] = [160, 320, 640];
pub const DEFAULT_WIDTH: u32 = 320;
/// Höchstens so viele gleichzeitige ffmpeg-Prozesse (schwache NAS-Kerne).
const MAX_PARALLEL: usize = 2;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum ThumbError {
    /// Quelldatei nicht ermittelbar, nicht vorhanden oder außerhalb der Wurzel.
    #[error("source file not available")]
    NotAvailable,
    #[error("ffmpeg timed out")]
    Timeout,
    #[error("ffmpeg failed: {0}")]
    Failed(String),
    #[error("cache error: {0}")]
    Io(#[from] std::io::Error),
}

pub type FrameFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, ThumbError>> + Send + 'a>>;

/// Liefert ein JPEG des Frames bei `t_s` (in Tests ersetzbar).
pub trait FrameExtractor: Send + Sync {
    fn extract<'a>(&'a self, input: &'a Path, t_s: f64, width: u32) -> FrameFuture<'a>;
}

/// ffmpeg-Argumente: Schnellsuche vor `-i`, ein Frame, Breite `width`, JPEG auf stdout.
pub fn thumb_args(input: &Path, t_s: f64, width: u32) -> Vec<String> {
    [
        "-v",
        "error",
        "-nostdin",
        "-ss",
        &format!("{t_s:.3}"),
        "-i",
        &input.to_string_lossy(),
        "-frames:v",
        "1",
        "-vf",
        &format!("scale={width}:-2"),
        "-q:v",
        "4",
        "-f",
        "image2pipe",
        "-c:v",
        "mjpeg",
        "-",
    ]
    .map(str::to_owned)
    .to_vec()
}

pub struct FfmpegExtractor {
    pub ffmpeg: PathBuf,
    pub timeout: Duration,
}

impl Default for FfmpegExtractor {
    fn default() -> Self {
        Self {
            ffmpeg: PathBuf::from("ffmpeg"),
            timeout: FFMPEG_TIMEOUT,
        }
    }
}

impl FrameExtractor for FfmpegExtractor {
    fn extract<'a>(&'a self, input: &'a Path, t_s: f64, width: u32) -> FrameFuture<'a> {
        Box::pin(async move {
            let mut child = Command::new(&self.ffmpeg)
                .args(thumb_args(input, t_s, width))
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| ThumbError::Failed(format!("cannot start ffmpeg: {e}")))?;
            let mut out = child.stdout.take().expect("piped stdout");
            let mut err = child.stderr.take().expect("piped stderr");
            let run = async {
                let (mut jpeg, mut log) = (Vec::new(), Vec::new());
                let (a, b) = tokio::join!(out.read_to_end(&mut jpeg), err.read_to_end(&mut log));
                a?;
                b?;
                let status = child.wait().await?;
                Ok::<_, std::io::Error>((status, jpeg, log))
            };
            let (status, jpeg, log) = tokio::time::timeout(self.timeout, run)
                .await
                .map_err(|_| ThumbError::Timeout)?
                .map_err(|e| ThumbError::Failed(e.to_string()))?;
            if !status.success() || jpeg.is_empty() {
                let tail: String = String::from_utf8_lossy(&log).chars().take(300).collect();
                return Err(ThumbError::Failed(format!("{status}: {tail}")));
            }
            Ok(jpeg)
        })
    }
}

/// Zeitposition: Vorgabe 10 % der Dauer, nie hinter dem Ende (`max(0, Dauer − 1)`), in ms gerundet.
pub fn effective_time(t: Option<f64>, duration_s: Option<f64>) -> f64 {
    let max = duration_s.map(|d| (d - 1.0).max(0.0));
    let t = t
        .filter(|t| t.is_finite())
        .or(duration_s.map(|d| d * 0.1))
        .unwrap_or(0.0)
        .max(0.0);
    let t = max.map_or(t, |m| t.min(m));
    (t * 1000.0).round() / 1000.0
}

pub struct ThumbnailService {
    extractor: Arc<dyn FrameExtractor>,
    cache_dir: PathBuf,
    storage_root: Option<StorageRoot>,
    permits: Semaphore,
}

impl ThumbnailService {
    pub fn new(
        extractor: Arc<dyn FrameExtractor>,
        cache_dir: PathBuf,
        storage_root: Option<StorageRoot>,
    ) -> Self {
        Self {
            extractor,
            cache_dir,
            storage_root,
            permits: Semaphore::new(MAX_PARALLEL),
        }
    }

    /// JPEG-Bytes für das Video. `ingested_path` ist der Pfad aus `video.ingested`.
    pub async fn get(
        &self,
        video: &Video,
        ingested_path: Option<&str>,
        t: Option<f64>,
        width: u32,
    ) -> Result<Vec<u8>, ThumbError> {
        let logical = video
            .stored_path
            .as_deref()
            .or(ingested_path)
            .ok_or(ThumbError::NotAvailable)?;
        let root = self.storage_root.as_ref().ok_or(ThumbError::NotAvailable)?;
        let input = root
            .resolve_existing(logical)
            .map_err(|_| ThumbError::NotAvailable)?;
        if !input.is_file() {
            return Err(ThumbError::NotAvailable);
        }
        let t_s = effective_time(t, video.duration_s);
        let dir = self.cache_dir.join(&video.correlation_id);
        let file = dir.join(format!("{}_{width}.jpg", (t_s * 1000.0) as u64));
        if let Ok(bytes) = tokio::fs::read(&file).await {
            return Ok(bytes);
        }
        let _permit = self
            .permits
            .acquire()
            .await
            .expect("semaphore is never closed");
        // Ein gleichzeitiger Aufruf kann das Bild inzwischen erzeugt haben.
        if let Ok(bytes) = tokio::fs::read(&file).await {
            return Ok(bytes);
        }
        let jpeg = self.extractor.extract(&input, t_s, width).await?;
        tokio::fs::create_dir_all(&dir).await?;
        let part = file.with_extension("jpg.part");
        tokio::fs::write(&part, &jpeg).await?;
        tokio::fs::rename(&part, &file).await?;
        Ok(jpeg)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::db::videos::{EncodeInfo, MediaInfo, VideoStatus};

    struct Mock(AtomicUsize);

    impl FrameExtractor for Mock {
        fn extract<'a>(&'a self, _: &'a Path, _: f64, _: u32) -> FrameFuture<'a> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(vec![0xFF, 0xD8, 1, 2]) })
        }
    }

    fn video(stored: Option<&str>) -> Video {
        Video {
            id: 1,
            correlation_id: "01HCORR".into(),
            original_name: "a.mkv".into(),
            origin: "manual".into(),
            origin_ref: None,
            status: VideoStatus::Stored,
            status_event_id: None,
            encode_status: Default::default(),
            encode_status_event_id: None,
            encode_detail: None,
            stored_path: stored.map(str::to_owned),
            replaced_by: None,
            sha256_original: "x".into(),
            sha256_stored: None,
            source: MediaInfo::default(),
            src_hdr: None,
            result: MediaInfo::default(),
            duration_s: Some(100.0),
            encode: EncodeInfo::default(),
            warnings: None,
            created_at: "t".into(),
            updated_at: "t".into(),
        }
    }

    fn service(root: Option<&Path>) -> (ThumbnailService, Arc<Mock>, tempfile::TempDir) {
        let cache = tempfile::tempdir().unwrap();
        let mock = Arc::new(Mock(AtomicUsize::new(0)));
        let svc = ThumbnailService::new(
            mock.clone(),
            cache.path().to_owned(),
            root.map(|r| StorageRoot::new(r).unwrap()),
        );
        (svc, mock, cache)
    }

    #[test]
    fn thumb_args_snapshot() {
        let args = thumb_args(Path::new("/data/a.mp4"), 12.5, 320);
        assert_eq!(
            args.join(" "),
            "-v error -nostdin -ss 12.500 -i /data/a.mp4 -frames:v 1 -vf scale=320:-2 \
             -q:v 4 -f image2pipe -c:v mjpeg -"
        );
    }

    #[test]
    fn t_defaults_and_clamps() {
        assert_eq!(effective_time(None, Some(100.0)), 10.0);
        assert_eq!(effective_time(None, None), 0.0);
        assert_eq!(effective_time(Some(5.0), Some(100.0)), 5.0);
        assert_eq!(effective_time(Some(500.0), Some(100.0)), 99.0);
        assert_eq!(effective_time(Some(5.0), Some(0.5)), 0.0);
        assert_eq!(effective_time(Some(f64::NAN), Some(10.0)), 1.0);
    }

    #[tokio::test]
    async fn cache_hit_skips_extractor() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.mp4"), b"x").unwrap();
        let (svc, mock, _cache) = service(Some(root.path()));
        let v = video(Some("a.mp4"));
        let first = svc.get(&v, None, Some(3.0), 320).await.unwrap();
        let second = svc.get(&v, None, Some(3.0), 320).await.unwrap();
        assert_eq!(first, second);
        assert_eq!(mock.0.load(Ordering::SeqCst), 1);
        svc.get(&v, None, Some(3.0), 160).await.unwrap();
        assert_eq!(
            mock.0.load(Ordering::SeqCst),
            2,
            "other width is a new entry"
        );
    }

    #[tokio::test]
    async fn rejects_path_escape() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside.mp4");
        std::fs::write(&outside, b"x").unwrap();
        let inner = root.path().join("lib");
        std::fs::create_dir(&inner).unwrap();
        let (svc, mock, _c) = service(Some(&inner));
        let v = video(Some("../outside.mp4"));
        assert!(matches!(
            svc.get(&v, None, None, 320).await,
            Err(ThumbError::NotAvailable)
        ));
        assert_eq!(mock.0.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn missing_storage_root_or_file_is_not_available() {
        let (svc, _m, _c) = service(None);
        assert!(matches!(
            svc.get(&video(Some("a.mp4")), None, None, 320).await,
            Err(ThumbError::NotAvailable)
        ));
        let root = tempfile::tempdir().unwrap();
        let (svc, _m, _c) = service(Some(root.path()));
        assert!(matches!(
            svc.get(&video(Some("nope.mp4")), None, None, 320).await,
            Err(ThumbError::NotAvailable)
        ));
        assert!(matches!(
            svc.get(&video(None), None, None, 320).await,
            Err(ThumbError::NotAvailable)
        ));
    }

    #[tokio::test]
    async fn falls_back_to_ingested_path() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("work/1")).unwrap();
        std::fs::write(root.path().join("work/1/a.mkv"), b"x").unwrap();
        let (svc, mock, _c) = service(Some(root.path()));
        svc.get(&video(None), Some("work/1/a.mkv"), None, 320)
            .await
            .unwrap();
        assert_eq!(mock.0.load(Ordering::SeqCst), 1);
    }
}
