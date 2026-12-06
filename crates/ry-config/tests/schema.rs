use jsonschema::Validator;
use ry_config::{Config, OUTPUT_FORMATS, SCHEMA_URI, config_schema_json};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ry-config sits under <workspace>/crates/ry-config")
        .to_path_buf()
}

fn schema_path() -> PathBuf {
    workspace_root().join("ry.schema.json")
}

fn load_committed_schema() -> Value {
    let text = fs::read_to_string(schema_path()).expect("read committed ry.schema.json");
    serde_json::from_str(&text).expect("parse committed ry.schema.json as JSON")
}

fn compile_committed_validator() -> Validator {
    let schema = load_committed_schema();
    jsonschema::draft7::new(&schema).expect("ry.schema.json must compile as Draft-07 JSON Schema")
}

fn toml_to_json(source: &str) -> Value {
    let value: toml::Value = toml::from_str(source).expect("fixture must be valid TOML");
    serde_json::to_value(value).expect("TOML value converts to JSON")
}

fn load_config_from_toml(source: &str) -> Result<Config, ry_config::ConfigError> {
    let dir = TempDir::new().expect("create tempdir");
    let path = dir.path().join("ry.toml");
    fs::write(&path, source).expect("write ry.toml fixture");
    Config::load_file(&path)
}

#[test]
fn committed_schema_matches_generated_schema() {
    let generated = config_schema_json();
    let path = schema_path();
    if std::env::var_os("UPDATE_RY_SCHEMA").is_some() {
        fs::write(&path, &generated).expect("update ry.schema.json");
        return;
    }
    let committed = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "failed to read {}: {err}. Regenerate with:\n  UPDATE_RY_SCHEMA=1 cargo test -p ry-config --test schema",
            path.display()
        )
    });
    assert_eq!(
        committed, generated,
        "ry.schema.json is out of date with ry-config.\nRegenerate it with:\n  UPDATE_RY_SCHEMA=1 cargo test -p ry-config --test schema\nor:\n  cargo run -p ry-config --example generate-schema > ry.schema.json"
    );
}

#[test]
fn committed_schema_is_valid_draft07_meta_schema() {
    let schema = load_committed_schema();
    assert_eq!(
        schema.get("$schema").and_then(Value::as_str),
        Some("http://json-schema.org/draft-07/schema#")
    );
    assert_eq!(schema.get("$id").and_then(Value::as_str), Some(SCHEMA_URI));
    assert!(
        jsonschema::meta::is_valid(&schema),
        "ry.schema.json must satisfy the Draft-07 meta-schema"
    );
    let _validator = compile_committed_validator();
}

#[test]
fn valid_ry_toml_fixtures_pass_schema_and_loader() {
    let validator = compile_committed_validator();

    let mut fixtures: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("minimal", "error-on-warning = true\n".to_string()),
        ("explicit empty select", "select = []\n".to_string()),
        (
            "full config covering every key",
            r#"
error-on-warning = true
exit-zero = false
error = ["RY040"]
warn = ["RY070", "invalid-arithmetic"]
ignore = ["RY033"]
select = ["RY010", "RY040"]
extend-select = ["RY003"]
preview = true
exclude = ["renv", "tests/snaps/**"]
include-build-ignored = ["vignettes/benchmark.R"]
check-test-fixtures = true
output-format = "json"
verbose = 2
quiet = 1
packages = ["dplyr", "ggplot2"]
globals = ["runtime_data", "generated_lookup"]
max-serialized-bytes = 16777216
typeshed = ["stubs", "../shared-r-stubs"]
typeshed-drift = "minor"
baseline = "ry-baseline.json"

[index]
max-files = 20000
max-file-bytes = 2097152
max-depth = 64

[reports]
enabled = true

[[environments]]
name = "shiny"
bindings = ["input", "output", "session"]
paths = ["inst/shiny/**"]

[annotations.typehint]
adopt = true
version = "0.1.0"
paths = ["R/**"]

[[rule-overrides]]
paths = ["R/**"]
error = ["RY040"]
warn = ["RY070"]
ignore = ["RY033"]
"#
            .to_string(),
        ),
        (
            "boundary numeric limits",
            r#"
max-serialized-bytes = 1
verbose = 0
quiet = 255

[index]
max-files = 1
max-file-bytes = 1
max-depth = 1
"#
            .to_string(),
        ),
        (
            "max serialized bytes upper bound",
            "max-serialized-bytes = 268435456\n".to_string(),
        ),
        (
            "environment profile with only required name",
            "[[environments]]\nname = \"minimal\"\n".to_string(),
        ),
        (
            "rule override with only required paths",
            "[[rule-overrides]]\npaths = [\"R/**\"]\n".to_string(),
        ),
        (
            "disabled typehint adoption without version or paths",
            "[annotations.typehint]\nadopt = false\n".to_string(),
        ),
    ];

    for format in OUTPUT_FORMATS {
        fixtures.push((
            "output-format variant",
            format!("output-format = \"{format}\"\n"),
        ));
    }
    for drift in ["major", "minor", "off"] {
        fixtures.push((
            "typeshed-drift variant",
            format!("typeshed-drift = \"{drift}\"\n"),
        ));
    }

    for (name, toml_text) in fixtures {
        let json = toml_to_json(&toml_text);
        let errors: Vec<String> = validator
            .iter_errors(&json)
            .map(|err| err.to_string())
            .collect();
        assert!(
            errors.is_empty(),
            "valid fixture `{name}` failed schema validation:\n{}\nerrors: {errors:#?}",
            toml_text
        );
        load_config_from_toml(&toml_text).unwrap_or_else(|err| {
            panic!("valid fixture `{name}` failed Config::load_file: {err}\n{toml_text}")
        });
    }
}

