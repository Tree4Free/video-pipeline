//! Bündelt alle JSON-Schemas unter `schemas/` zu **einem** Wurzelschema mit `$defs`.
//!
//! typify und datamodel-code-generator können keine relativen Datei-`$ref`s zwischen
//! mehreren Schemadateien auflösen. Der Bundler vergibt deshalb jeder Datei einen festen
//! Typnamen (unabhängig vom deutschen `title`) und schreibt alle Referenzen auf
//! `#/$defs/<Typname>` um.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};

/// Verzeichnisse unterhalb von `schemas/`, deren `*.schema.json` gebündelt werden.
const SCHEMA_DIRS: &[&str] = &["defs", "events", "commands", "queries", "config"];

/// Wandelt `video.probed.v1` / `probe-info` / `duplicate_detected` in PascalCase um.
pub fn pascal_case(name: &str) -> String {
    name.split(['.', '-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>(),
                None => String::new(),
            }
        })
        .collect()
}

/// Typname einer Schemadatei, relativ zu `schemas/` (z. B. `events/video.probed.v1.schema.json`).
pub fn type_name_for(rel: &Path) -> Result<String> {
    let file = rel
        .file_name()
        .and_then(|f| f.to_str())
        .ok_or_else(|| anyhow!("ungültiger Dateiname: {}", rel.display()))?;
    let stem = file
        .strip_suffix(".schema.json")
        .ok_or_else(|| anyhow!("keine *.schema.json-Datei: {}", rel.display()))?;
    let dir = rel.parent().and_then(|p| p.to_str()).unwrap_or("");
    Ok(match dir {
        "" => pascal_case(stem),
        "defs" => pascal_case(stem),
        // `video.probed.v1` -> `VideoProbedV1`
        "events" | "commands" | "queries" => pascal_case(stem),
        "config" => format!("{}Config", pascal_case(stem)),
        other => bail!("unbekanntes Schema-Verzeichnis: {other}"),
    })
}

/// Typname für einen Katalogeintrag (`type` + `version`), z. B. `video.probed`/1 → `VideoProbedV1`.
pub fn payload_type_name(ty: &str, version: u64) -> String {
    format!("{}V{version}", pascal_case(ty))
}

struct SchemaFile {
    rel: PathBuf,
    type_name: String,
    value: Value,
}

fn collect_files(schemas_dir: &Path) -> Result<Vec<SchemaFile>> {
    let mut paths = vec![PathBuf::from("envelope.schema.json")];
    for dir in SCHEMA_DIRS {
        let mut entries: Vec<PathBuf> = fs::read_dir(schemas_dir.join(dir))
            .with_context(|| format!("lese {dir}/"))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|f| f.to_str())
                    .is_some_and(|f| f.ends_with(".schema.json"))
            })
            .collect();
        entries.sort();
        for p in entries {
            paths.push(Path::new(dir).join(p.file_name().expect("file name")));
        }
    }
    paths
        .into_iter()
        .map(|rel| {
            let full = schemas_dir.join(&rel);
            let text =
                fs::read_to_string(&full).with_context(|| format!("lese {}", full.display()))?;
            let value: Value =
                serde_json::from_str(&text).with_context(|| format!("parse {}", full.display()))?;
            Ok(SchemaFile {
                type_name: type_name_for(&rel)?,
                rel,
                value,
            })
        })
        .collect()
}

/// Normalisiert `a/b/../c` ohne Dateisystemzugriff.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

struct Rewriter<'a> {
    file: &'a SchemaFile,
    /// relativer Pfad -> Typname aller Dateien
    names: &'a BTreeMap<PathBuf, String>,
}

