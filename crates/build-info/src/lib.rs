//! Build-script helper that embeds the build commit as `VP_GIT_COMMIT` (issues #365, #367).
//!
//! Used as a `[build-dependencies]` entry by the service crates; their `build.rs` calls
//! [`emit_git_commit`]. Order: env `VP_GIT_COMMIT` (Docker build arg, no `.git` in the image),
//! then `git`, then `unknown`. Dirty detection is best effort: a change of the working tree
//! alone does not re-run the build script (only env, `HEAD` and the current ref file do).

use std::path::PathBuf;
use std::process::Command;

const SHORT: usize = 12;

fn is_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Normalizes a commit given via env: lowercase, 7-40 hex digits shortened to 12, optional
/// `-dirty` suffix kept. Anything else yields `None`.
pub fn normalize_env(value: &str) -> Option<String> {
    let v = value.trim().to_lowercase();
    let (sha, dirty) = match v.strip_suffix("-dirty") {
        Some(s) => (s, true),
        None => (v.as_str(), false),
    };
    is_sha(sha).then(|| {
        format!(
            "{}{}",
            &sha[..sha.len().min(SHORT)],
            if dirty { "-dirty" } else { "" }
        )
    })
}

fn from_env() -> Option<String> {
    normalize_env(&std::env::var("VP_GIT_COMMIT").ok()?)
}

fn from_git() -> Option<String> {
    let sha = git(&["rev-parse", &format!("--short={SHORT}"), "HEAD"])?;
    if !is_sha(&sha) {
        return None;
    }
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    Some(if dirty { format!("{sha}-dirty") } else { sha })
}

/// Prints the `cargo:` directives of a build script: re-run triggers and
/// `cargo:rustc-env=VP_GIT_COMMIT=<commit>`.
pub fn emit_git_commit() {
    println!("cargo:rerun-if-env-changed=VP_GIT_COMMIT");
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        let dir = PathBuf::from(dir);
        println!("cargo:rerun-if-changed={}", dir.join("HEAD").display());
        if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
            let p = dir.join(r);
            if p.exists() {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
    }
    let commit = from_env()
        .or_else(from_git)
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=VP_GIT_COMMIT={commit}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_sha_is_shortened_to_12() {
        let full = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(normalize_env(full).as_deref(), Some("0123456789ab"));
    }

    #[test]
    fn short_sha_is_kept() {
        assert_eq!(normalize_env("abc1234").as_deref(), Some("abc1234"));
    }

    #[test]
    fn dirty_suffix_is_kept() {
        assert_eq!(
            normalize_env("0123456789abcdef0123-dirty").as_deref(),
            Some("0123456789ab-dirty")
        );
    }

    #[test]
    fn uppercase_and_whitespace_are_normalized() {
        assert_eq!(
            normalize_env(" ABCDEF1234 \n").as_deref(),
            Some("abcdef1234")
        );
    }

    #[test]
    fn invalid_values_are_rejected() {
        for v in [
            "",
            "unknown",
            "abc12",
            "xyz1234567",
            "abc1234 5",
            "-dirty",
            &"a".repeat(41),
        ] {
            assert_eq!(normalize_env(v), None, "{v:?}");
        }
    }
}