#[test]
fn invalid_ry_toml_fixtures_fail_schema_validation() {
    let validator = compile_committed_validator();

    let invalid_cases = [
        ("unknown top-level key", "bogus = 5\n"),
        ("misspelled top-level key", "error-on-warn = true\n"),
        ("unknown key in [index]", "[index]\nmax-size = 10\n"),
        ("unknown key in [reports]", "[reports]\nextra = true\n"),
        (
            "unknown key in [annotations]",
            "[annotations]\nunknown = {}\n",
        ),
        (
            "unknown key in [annotations.typehint]",
            "[annotations.typehint]\nextra = true\n",
        ),
        (
            "unknown key in [[environments]]",
            "[[environments]]\nname = \"shiny\"\nextra = true\n",
        ),
        (
            "unknown key in [[rule-overrides]]",
            "[[rule-overrides]]\npaths = [\"R/**\"]\nextra = []\n",
        ),
        ("wrong type for boolean", "error-on-warning = \"true\"\n"),
        ("wrong type for string list", "packages = \"dplyr\"\n"),
        ("wrong item type in string list", "exclude = [123]\n"),
        ("wrong type for [reports] table", "reports = true\n"),
        ("wrong type for [index] table", "index = \"fast\"\n"),
        ("negative verbose", "verbose = -1\n"),
        ("overflow verbose (> u8)", "verbose = 256\n"),
        ("negative quiet", "quiet = -1\n"),
        ("overflow quiet (> u8)", "quiet = 256\n"),
        (
            "invalid typeshed-drift enum",
            "typeshed-drift = \"patch\"\n",
        ),
        ("invalid output-format enum", "output-format = \"xml\"\n"),
        ("zero max-serialized-bytes", "max-serialized-bytes = 0\n"),
        (
            "max-serialized-bytes above 256 MiB",
            "max-serialized-bytes = 268435457\n",
        ),
        ("zero index.max-files", "[index]\nmax-files = 0\n"),
        ("zero index.max-file-bytes", "[index]\nmax-file-bytes = 0\n"),
        ("zero index.max-depth", "[index]\nmax-depth = 0\n"),
        (
            "environment missing required name",
            "[[environments]]\nbindings = [\"input\"]\n",
        ),
        (
            "rule-overrides missing required paths",
            "[[rule-overrides]]\nerror = [\"RY040\"]\n",
        ),
        (
            "rule-overrides with empty paths",
            "[[rule-overrides]]\npaths = []\nerror = [\"RY040\"]\n",
        ),
        (
            "typehint adopt without version",
            "[annotations.typehint]\nadopt = true\npaths = [\"R/**\"]\n",
        ),
        (
            "typehint adopt with unsupported version",
            "[annotations.typehint]\nadopt = true\nversion = \"0.2.0\"\npaths = [\"R/**\"]\n",
        ),
        (
            "typehint adopt with empty paths",
            "[annotations.typehint]\nadopt = true\nversion = \"0.1.0\"\npaths = []\n",
        ),
        (
            "typehint adopt without paths",
            "[annotations.typehint]\nadopt = true\nversion = \"0.1.0\"\n",
        ),
    ];

    for (name, toml_text) in invalid_cases {
        let json = toml_to_json(toml_text);
        assert!(
            !validator.is_valid(&json),
            "invalid fixture `{name}` unexpectedly passed schema validation:\n{toml_text}"
        );
    }
}

