//! Encode source resolution (design doc 6.1, 6.6, v0.7).
//!
//! The encoder reads the **library file** named in `vp.encode.requested`. If it moved after
//! the request was published (e.g. the sorter renamed it), the current `stored_path` is
//! looked up via `catalog.video.get`.

use std::path::PathBuf;

use vp_common::generated::{CatalogVideoGetRequestV1, EncodeRequestedV1, LogicalPath};
use vp_common::nats::QueryClient;
use vp_common::paths::StorageRoot;

/// The file the job encodes from.
#[derive(Debug, Clone)]
pub struct ResolvedSource {
    pub logical: LogicalPath,
    pub physical: PathBuf,
    pub size_bytes: u64,
}

/// Why no source file could be resolved.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// Neither `req.path` nor the current `stored_path` exists (permanent).
    #[error("original unavailable: {0}")]
    Missing(String),
    /// Catalog unreachable or timed out (transient, the message is redelivered).
    #[error("catalog unavailable: {0}")]
    Unavailable(String),
}

fn existing(storage: &StorageRoot, logical: &str) -> Option<(PathBuf, u64)> {
    let physical = storage.resolve_existing(logical).ok()?;
    let meta = std::fs::metadata(&physical).ok()?;
    meta.is_file().then_some((physical, meta.len()))
}

/// Resolves the source file of `req`: `req.path` if it exists, else the current
/// `stored_path` of the video from the catalog.
pub async fn resolve_source<Q: QueryClient>(
    storage: &StorageRoot,
    req: &EncodeRequestedV1,
    query: &Q,
) -> Result<ResolvedSource, SourceError> {
    if let Some((physical, size_bytes)) = existing(storage, req.path.as_ref()) {
        return Ok(ResolvedSource {
            logical: req.path.clone(),
            physical,
            size_bytes,
        });
    }
    let missing = |why: &str| SourceError::Missing(format!("{} ({why})", req.path.as_str()));
    let resp = match query
        .request(&CatalogVideoGetRequestV1 {
            video_id: req.video_id.clone(),
        })
        .await
    {
        Ok(r) => r,
        Err(e) if e.is_not_found() => return Err(missing("unknown to catalog")),
        Err(e) => return Err(SourceError::Unavailable(e.to_string())),
    };
    let Some(stored) = resp.stored_path else {
        return Err(missing("catalog has no stored_path"));
    };
    if stored == req.path {
        return Err(missing("file missing at stored_path"));
    }
    match existing(storage, stored.as_str()) {
        Some((physical, size_bytes)) => {
            tracing::info!(
                video_id = %req.video_id,
                from = %req.path.as_str(),
                to = %stored.as_str(),
                "library file moved, encoding from current stored_path"
            );
            Ok(ResolvedSource {
                logical: stored,
                physical,
                size_bytes,
            })
        }
        None => Err(missing(&format!(
            "stored_path {} missing as well",
            stored.as_str()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vp_common::generated::CatalogVideoGetResponseV1;
    use vp_common::nats::{MockQueryClient, QueryError};

    const VID: &str = "01JD7W3K5Q8Z9X2M4N6P8R0T1V";
    const SUBJECT: &str = "vp.catalog.video.get";

    fn request(path: &str) -> EncodeRequestedV1 {
        serde_json::from_value(json!({
            "video_id": VID, "path": path, "profile": "default",
            "original_name": "a.mkv"
        }))
        .unwrap()
    }

    fn response(stored: Option<&str>) -> CatalogVideoGetResponseV1 {
        serde_json::from_value(json!({
            "video_id": VID, "status": "stored", "original_name": "a.mkv", "origin": "manual",
            "sha256_original": "a".repeat(64), "stored_path": stored,
            "source": { "audio_codecs": [] }
        }))
        .unwrap()
    }

    fn storage() -> (tempfile::TempDir, StorageRoot) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("library/A")).unwrap();
        let root = StorageRoot::new(dir.path()).unwrap();
        (dir, root)
    }

    #[tokio::test]
    async fn existing_path_needs_no_catalog_call() {
        let (dir, root) = storage();
        std::fs::write(dir.path().join("library/A/a.mp4"), b"12345").unwrap();
        let q = MockQueryClient::new();
        let got = resolve_source(&root, &request("library/A/a.mp4"), &q)
            .await
            .unwrap();
        assert_eq!(got.logical.as_str(), "library/A/a.mp4");
        assert_eq!(got.size_bytes, 5);
        assert_eq!(q.calls(SUBJECT), 0);
    }

    #[tokio::test]
    async fn moved_file_is_found_via_stored_path() {
        let (dir, root) = storage();
        std::fs::write(dir.path().join("library/A/b.mp4"), b"123").unwrap();
        let q = MockQueryClient::new()
            .with_response::<CatalogVideoGetRequestV1>(response(Some("library/A/b.mp4")));
        let got = resolve_source(&root, &request("library/A/a.mp4"), &q)
            .await
            .unwrap();
        assert_eq!(got.logical.as_str(), "library/A/b.mp4");
        assert_eq!(got.size_bytes, 3);
        assert_eq!(q.calls(SUBJECT), 1);
    }

    #[tokio::test]
    async fn missing_everywhere_is_permanent() {
        let (_dir, root) = storage();
        for stored in [Some("library/A/b.mp4"), Some("library/A/a.mp4"), None] {
            let q =
                MockQueryClient::new().with_response::<CatalogVideoGetRequestV1>(response(stored));
            let err = resolve_source(&root, &request("library/A/a.mp4"), &q)
                .await
                .unwrap_err();
            assert!(matches!(err, SourceError::Missing(_)), "{stored:?}: {err}");
        }
    }

    #[tokio::test]
    async fn not_found_is_permanent() {
        let (_dir, root) = storage();
        let q = MockQueryClient::new().with_error(
            SUBJECT,
            QueryError::Service {
                subject: SUBJECT.into(),
                code: 404,
                message: "unknown".into(),
            },
        );
        let err = resolve_source(&root, &request("library/A/a.mp4"), &q)
            .await
            .unwrap_err();
        assert!(matches!(err, SourceError::Missing(_)));
    }

    #[tokio::test]
    async fn catalog_failures_are_transient() {
        let (_dir, root) = storage();
        let errors = [
            QueryError::Timeout {
                subject: SUBJECT.into(),
            },
            QueryError::NoResponders {
                subject: SUBJECT.into(),
            },
            QueryError::Service {
                subject: SUBJECT.into(),
                code: 500,
                message: "boom".into(),
            },
        ];
        for e in errors {
            let q = MockQueryClient::new().with_error(SUBJECT, e);
            let err = resolve_source(&root, &request("library/A/a.mp4"), &q)
                .await
                .unwrap_err();
            assert!(matches!(err, SourceError::Unavailable(_)));
        }
        // Not configured at all: NoResponders.
        let err = resolve_source(&root, &request("library/A/a.mp4"), &MockQueryClient::new())
            .await
            .unwrap_err();
        assert!(matches!(err, SourceError::Unavailable(_)));
    }
}
