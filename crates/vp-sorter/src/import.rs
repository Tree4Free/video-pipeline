//! Import of an existing library folder (migration from v1).
//!
//! The folder structure is the source of truth:
//! `library/<group>/<Artist>/<Artist> - <Title>.<ext>` (or just `<Title>.<ext>`, as v1 named
//! files) gives artist and title, `library/<unorganized_dir>/<name>.<ext>` and
//! `library/<no_artist_dir>/<title>.<ext>` give videos without an artist. Every video found
//! becomes a catalog row with the status `IMPORTED` and a probe job; it is then probed, hashed
//! and matched like a new video, but it **stays where it is**: the sort job only confirms its
//! place. Files are never renamed, except that names which are not Unicode NFC (macOS may
//! write NFD names over SMB) are renamed in place to their NFC form, because catalog paths are
//! NFC.
//!
//! The import is idempotent: a file whose path is already in the catalog is skipped, so it
//! can be run again after adding files or after an interruption.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use vp_catalog::jobs::{self, JobKind, NewJob};
use vp_catalog::videos::{self, NewVideo, Origin};
use vp_catalog::{Db, DbError, artists};
use vp_core::events::{EventBus, EventKind};
use vp_core::paths::{LogicalPath, StorageRoot, is_ignored_name, nfc};

use crate::naming::{SorterConfig, strip_artist_prefix};

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("{op} {path}: {source}")]
    Io {
        op: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("the library folder {0} does not exist")]
    NoLibrary(PathBuf),
}

/// What to import.
#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Only report what would happen.
    pub dry_run: bool,
    /// Video file extensions (without dot, case-insensitive).
    pub extensions: Vec<String>,
}

/// Where a video sits in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    Artist {
        artist: String,
        title: String,
    },
    /// In the folder for videos without a recognized artist.
    Unorganized {
        title: String,
    },
    /// In the folder for videos filed without an artist on purpose.
    NoArtist {
        title: String,
    },
}

impl Placement {
    /// The naming rule stored with the video.
    pub fn rule(&self) -> &'static str {
        match self {
            Placement::Artist { .. } => "import",
            Placement::Unorganized { .. } => "unorganized",
            Placement::NoArtist { .. } => "no_artist",
        }
    }

    pub fn artist(&self) -> Option<&str> {
        match self {
            Placement::Artist { artist, .. } => Some(artist),
            _ => None,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Placement::Artist { title, .. }
            | Placement::Unorganized { title }
            | Placement::NoArtist { title } => title,
        }
    }
}

/// Result of an import run (or of a dry run).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// Video files found in the expected places.
    pub found: usize,
    /// Newly imported (or, in a dry run, to be imported).
    pub imported: usize,
    /// Already in the catalog.
    pub already_known: usize,
    pub with_artist: usize,
    pub unorganized: usize,
    pub no_artist: usize,
    /// Artists that did not exist before.
    pub new_artists: BTreeSet<String>,
    /// Names renamed (or to be renamed) to NFC: (old, new), physical-relative.
    pub renamed: Vec<(String, String)>,
    /// Files that were left alone, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Files that are not videos (cover images, `.nfo`, …), left alone.
    pub other_files: usize,
}

/// Classifies a path below the library folder (`segments` without the library folder).
pub fn classify(segments: &[&str], cfg: &SorterConfig) -> Result<Placement, String> {
    let stem = |file: &str| -> String {
        file.rsplit_once('.')
            .map_or(file, |(stem, _)| stem)
            .trim()
            .to_owned()
    };
    let unorganized = nfc(&cfg.unorganized_dir);
    let no_artist = nfc(&cfg.no_artist_dir);
    match segments {
        [dir, file] if *dir == unorganized => Ok(Placement::Unorganized { title: stem(file) }),
        [dir, file] if *dir == no_artist => Ok(Placement::NoArtist { title: stem(file) }),
        [group, artist, file] if *group != unorganized && *group != no_artist => {
            let artist = artist.trim();
            if artist.is_empty() {
                return Err("empty artist folder name".into());
            }
            let stem = stem(file);
            let title = strip_artist_prefix(&stem, artist, cfg).unwrap_or(&stem);
            Ok(Placement::Artist {
                artist: artist.to_owned(),
                title: title.to_owned(),
            })
        }
        [_] => Err("directly in the library folder; expected <group>/<artist>/<title>".into()),
        _ => Err(format!(
            "unexpected folder depth {}; expected <group>/<artist>/<title>, {}/<name> or \
             {}/<title>",
            segments.len(),
            cfg.unorganized_dir,
            cfg.no_artist_dir
        )),
    }
}

fn io<'a>(op: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> ImportError + 'a {
    move |source| ImportError::Io {
        op,
        path: path.to_owned(),
        source,
    }
}

/// Do both paths name the same existing file?
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        false
    }
}

