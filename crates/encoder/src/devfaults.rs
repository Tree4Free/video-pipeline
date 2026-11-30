//! Dev-only fault injection for the e2e stack (Issue #181). Never active in production.
//!
//! Two independent guards must both hold:
//! 1. the Cargo feature `dev-faults` (off by default; only the dev compose build enables it), and
//! 2. the runtime variable `VP_DEV_FAULTS=1`.
//!
//! Without the feature the hook is a no-op and the code is not compiled into the binary.
//! The only fault is `__vpfault-verify__` in the original file name: the encoder output is
//! cut to half its size before verification, so the normal `VERIFY_FAILED` path runs.

/// Marker in the original file name that triggers the verify fault.
pub const VERIFY_MARKER: &str = "__vpfault-verify__";

/// Whether the dev fault hooks are compiled in.
pub const COMPILED_IN: bool = cfg!(feature = "dev-faults");

#[cfg(feature = "dev-faults")]
fn enabled_from(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Truncates `output` to half its size if the guards hold and `original_name` carries the
/// marker. Returns whether a fault was injected.
#[cfg(feature = "dev-faults")]
pub fn corrupt_output_if_marked(
    original_name: &str,
    output: &std::path::Path,
) -> std::io::Result<bool> {
    corrupt_with(
        enabled_from(std::env::var("VP_DEV_FAULTS").ok().as_deref()),
        original_name,
        output,
    )
}

#[cfg(feature = "dev-faults")]
fn corrupt_with(
    enabled: bool,
    original_name: &str,
    output: &std::path::Path,
) -> std::io::Result<bool> {
    if !enabled || !original_name.contains(VERIFY_MARKER) {
        return Ok(false);
    }
    let file = std::fs::OpenOptions::new().write(true).open(output)?;
    let len = file.metadata()?.len();
    file.set_len(len / 2)?;
    tracing::warn!(output = %output.display(), "dev fault injected: output truncated");
    Ok(true)
}

/// No-op without the `dev-faults` feature.
#[cfg(not(feature = "dev-faults"))]
pub fn corrupt_output_if_marked(
    _original_name: &str,
    _output: &std::path::Path,
) -> std::io::Result<bool> {
    Ok(false)
}

/// Logs a warning at startup if the hooks are active.
pub fn warn_if_active() {
    #[cfg(feature = "dev-faults")]
    if enabled_from(std::env::var("VP_DEV_FAULTS").ok().as_deref()) {
        tracing::warn!("dev fault injection is ENABLED (VP_DEV_FAULTS=1); never use in production");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "dev-faults")]
    #[test]
    fn truncates_only_with_env_and_marker() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("out.mp4");
        std::fs::write(&f, vec![0u8; 100]).unwrap();
        let marked = format!("E2E {VERIFY_MARKER} - Titel.mp4");
        assert!(!corrupt_with(false, &marked, &f).unwrap(), "env off");
        assert!(
            !corrupt_with(true, "E2E plain.mp4", &f).unwrap(),
            "no marker"
        );
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 100);
        assert!(corrupt_with(true, &marked, &f).unwrap());
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 50);
        assert!(!enabled_from(None) && !enabled_from(Some("0")) && enabled_from(Some("1")));
    }

    #[cfg(not(feature = "dev-faults"))]
    #[test]
    fn is_noop_without_feature() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("out.mp4");
        std::fs::write(&f, vec![0u8; 100]).unwrap();
        let marked = format!("x {VERIFY_MARKER}.mp4");
        assert!(!corrupt_output_if_marked(&marked, &f).unwrap());
        assert_eq!(std::fs::metadata(&f).unwrap().len(), 100);
    }
}
