//! JSON Schema generation for `ry.toml`.
//!
//! The schema is derived directly from [`crate::Config`] via `schemars` so
//! field names, types, defaults, doc comments, and structural constraints stay
//! coupled to the Rust configuration model.

use crate::config::{AUDITED_TYPEHINT_VERSION, Config, DEFAULT_OUTPUT_FORMAT, OUTPUT_FORMATS};
use schemars::generate::SchemaSettings;
use schemars::{Schema, SchemaGenerator, json_schema};
use serde_json::json;

/// Canonical published URL of `ry.schema.json` on the default branch.
pub const SCHEMA_URI: &str = "https://raw.githubusercontent.com/sims1253/ry/main/ry.schema.json";

/// Build the Draft-07 JSON Schema for `ry.toml`.
///
/// Draft-07 is used for broad compatibility with TOML language servers and
/// editor integrations such as Taplo / Even Better TOML and SchemaStore.
pub fn config_schema() -> Schema {
    let mut schema = SchemaSettings::draft07()
        .into_generator()
        .into_root_schema_for::<Config>();
    schema.insert("$id".to_string(), json!(SCHEMA_URI));
    schema
}

/// Render [`config_schema`] as pretty-printed JSON with a trailing newline.
pub fn config_schema_json() -> String {
    let mut out = serde_json::to_string_pretty(&config_schema())
        .expect("Config JSON Schema always serializes");
    out.push('\n');
    out
}

pub(crate) fn output_format_schema(_generator: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "enum": OUTPUT_FORMATS,
        "default": DEFAULT_OUTPUT_FORMAT,
    })
}

pub(crate) fn add_snake_case_aliases(schema: &mut Schema) {
    let Some(properties) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    let mut pairs: Vec<(String, String, serde_json::Value)> = properties
        .iter()
        .filter(|(key, _)| key.contains('-'))
        .map(|(key, prop_schema)| {
            let snake = key.replace('-', "_");
            let mut alias_schema = prop_schema.clone();
            if let Some(obj) = alias_schema.as_object_mut() {
                obj.insert(
                    "description".to_string(),
                    json!(format!("Snake-case alias for `{key}`.")),
                );
            }
            (key.clone(), snake, alias_schema)
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut exclusions = Vec::with_capacity(pairs.len());
    for (kebab, snake, alias_schema) in pairs {
        properties.entry(snake.clone()).or_insert(alias_schema);
        exclusions.push(json!({ "not": { "required": [kebab, snake] } }));
    }
    if !exclusions.is_empty() {
        let all_of = schema
            .ensure_object()
            .entry("allOf")
            .or_insert_with(|| json!([]));
        if let Some(arr) = all_of.as_array_mut() {
            arr.extend(exclusions);
        }
    }
}

pub(crate) fn index_default_kebab_case(schema: &mut Schema) {
    if let Some(default) = schema
        .get_mut("default")
        .and_then(serde_json::Value::as_object_mut)
    {
        let entries: Vec<(String, serde_json::Value)> = std::mem::take(default)
            .into_iter()
            .map(|(key, value)| (key.replace('_', "-"), value))
            .collect();
        default.extend(entries);
    }
}

pub(crate) fn require_rule_override_paths(schema: &mut Schema) {
    schema.insert("required".to_string(), json!(["paths"]));
    if let Some(paths) = schema
        .get_mut("properties")
        .and_then(|props| props.get_mut("paths"))
        .and_then(serde_json::Value::as_object_mut)
    {
        paths.remove("default");
    }
}

pub(crate) fn require_complete_typehint_adoption(schema: &mut Schema) {
    schema.insert(
        "if".to_string(),
        json!({
            "properties": {
                "adopt": { "const": true }
            },
            "required": ["adopt"]
        }),
    );
    schema.insert(
        "then".to_string(),
        json!({
            "required": ["version", "paths"],
            "properties": {
                "version": { "const": AUDITED_TYPEHINT_VERSION },
                "paths": { "minItems": 1 }
            }
        }),
    );
}