#[test]
fn docs_configuration_ry_toml_examples_validate_against_schema() {
    let validator = compile_committed_validator();
    let docs_path = workspace_root().join("docs/configuration.md");
    let content = fs::read_to_string(&docs_path).expect("read docs/configuration.md");

    let mut in_toml = false;
    let mut current = String::new();
    let mut validated = 0usize;

    for line in content.lines() {
        let trimmed = line.trim();
        if !in_toml {
            if let Some(lang) = trimmed.strip_prefix("```")
                && lang.trim() == "toml"
            {
                in_toml = true;
                current.clear();
            }
            continue;
        }
        if trimmed == "```" {
            in_toml = false;
            // Skip editor-tool snippets (e.g. `.taplo.toml` rules) that are not `ry.toml` files.
            if current.contains("[[rule]]") {
                continue;
            }
            let json = toml_to_json(&current);
            let errors: Vec<String> = validator
                .iter_errors(&json)
                .map(|err| err.to_string())
                .collect();
            assert!(
                errors.is_empty(),
                "TOML snippet in docs/configuration.md failed schema validation:\n{current}\nerrors: {errors:#?}"
            );
            load_config_from_toml(&current).unwrap_or_else(|err| {
                panic!("TOML snippet in docs/configuration.md failed Config::load_file: {err}\n{current}")
            });
            validated += 1;
        } else {
            current.push_str(line);
            current.push('\n');
        }
    }

    assert!(
        validated >= 4,
        "expected to validate at least 4 ry.toml examples from docs/configuration.md, validated {validated}"
    );
}

#[test]
fn snake_case_aliases_remain_accepted_by_config_parser() {
    let toml_text = r#"
error_on_warning = true
exit_zero = true
extend_select = ["RY003"]
include_build_ignored = ["vignettes/bench.R"]
check_test_fixtures = true
output_format = "json"
max_serialized_bytes = 4096
typeshed_drift = "minor"

[index]
max_files = 100
max_file_bytes = 4096
max_depth = 10

[[rule_overrides]]
paths = ["R/**"]
error = ["RY040"]
"#;
    let cfg = load_config_from_toml(toml_text).expect("snake_case aliases remain supported");
    assert!(cfg.error_on_warning);
    assert!(cfg.exit_zero);
    assert_eq!(cfg.extend_select, vec!["RY003"]);
    assert_eq!(cfg.include_build_ignored, vec!["vignettes/bench.R"]);
    assert!(cfg.check_test_fixtures);
    assert_eq!(cfg.output_format, "json");
    assert_eq!(cfg.max_serialized_bytes, 4096);
    assert_eq!(cfg.typeshed_drift, ry_config::TypeshedDrift::Minor);
    assert_eq!(cfg.index.max_files, 100);
    assert_eq!(cfg.index.max_file_bytes, 4096);
    assert_eq!(cfg.index.max_depth, 10);
    assert_eq!(cfg.rule_overrides.len(), 1);
}

#[test]
fn vscode_extension_associates_ry_toml_with_schema_uri() {
    let pkg_path = workspace_root().join("editors/code/package.json");
    let text = fs::read_to_string(&pkg_path).expect("read editors/code/package.json");
    let pkg: Value = serde_json::from_str(&text).expect("parse editors/code/package.json");
    let entries = pkg
        .pointer("/contributes/tomlValidation")
        .and_then(Value::as_array)
        .expect("editors/code/package.json must contribute tomlValidation");
    let matched = entries.iter().any(|entry| {
        entry.get("fileMatch").and_then(Value::as_str) == Some("ry.toml")
            && entry.get("url").and_then(Value::as_str) == Some(SCHEMA_URI)
    });
    assert!(
        matched,
        "expected contributes.tomlValidation to associate `ry.toml` with {SCHEMA_URI}, got {entries:?}"
    );
}
