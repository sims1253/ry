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
    let committed = fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!(
            "failed to read {}: {err}. Regenerate with:\n  cargo run -p ry-config --example generate-schema > ry.schema.json",
            path.display()
        )
    });
    assert_eq!(
        committed, generated,
        "ry.schema.json is out of date with ry-config.\nRegenerate it with:\n  cargo run -p ry-config --example generate-schema > ry.schema.json"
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
profile = "recommended"
preview = true
exclude = ["renv", "tests/snaps/**"]
include-build-ignored = ["vignettes/benchmark.R"]
check-test-fixtures = true
script-mode = "entrypoint"
script-working-dir = "scripts"
output-format = "json"
verbose = 2
quiet = 1
packages = ["dplyr", "ggplot2"]
globals = ["runtime_data", "generated_lookup"]
max-serialized-bytes = 16777216
typeshed = ["stubs", "../shared-r-stubs"]
typeshed-drift = "minor"
typeshed-trust = "audited"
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
    for trust in ["off", "authored", "formals-audited", "audited"] {
        fixtures.push((
            "typeshed-trust variant",
            format!("typeshed-trust = \"{trust}\"\n"),
        ));
    }
    for mode in ["pooled", "entrypoint"] {
        fixtures.push(("script-mode variant", format!("script-mode = \"{mode}\"\n")));
    }
    for profile in ["errors-only", "recommended", "strict"] {
        fixtures.push(("profile variant", format!("profile = \"{profile}\"\n")));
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
        (
            "invalid typeshed-trust enum",
            "typeshed-trust = \"strict\"\n",
        ),
        ("invalid output-format enum", "output-format = \"xml\"\n"),
        ("invalid profile enum", "profile = \"minimal\"\n"),
        ("invalid script-mode enum", "script-mode = \"module\"\n"),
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
        (
            "duplicate top-level kebab and snake aliases",
            "error-on-warning = true\nerror_on_warning = false\n",
        ),
        (
            "duplicate index kebab and snake aliases",
            "[index]\nmax-files = 100\nmax_files = 200\n",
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
fn snake_case_aliases_pass_schema_and_config_parser() {
    let validator = compile_committed_validator();
    let toml_text = r#"
error_on_warning = true
exit_zero = true
extend_select = ["RY003"]
include_build_ignored = ["vignettes/bench.R"]
check_test_fixtures = true
script_mode = "entrypoint"
script_working_dir = "scripts"
output_format = "json"
max_serialized_bytes = 4096
typeshed_drift = "minor"
typeshed_trust = "formals-audited"

[index]
max_files = 100
max_file_bytes = 4096
max_depth = 10

[[rule_overrides]]
paths = ["R/**"]
error = ["RY040"]
"#;
    let json = toml_to_json(toml_text);
    let errors: Vec<String> = validator
        .iter_errors(&json)
        .map(|err| err.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "snake_case alias fixture failed schema validation:\n{toml_text}\nerrors: {errors:#?}"
    );
    let cfg = load_config_from_toml(toml_text).expect("snake_case aliases remain supported");
    assert!(cfg.error_on_warning);
    assert!(cfg.exit_zero);
    assert_eq!(cfg.extend_select, vec!["RY003"]);
    assert_eq!(cfg.include_build_ignored, vec!["vignettes/bench.R"]);
    assert!(cfg.check_test_fixtures);
    assert_eq!(cfg.script_mode, ry_config::ScriptMode::Entrypoint);
    assert!(
        cfg.script_working_dir
            .as_deref()
            .is_some_and(|p| p.ends_with("scripts"))
    );
    assert_eq!(cfg.output_format, "json");
    assert_eq!(cfg.max_serialized_bytes, 4096);
    assert_eq!(cfg.typeshed_drift, ry_config::TypeshedDrift::Minor);
    assert_eq!(cfg.typeshed_trust, ry_config::TypeshedTrust::FormalsAudited);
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
