//! Version drift (#811): an embedded stub whose package is installed at a
//! release far from the audited one keeps its names and formals but loses
//! its types, so ry can only check less.

use std::fs;
use std::path::Path;

use ry_testkit::{CliOutput, ry};

use crate::support::{check, install_namespace};

/// `vctrs::vec_size()` returns an integer, so calling its result is RY070,
/// and its only formal is `x`, so `bogus =` is RY090.
const SOURCE: &str = "library(vctrs)\nn <- vec_size(1:3)\nn()\nvec_size(1:3, bogus = 1)\n";

/// A library holding vctrs at `version` (audited: 0.7.3), or a vctrs with
/// no DESCRIPTION when `version` is `None`.
fn library(root: &Path, version: Option<&str>) -> std::path::PathBuf {
    let library = root.join("library");
    install_namespace(&library, "vctrs", "vec_size");
    if let Some(version) = version {
        fs::write(
            library.join("vctrs/DESCRIPTION"),
            format!("Package: vctrs\nVersion: {version}\n"),
        )
        .unwrap();
    }
    library
}

fn run(version: Option<&str>, config: Option<&str>) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let library = library(tmp.path(), version);
    fs::write(tmp.path().join("main.R"), SOURCE).unwrap();
    if let Some(config) = config {
        fs::write(tmp.path().join("ry.toml"), config).unwrap();
    }
    let output = check()
        .cwd(tmp.path())
        .args(["main.R", "--output-format", "json"])
        .env_remove("RY_NO_INSTALLED_LIBRARIES")
        .env("R_LIBS", &library)
        .run();
    codes(&output)
}

fn codes(output: &CliOutput) -> Vec<String> {
    output
        .json()
        .as_array()
        .unwrap_or_else(|| panic!("{output:?}"))
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn major_drift_drops_return_types_but_keeps_formals() {
    let trusted = ["RY070", "RY090"];
    // Audited release, a patch or minor away, and unreadable versions keep
    // the stub's types.
    for version in [
        Some("0.7.3"),
        Some("0.7.9"),
        Some("0.8.0"),
        Some("dev"),
        None,
    ] {
        assert_eq!(run(version, None), trusted, "{version:?}");
    }
    // A major release away: the return type is unknown, the formals stay.
    assert_eq!(run(Some("1.0.0"), None), ["RY090"]);
    assert_eq!(run(Some("0.6.5"), None), trusted, "older minor");
    // The threshold is configurable.
    assert_eq!(
        run(Some("0.8.0"), Some("typeshed-drift = \"minor\"\n")),
        ["RY090"]
    );
    assert_eq!(
        run(Some("1.0.0"), Some("typeshed-drift = \"off\"\n")),
        trusted
    );
}

#[test]
fn explain_typeshed_shows_the_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let library = library(tmp.path(), Some("1.0.0"));
    let explain = |config: Option<&str>| {
        if let Some(config) = config {
            fs::write(tmp.path().join("ry.toml"), config).unwrap();
        }
        let output = ry!()
            .args(["explain", "typeshed"])
            .cwd(tmp.path())
            .env("R_LIBS", &library)
            .run();
        assert!(output.success(), "{output:?}");
        output.stdout()
    };
    // The machine's own libraries may list other drift; check vctrs's line.
    let text = explain(None);
    assert!(text.contains("  vctrs 0.7.3\n"), "{text}");
    assert!(
        text.contains("installed version drift (typeshed-drift = major):\n"),
        "{text}"
    );
    assert!(
        text.contains("\n  vctrs 1.0.0 installed, audited 0.7.3: major drift, return and parameter types unknown ("),
        "{text}"
    );
    let text = explain(Some("typeshed-drift = \"off\"\n"));
    assert!(
        text.contains("\n  vctrs 1.0.0 installed, audited 0.7.3: major drift, stub trusted ("),
        "{text}"
    );
}