impl Rewriter<'_> {
    fn local_def_name(&self, local: &str) -> String {
        format!("{}{}", self.file.type_name, capitalize(local))
    }

    fn rewrite_ref(&self, r: &str) -> Result<String> {
        if let Some(local) = r.strip_prefix("#/$defs/") {
            return Ok(format!("#/$defs/{}", self.local_def_name(local)));
        }
        if r.contains('#') {
            bail!("{}: nicht unterstützte $ref '{r}'", self.file.rel.display());
        }
        let base = self.file.rel.parent().unwrap_or(Path::new(""));
        let target = normalize(&base.join(r));
        let name = self.names.get(&target).ok_or_else(|| {
            anyhow!(
                "{}: $ref '{r}' zeigt auf unbekannte Datei",
                self.file.rel.display()
            )
        })?;
        Ok(format!("#/$defs/{name}"))
    }

    fn walk(&self, v: &mut Value) -> Result<()> {
        match v {
            Value::Object(map) => {
                // Codegen-only: `"default": null` bei nullable Feldern (typify lehnt es ab).
                // Ein nicht gesetztes optionales Feld ist ohnehin `None`/`null`.
                if map.get("default") == Some(&Value::Null) && map.contains_key("type") {
                    map.remove("default");
                }
                // Codegen-only: `allOf` mit `contains`/`maxContains` auf Arrays (Eindeutigkeit je
                // Kriterium) erzeugt bei typify einen leeren Enum. Rein validierend; die Tests
                // prüfen weiter gegen das Originalschema.
                if map.get("type") == Some(&Value::String("array".into())) {
                    map.remove("allOf");
                }
                if let Some(Value::String(r)) = map.get("$ref") {
                    let new = self.rewrite_ref(r)?;
                    map.insert("$ref".into(), Value::String(new));
                }
                for (key, child) in map.iter_mut() {
                    // Werte unter "properties"/"$defs" sind Schemata, ihre Schlüssel aber keine
                    // Schlüsselwörter; `walk` behandelt sie trotzdem korrekt, weil nur das
                    // Schlüsselwort "$ref" mit String-Wert umgeschrieben wird.
                    if key != "$ref" {
                        self.walk(child)?;
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.walk(item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Baut das gebündelte Wurzelschema. Deterministisch: Dateien werden sortiert gelesen,
/// `serde_json::Map` ist (ohne `preserve_order`) nach Schlüsseln sortiert.
pub fn bundle(schemas_dir: &Path) -> Result<Value> {
    let files = collect_files(schemas_dir)?;
    let names: BTreeMap<PathBuf, String> = files
        .iter()
        .map(|f| (f.rel.clone(), f.type_name.clone()))
        .collect();

    let mut defs = Map::new();
    for file in &files {
        let rewriter = Rewriter {
            file,
            names: &names,
        };
        let mut root = file.value.clone();
        let obj = root
            .as_object_mut()
            .ok_or_else(|| anyhow!("{}: Wurzel ist kein Objekt", file.rel.display()))?;
        obj.remove("$schema");
        obj.remove("$id");
        obj.insert("title".into(), Value::String(file.type_name.clone()));
        let local_defs = obj.remove("$defs");
        simplify(&file.rel, obj);
        rewriter.walk(&mut root)?;
        if let Some(Value::Object(local)) = local_defs {
            for (key, mut def) in local {
                rewriter.walk(&mut def)?;
                defs.insert(rewriter.local_def_name(&key), def);
            }
        }
        if defs.insert(file.type_name.clone(), root).is_some() {
            bail!("doppelter Typname {}", file.type_name);
        }
    }

    let mut out = Map::new();
    out.insert(
        "$schema".into(),
        Value::String("https://json-schema.org/draft/2020-12/schema".into()),
    );
    out.insert("$defs".into(), Value::Object(defs));
    Ok(Value::Object(out))
}

/// Codegen-only-Vereinfachungen für Konstrukte, die typify nicht abbilden kann. Sie sind
/// rein validierend (ändern die Form der Typen nicht); Tests prüfen weiter gegen das
/// Originalschema.
fn simplify(rel: &Path, obj: &mut Map<String, Value>) {
    // `trash.purge.v1`: `oneOf` + `not` steuert nur, welches der optionalen Felder gesetzt ist.
    if rel.ends_with("commands/trash.purge.v1.schema.json") {
        obj.remove("oneOf");
    }
    // `library.reencoded.v1` / `encode.select.v1`: `allOf`/`if` fordert nur Felder je nach
    // `outcome` bzw. `action`; typify soll flache Structs mit `Option`-Feldern erzeugen.
    if rel.ends_with("events/library.reencoded.v1.schema.json")
        || rel.ends_with("commands/encode.select.v1.schema.json")
    {
        obj.remove("allOf");
        obj.remove("if");
        obj.remove("then");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schemas_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas")
    }

    #[test]
    fn type_names_from_file_names() {
        let n = |p: &str| type_name_for(Path::new(p)).unwrap();
        assert_eq!(n("defs/probe-info.schema.json"), "ProbeInfo");
        assert_eq!(n("defs/video-id.schema.json"), "VideoId");
        assert_eq!(n("events/video.probed.v1.schema.json"), "VideoProbedV1");
        assert_eq!(
            n("commands/encode.requested.v1.schema.json"),
            "EncodeRequestedV1"
        );
        assert_eq!(
            n("events/video.duplicate_detected.v1.schema.json"),
            "VideoDuplicateDetectedV1"
        );
        assert_eq!(n("config/hash-service.schema.json"), "HashServiceConfig");
        assert_eq!(n("envelope.schema.json"), "Envelope");
        assert_eq!(payload_type_name("video.probed", 1), "VideoProbedV1");
    }

    #[test]
    fn rewrites_relative_file_refs() {
        let b = bundle(&schemas_dir()).unwrap();
        let probed = &b["$defs"]["VideoProbedV1"]["properties"];
        assert_eq!(probed["video_id"]["$ref"], "#/$defs/VideoId");
        assert_eq!(probed["probe"]["$ref"], "#/$defs/ProbeInfo");
        // Geschwister-Datei im selben Verzeichnis (`percent.schema.json`)
        let text = serde_json::to_string(&b).unwrap();
        // Beschreibungstexte dürfen Dateinamen nennen, `$ref`s nicht.
        assert!(!text.contains(".schema.json\""), "Datei-Refs übrig");
        assert!(!text.contains("\"$ref\":\"../"), "relative Refs übrig");
    }

    #[test]
    fn namespaces_local_defs() {
        let b = bundle(&schemas_dir()).unwrap();
        let defs = b["$defs"].as_object().unwrap();
        assert!(defs.contains_key("EncoderConfigProfile"));
        assert!(defs.contains_key("QualityComparisonCriterion"));
        assert!(!defs.contains_key("Profile"));
    }

    #[test]
    fn simplify_flattens_conditional_payloads() {
        let b = bundle(&schemas_dir()).unwrap();
        for name in ["LibraryReencodedV1", "EncodeSelectV1"] {
            let def = b["$defs"][name].as_object().unwrap();
            for key in ["allOf", "if", "then"] {
                assert!(!def.contains_key(key), "{name} hat noch `{key}`");
            }
        }
    }

    #[test]
    fn bundle_is_deterministic() {
        let a = serde_json::to_string(&bundle(&schemas_dir()).unwrap()).unwrap();
        let b = serde_json::to_string(&bundle(&schemas_dir()).unwrap()).unwrap();
        assert_eq!(a, b);
    }
}
