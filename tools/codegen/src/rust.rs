//! Rust-Typen aus dem gebündelten Schema (typify).

use anyhow::{Context, Result, anyhow};
use schemars::schema::{RootSchema, Schema};
use serde_json::Value;
use typify::{TypeSpace, TypeSpaceSettings};

/// Erzeugt den formatierten Rust-Quelltext aller Typen aus `bundle`.
pub fn generate(bundle: &Value) -> Result<String> {
    let defs = bundle["$defs"]
        .as_object()
        .ok_or_else(|| anyhow!("Bundle ohne $defs"))?;
    let mut definitions = schemars::Map::new();
    for (name, def) in defs {
        let schema: Schema = serde_json::from_value(def.clone())
            .with_context(|| format!("Schema {name} ist für typify nicht lesbar"))?;
        definitions.insert(name.clone(), schema);
    }
    let root = RootSchema {
        definitions,
        ..RootSchema::default()
    };

    // Alle Typen müssen vergleichbar sein (Roundtrip-Tests, Handler-Logik).
    let mut settings = TypeSpaceSettings::default();
    settings.map_typespace_settings(|s| {
        s.with_required_trait(typify::typespace::TypespaceTrait::PartialEq)
    });
    let mut space = TypeSpace::new(&settings);
    space
        .add_root_schema(root)
        .context("typify: Schemas konnten nicht umgesetzt werden")?;

    let file: syn::File =
        syn::parse2(space.to_stream()?).context("typify-Ausgabe ist kein Rust")?;
    Ok(prettyplease::unparse(&file))
}
