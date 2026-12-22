//! Finds extensions in the extensions folder and compiles them again when a file changes.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::files::SCRIPT;
use crate::manifest::{Manifest, valid_id};
use crate::script::host::{self, HostCtx};
use crate::script::{Compiled, Engine};

/// A compiled extension.
pub struct Loaded {
    pub dir: PathBuf,
    pub script: Compiled,
    pub manifest: Arc<Manifest>,
}

/// An extension folder.
#[derive(Clone)]
pub struct Entry {
    fingerprint: u64,
    /// The newest version that compiled. It stays in use while the files have an error.
    pub loaded: Option<Arc<Loaded>>,
    /// Why the current files cannot be used.
    pub error: Option<String>,
}

pub struct Registry {
    pub engine: Engine,
    pub dir: PathBuf,
    entries: RwLock<BTreeMap<String, Entry>>,
}

/// Changes when a file is added, removed or modified. Follows subfolders two levels deep.
fn fingerprint(dir: &Path) -> u64 {
    fn visit(
        dir: &Path,
        depth: usize,
        out: &mut Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
    ) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if depth > 0 {
                    visit(&path, depth - 1, out);
                }
            } else {
                out.push((path, meta.len(), meta.modified().ok()));
            }
        }
    }
    let mut files = Vec::new();
    visit(dir, 2, &mut files);
    files.sort();
    let mut hasher = DefaultHasher::new();
    files.hash(&mut hasher);
    hasher.finish()
}

impl Registry {
    pub fn new(engine: Engine, dir: PathBuf) -> Self {
        Self {
            engine,
            dir,
            entries: RwLock::default(),
        }
    }

    pub fn entries(&self) -> BTreeMap<String, Entry> {
        self.entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn entry(&self, id: &str) -> Option<Entry> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        entries.get(id).cloned()
    }

    /// Loads new and changed extensions and drops removed ones. Blocking.
    pub fn scan(&self) {
        let folders = match std::fs::read_dir(&self.dir) {
            Ok(f) => f,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(dir = %self.dir.display(), error = %e, "reading the extensions folder failed");
                }
                return;
            }
        };
        let old = self.entries();
        let mut found = BTreeMap::new();
        for folder in folders.flatten() {
            let dir = folder.path();
            let Ok(id) = folder.file_name().into_string() else {
                continue;
            };
            if !valid_id(&id) || !dir.join(SCRIPT).is_file() {
                continue;
            }
            let fingerprint = fingerprint(&dir);
            let entry = match old.get(&id) {
                Some(e) if e.fingerprint == fingerprint => e.clone(),
                previous => self.load(&id, dir, fingerprint, previous),
            };
            found.insert(id, entry);
        }
        *self.entries.write().unwrap_or_else(|e| e.into_inner()) = found;
    }

    fn load(&self, id: &str, dir: PathBuf, fingerprint: u64, previous: Option<&Entry>) -> Entry {
        match self.compile(id, &dir) {
            Ok(loaded) => {
                tracing::info!(extension = id, version = %loaded.manifest.version, "extension loaded");
                Entry {
                    fingerprint,
                    loaded: Some(Arc::new(loaded)),
                    error: None,
                }
            }
            Err(error) => {
                tracing::warn!(extension = id, error, "loading the extension failed");
                Entry {
                    fingerprint,
                    loaded: previous.and_then(|p| p.loaded.clone()),
                    error: Some(error),
                }
            }
        }
    }

    fn compile(&self, id: &str, dir: &Path) -> Result<Loaded, String> {
        let text = std::fs::read_to_string(dir.join(SCRIPT))
            .map_err(|e| format!("cannot read {SCRIPT}: {e}"))?;
        let script = self.engine.compile(SCRIPT, &text)?;
        if !self.engine.has_function(&script, "meta") {
            return Err("the script has no `pub fn meta()`".into());
        }
        let ctx = HostCtx::new(id, dir.to_owned(), None);
        let (meta, _) = host::with_installed(ctx, || self.engine.call(&script, "meta", None));
        let manifest = Manifest::parse(id, dir, meta?, |f| self.engine.has_function(&script, f))?;
        Ok(Loaded {
            dir: dir.to_owned(),
            script,
            manifest: Arc::new(manifest),
        })
    }
}
