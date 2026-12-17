//! Embeds the version of the `video-hasher` dependency as `VP_VIDEO_HASHER_VERSION`, read
//! from the workspace `Cargo.lock` (`unknown` if it cannot be found).

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let version = manifest
        .ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|p| p.is_file())
        .and_then(|lock| {
            println!("cargo:rerun-if-changed={}", lock.display());
            let text = std::fs::read_to_string(lock).ok()?;
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                if line.trim() == "name = \"video-hasher\"" {
                    let v = lines.next()?.trim();
                    return v
                        .strip_prefix("version = \"")
                        .and_then(|v| v.strip_suffix('"'))
                        .map(str::to_owned);
                }
            }
            None
        })
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=VP_VIDEO_HASHER_VERSION={version}");
}
