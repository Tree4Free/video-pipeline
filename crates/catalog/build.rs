//! Embeds the build commit as `VP_GIT_COMMIT` (issue #365), shown by `GET /health`.
//!
//! Order: env `VP_GIT_COMMIT` (Docker build arg, no `.git` in the image), then `git`, then
//! `unknown`. Dirty detection is best effort: a change of the working tree alone does not
//! re-run this script (only env, `HEAD` and the current ref file do).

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

fn from_env() -> Option<String> {
    let v = std::env::var("VP_GIT_COMMIT").ok()?.trim().to_lowercase();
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

fn from_git() -> Option<String> {
    let sha = git(&["rev-parse", &format!("--short={SHORT}"), "HEAD"])?;
    if !is_sha(&sha) {
        return None;
    }
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    Some(if dirty { format!("{sha}-dirty") } else { sha })
}

fn main() {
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
