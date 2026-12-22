//! The files of an extension, for the editor in the web UI.

use std::path::{Path, PathBuf};

use crate::ExtensionError;
use crate::manifest::valid_id;

/// The script every extension must have.
pub const SCRIPT: &str = "extension.rn";
/// Largest file the editor reads or writes.
const MAX_FILE: usize = 1024 * 1024;

/// Files of a new extension.
#[derive(Debug)]
pub struct Template {
    pub id: &'static str,
    pub title: &'static str,
    files: &'static [(&'static str, &'static str)],
}

macro_rules! example {
    ($folder:literal, $($file:literal),*) => {
        &[$(($file, include_str!(concat!("../examples/", $folder, "/", $file)))),*]
    };
}

pub const TEMPLATES: [Template; 3] = [
    Template {
        id: "blank",
        title: "Blank",
        files: example!("blank", "extension.rn"),
    },
    Template {
        id: "graphql-metadata",
        title: "GraphQL metadata",
        files: example!(
            "graphql-metadata",
            "extension.rn",
            "config.schema.json",
            "video.schema.json",
            "artist.schema.json",
            "find_artist.graphql",
            "find_video.graphql"
        ),
    },
    Template {
        id: "webhook",
        title: "Webhook",
        files: example!("webhook", "extension.rn", "config.schema.json"),
    },
];

/// A file in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInfo {
    pub name: String,
    pub size: u64,
}

fn io(path: &Path, source: std::io::Error) -> ExtensionError {
    ExtensionError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// Path of an editable file: a plain name directly in the extension's folder.
fn file_path(dir: &Path, id: &str, name: &str) -> Result<PathBuf, ExtensionError> {
    let plain = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if !valid_id(id) || !dir.join(id).is_dir() {
        return Err(ExtensionError::NotFound(format!("extension {id}")));
    }
    if !plain {
        return Err(ExtensionError::Invalid(format!(
            "file name {name:?}: use letters, digits, dots, - and _"
        )));
    }
    Ok(dir.join(id).join(name))
}

/// Creates the folder of a new extension from a template.
pub fn create(dir: &Path, id: &str, template: &str) -> Result<(), ExtensionError> {
    if !valid_id(id) {
        return Err(ExtensionError::Invalid(
            "the id may only contain lowercase letters, digits, - and _".into(),
        ));
    }
    let template = TEMPLATES
        .iter()
        .find(|t| t.id == template)
        .ok_or_else(|| ExtensionError::NotFound(format!("template {template}")))?;
    std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let folder = dir.join(id);
    match std::fs::create_dir(&folder) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ExtensionError::Invalid(format!("{id} exists already")));
        }
        r => r.map_err(|e| io(&folder, e))?,
    }
    for (name, text) in template.files {
        write(dir, id, name, text)?;
    }
    Ok(())
}

/// Deletes the folder of an extension. It is renamed first, so an extension that cannot be
/// deleted stays complete. A symbolic link is removed, not its target.
pub fn delete(dir: &Path, id: &str) -> Result<(), ExtensionError> {
    let folder = dir.join(id);
    if !valid_id(id) || !folder.is_dir() {
        return Err(ExtensionError::NotFound(format!("extension {id}")));
    }
    let doomed = dir.join(format!(".{id}.deleted"));
    // Left over if an earlier deletion was interrupted.
    match std::fs::remove_dir_all(&doomed) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(&doomed, e)),
        _ => {}
    }
    std::fs::rename(&folder, &doomed).map_err(|e| io(&folder, e))?;
    std::fs::remove_dir_all(&doomed).map_err(|e| io(&doomed, e))
}

/// Files of an extension, the script first.
pub fn list(dir: &Path, id: &str) -> Result<Vec<FileInfo>, ExtensionError> {
    let folder = dir.join(id);
    let mut files: Vec<FileInfo> = std::fs::read_dir(&folder)
        .map_err(|e| io(&folder, e))?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = std::fs::metadata(e.path()).ok()?;
            (meta.is_file() && file_path(dir, id, &name).is_ok()).then_some(FileInfo {
                name,
                size: meta.len(),
            })
        })
        .collect();
    files.sort_by(|a, b| (a.name != SCRIPT, &a.name).cmp(&(b.name != SCRIPT, &b.name)));
    Ok(files)
}

pub fn read(dir: &Path, id: &str, name: &str) -> Result<String, ExtensionError> {
    let path = file_path(dir, id, name)?;
    let bytes = std::fs::read(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ExtensionError::NotFound(format!("{id}/{name}")),
        _ => io(&path, e),
    })?;
    if bytes.len() > MAX_FILE {
        return Err(ExtensionError::Invalid(format!("{name} is too large")));
    }
    String::from_utf8(bytes)
        .map_err(|_| ExtensionError::Invalid(format!("{name} is not a text file")))
}

/// Writes a file through a temporary one, so a reader never sees half of it.
pub fn write(dir: &Path, id: &str, name: &str, text: &str) -> Result<(), ExtensionError> {
    let path = file_path(dir, id, name)?;
    if text.len() > MAX_FILE {
        return Err(ExtensionError::Invalid(format!("{name} is too large")));
    }
    // Browsers send line breaks of a text area as CRLF.
    let text = text.replace("\r\n", "\n");
    let temporary = dir.join(id).join(format!(".{name}.tmp"));
    std::fs::write(&temporary, text)
        .and_then(|()| std::fs::rename(&temporary, &path))
        .map_err(|e| io(&path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_stay_inside_the_extension() {
        let dir = tempfile::tempdir().unwrap();
        create(dir.path(), "demo", "blank").unwrap();
        assert!(matches!(
            create(dir.path(), "demo", "blank"),
            Err(ExtensionError::Invalid(_))
        ));
        write(dir.path(), "demo", "query.graphql", "a\r\nb").unwrap();
        assert_eq!(read(dir.path(), "demo", "query.graphql").unwrap(), "a\nb");
        let names: Vec<_> = list(dir.path(), "demo")
            .unwrap()
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, [SCRIPT, "query.graphql"]);
        for (id, name) in [
            ("demo", "../x"),
            ("demo", "/etc/passwd"),
            ("demo", ".hidden"),
            ("..", "x"),
            ("other", "x"),
        ] {
            assert!(write(dir.path(), id, name, "x").is_err(), "{id} {name}");
            assert!(read(dir.path(), id, name).is_err(), "{id} {name}");
        }
    }

    #[test]
    fn delete_removes_only_the_extension() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("extensions");
        create(&dir, "demo", "blank").unwrap();
        create(&dir, "other", "blank").unwrap();
        std::fs::create_dir_all(dir.join(".demo.deleted/old")).unwrap();
        std::fs::create_dir(dir.join("demo/sub")).unwrap();
        for id in ["", ".", "..", "../extensions", "missing"] {
            assert!(delete(&dir, id).is_err(), "{id:?}");
        }
        delete(&dir, "demo").unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["other"]);
    }

    #[cfg(unix)]
    #[test]
    fn delete_keeps_the_target_of_a_link() {
        let root = tempfile::tempdir().unwrap();
        let (dir, source) = (root.path().join("extensions"), root.path().join("source"));
        create(&source, "demo", "blank").unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(source.join("demo"), dir.join("demo")).unwrap();
        delete(&dir, "demo").unwrap();
        assert!(std::fs::symlink_metadata(dir.join("demo")).is_err());
        assert!(source.join("demo").join(SCRIPT).is_file());
    }
}