/// Walks `dir`, renaming non-NFC names in place (unless `dry_run`), and collects the files.
fn walk(
    root: &Path,
    dir: &Path,
    dry_run: bool,
    report: &mut ImportReport,
    files: &mut Vec<PathBuf>,
) -> Result<(), ImportError> {
    let mut entries = std::fs::read_dir(dir)
        .map_err(io("reading", dir))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io("reading", dir))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let mut path = entry.path();
        let rel = |p: &Path| {
            p.strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            report
                .skipped
                .push((rel(&path), "the name is not valid UTF-8".into()));
            continue;
        };
        if is_ignored_name(&name) {
            continue;
        }
        let file_type = entry.file_type().map_err(io("reading", &path))?;
        if file_type.is_symlink() {
            report
                .skipped
                .push((rel(&path), "symbolic links are not followed".into()));
            continue;
        }
        let normalized = nfc(&name);
        if normalized != name {
            let target = path.with_file_name(&normalized);
            if same_file(&path, &target) {
                // A normalization-insensitive file system (APFS, ZFS with normalization)
                // already finds the file under its NFC name.
            } else if target.exists() {
                report.skipped.push((
                    rel(&path),
                    format!("its NFC form {normalized:?} exists as well"),
                ));
                continue;
            } else {
                report.renamed.push((rel(&path), rel(&target)));
                if !dry_run {
                    std::fs::rename(&path, &target).map_err(io("renaming", &path))?;
                    path = target;
                }
            }
        }
        if file_type.is_dir() {
            walk(root, &path, dry_run, report, files)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

/// Imports the library below the storage root. See the module documentation.
pub async fn import_library(
    db: &Db,
    bus: &EventBus,
    storage: &StorageRoot,
    cfg: &SorterConfig,
    options: &ImportOptions,
) -> Result<ImportReport, ImportError> {
    let library = storage.root().join(&cfg.library_root);
    if !library.is_dir() {
        return Err(ImportError::NoLibrary(library));
    }
    let mut report = ImportReport::default();
    let mut files = Vec::new();
    let root = storage.root().to_owned();
    walk(&root, &library, options.dry_run, &mut report, &mut files)?;

    let mut candidates: Vec<(LogicalPath, Placement)> = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .into_owned();
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
        if !options
            .extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(ext))
        {
            report.other_files += 1;
            continue;
        }
        let logical = match storage.to_logical(&file) {
            Ok(l) => l,
            Err(e) => {
                report.skipped.push((rel, e.to_string()));
                continue;
            }
        };
        let segments: Vec<&str> = logical.segments().skip(1).collect();
        match classify(&segments, cfg) {
            Ok(p) => candidates.push((logical.clone(), p)),
            Err(reason) => report.skipped.push((rel, reason)),
        }
    }
    report.found = candidates.len();

    for (path, placement) in candidates {
        match &placement {
            Placement::Artist { .. } => report.with_artist += 1,
            Placement::Unorganized { .. } => report.unorganized += 1,
            Placement::NoArtist { .. } => report.no_artist += 1,
        }
        let dry_run = options.dry_run;
        let p = path.clone();
        let pl = placement.clone();
        let outcome = db
            .call(move |c| {
                if videos::find_by_path(c, &p)?.is_some() {
                    return Ok(None);
                }
                let existing_artist = match pl.artist() {
                    Some(a) => artists::resolve(c, a)?,
                    None => None,
                };
                let new_artist = pl.artist().filter(|_| existing_artist.is_none());
                if dry_run {
                    return Ok(Some((None, new_artist.map(str::to_owned))));
                }
                let tx = c.transaction()?;
                let video_id = videos::insert(
                    &tx,
                    &NewVideo {
                        origin: Origin::Import,
                        original_name: p.file_name().to_owned(),
                        inbox_relpath: None,
                        path: Some(p.clone()),
                    },
                )?;
                let mut added = None;
                let artist_id = match pl.artist() {
                    Some(a) => {
                        let (id, created) = artists::find_or_create(&tx, a)?;
                        if created {
                            added = Some((id, a.to_owned()));
                        }
                        Some(id)
                    }
                    None => None,
                };
                videos::set_naming(&tx, video_id, artist_id, pl.title(), pl.rule())?;
                jobs::enqueue(&tx, &NewJob::new(JobKind::Probe, Some(video_id)))?;
                tx.commit()?;
                Ok(Some((
                    Some((video_id, added)),
                    new_artist.map(str::to_owned),
                )))
            })
            .await?;
        let Some((inserted, new_artist)) = outcome else {
            report.already_known += 1;
            continue;
        };
        report.imported += 1;
        if let Some(name) = new_artist {
            report.new_artists.insert(name);
        }
        if let Some((video_id, added)) = inserted {
            if let Some((artist_id, name)) = added {
                bus.publish(None, EventKind::ArtistAdded { artist_id, name });
            }
            bus.publish(Some(video_id), EventKind::VideoImported { path });
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    fn options(dry_run: bool) -> ImportOptions {
        ImportOptions {
            dry_run,
            extensions: vec!["mp4".into(), "mkv".into()],
        }
    }

    #[test]
    fn classifies_the_folder_structure() {
        let cfg = SorterConfig::default();
        assert_eq!(
            classify(&["jkl", "Lena Muster", "Sommerlied.mp4"], &cfg),
            Ok(Placement::Artist {
                artist: "Lena Muster".into(),
                title: "Sommerlied".into()
            })
        );
        assert_eq!(
            classify(
                &["jkl", "Lena Muster", "Lena Muster - Sommerlied.mp4"],
                &cfg
            ),
            Ok(Placement::Artist {
                artist: "Lena Muster".into(),
                title: "Sommerlied".into()
            })
        );
        assert_eq!(
            classify(&["_Unsortiert", "clip 1.mkv"], &cfg),
            Ok(Placement::Unorganized {
                title: "clip 1".into()
            })
        );
        assert_eq!(
            classify(&["_Ohne Künstler", "Ein Lied.mp4"], &cfg),
            Ok(Placement::NoArtist {
                title: "Ein Lied".into()
            })
        );
        assert!(classify(&["a.mp4"], &cfg).is_err());
        assert!(classify(&["abc", "Artist", "extra", "a.mp4"], &cfg).is_err());
        assert!(classify(&["_Unsortiert", "x", "a.mp4"], &cfg).is_err());
    }

    #[tokio::test]
    async fn imports_once_and_keeps_files_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageRoot::new(dir.path()).unwrap();
        storage.ensure_layout().unwrap();
        let root = storage.root().to_owned();
        touch(&root, "library/jkl/Lena Muster/Sommerlied.mp4");
        touch(&root, "library/jkl/Lena Muster/cover.jpg");
        touch(&root, "library/_Unsortiert/clip.mkv");
        touch(&root, "library/_Ohne Künstler/Ein Lied.mp4");
        touch(&root, "library/loose.mp4");
        touch(&root, "library/abc/.DS_Store");
        // NFD folder name ("Bjo\u{308}rk"), as macOS writes it over SMB.
        touch(&root, "library/abc/Bjo\u{308}rk/Joga.mp4");

        let db = Db::open_in_memory().unwrap();
        let bus = EventBus::default();
        let cfg = SorterConfig::default();

        let dry = import_library(&db, &bus, &storage, &cfg, &options(true))
            .await
            .unwrap();
        assert_eq!((dry.found, dry.imported, dry.already_known), (4, 4, 0));
        assert_eq!(dry.renamed.len(), 1);
        assert!(
            root.join("library/abc/Bjo\u{308}rk").exists(),
            "dry run renames nothing"
        );
        let count = db
            .call(|c| Ok(c.query_row("SELECT COUNT(*) FROM videos", [], |r| r.get::<_, i64>(0))?))
            .await
            .unwrap();
        assert_eq!(count, 0, "dry run writes nothing");

        let report = import_library(&db, &bus, &storage, &cfg, &options(false))
            .await
            .unwrap();
        assert_eq!(report.imported, 4);
        assert_eq!(
            (report.with_artist, report.unorganized, report.no_artist),
            (2, 1, 1)
        );
        assert_eq!(report.other_files, 1);
        assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
        assert_eq!(
            report.new_artists.iter().cloned().collect::<Vec<_>>(),
            vec!["Björk".to_owned(), "Lena Muster".to_owned()]
        );
        assert!(root.join("library/abc/Björk/Joga.mp4").exists());
        assert!(root.join("library/jkl/Lena Muster/Sommerlied.mp4").exists());

        let (video, artist, probe_jobs) = db
            .call(|c| {
                let p = LogicalPath::new("library/jkl/Lena Muster/Sommerlied.mp4").unwrap();
                let v = videos::find_by_path(c, &p)?.unwrap();
                let a = artists::get(c, v.artist_id.unwrap())?;
                let n: i64 =
                    c.query_row("SELECT COUNT(*) FROM jobs WHERE kind = 'probe'", [], |r| {
                        r.get(0)
                    })?;
                Ok((v, a, n))
            })
            .await
            .unwrap();
        assert_eq!(video.status, videos::VideoStatus::Imported);
        assert_eq!(video.title.as_deref(), Some("Sommerlied"));
        assert_eq!(video.sort_rule.as_deref(), Some("import"));
        assert_eq!(artist.name, "Lena Muster");
        assert_eq!(probe_jobs, 4);

        let again = import_library(&db, &bus, &storage, &cfg, &options(false))
            .await
            .unwrap();
        assert_eq!((again.imported, again.already_known), (0, 4));
    }
}
