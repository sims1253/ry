//! Version drift (#811): an embedded stub whose package is installed at a
//! release far from the audited one keeps its names and formals but loses
//! its types, and ry reports only findings the audited stub also reports,
//! so ry can only check less.

use std::fs;
use std::path::Path;

use ry_testkit::ry;

use crate::support::{check, install_namespace};

/// `vctrs::vec_size()` returns an integer, so calling its result is RY070,
/// and its only formal is `x`, so `bogus =` is RY090.
const SOURCE: &str = "library(vctrs)\nn <- vec_size(1:3)\nn()\nvec_size(1:3, bogus = 1)\n";

/// A library holding vctrs at `version` (audited: 0.7.4), or a vctrs with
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
    output.codes()
}

#[test]
fn major_drift_drops_return_types_but_keeps_formals() {
    // The fixtures below sit around this release; move them with it.
    assert_eq!(ry_typeshed_audited("vctrs"), "0.7.4");
    let trusted = ["RY070", "RY090"];
    // Audited release, a patch or minor away, and unreadable versions keep
    // the stub's types.
    for version in [
        Some("0.7.4"),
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
            .env_remove("RY_NO_INSTALLED_LIBRARIES")
            .env("R_LIBS", &library)
            .run();
        assert!(output.success(), "{output:?}");
        output.stdout()
    };
    // The machine's own libraries may list other drift; check vctrs's line.
    let audited = ry_typeshed_audited("vctrs");
    let text = explain(None);
    assert!(text.contains(&format!("  vctrs {audited}\n")), "{text}");
    assert!(
        text.contains("installed version drift (typeshed-drift = major):\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "\n  vctrs 1.0.0 installed, audited {audited}: major drift, return and parameter types unknown ("
        )),
        "{text}"
    );
    let text = explain(Some("typeshed-drift = \"off\"\n"));
    assert!(
        text.contains(&format!(
            "\n  vctrs 1.0.0 installed, audited {audited}: major drift, stub trusted ("
        )),
        "{text}"
    );
}

/// `(line, code, confidence)` of each finding for `source` with `package`
/// (exporting `exports`) installed at `version`.
fn findings(
    package: &str,
    exports: &str,
    version: &str,
    source: &str,
) -> Vec<(u64, String, String)> {
    let tmp = tempfile::tempdir().unwrap();
    let library = tmp.path().join("library");
    install_namespace(&library, package, exports);
    fs::write(
        library.join(package).join("DESCRIPTION"),
        format!("Package: {package}\nVersion: {version}\n"),
    )
    .unwrap();
    fs::write(tmp.path().join("main.R"), source).unwrap();
    let output = check()
        .cwd(tmp.path())
        .args(["main.R", "--output-format", "json"])
        .env_remove("RY_NO_INSTALLED_LIBRARIES")
        .env("R_LIBS", &library)
        .run();
    output
        .json()
        .as_array()
        .unwrap_or_else(|| panic!("{output:?}"))
        .iter()
        .map(|d| {
            let text = |key: &str| d[key].as_str().unwrap().to_string();
            (
                d["line"].as_u64().unwrap(),
                text("code"),
                text("confidence"),
            )
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A degraded stub models every call as before and only forgets result
/// and parameter types, and only findings the audited stub also reports
/// survive, so drift never adds a finding or raises a confidence. Each
/// case pins what the audited stub reports and what drift keeps.
#[test]
fn a_degraded_stub_only_ever_checks_less() {
    let low =
        |line: u64, code: &str, confidence: &str| (line, code.to_string(), confidence.to_string());
    let cases = [
        // testthat's error probe stays a probe (its finding stays low).
        (
            "testthat",
            "expect_error",
            "4.0.0",
            "library(testthat)\nexpect_error(1 + \"a\")\n1 + \"a\"\n",
            vec![low(2, "RY040", "low"), low(3, "RY040", "medium")],
            vec![low(2, "RY040", "low"), low(3, "RY040", "medium")],
        ),
        // mutate() binds each new column for the arguments after it.
        (
            "dplyr",
            "mutate",
            "2.0.0",
            "library(dplyr)\nd <- mutate(data.frame(x = 1L), new_col = 2L, result = new_col + 1L)\nd$result\n",
            vec![],
            vec![],
        ),
        // A data.table's columns stay in scope inside `[`.
        (
            "data.table",
            "data.table",
            "2.0.0",
            "d <- data.table::data.table(month = 1:12)\nd[month > 6L]\n",
            vec![],
            vec![],
        ),
        // A stale assertion target is not reported, but the code after
        // a rejecting assertion stays unreachable.
        (
            "rlang",
            "check_string",
            "9.0.0",
            "library(rlang)\nx <- 1\ncheck_string(x)\nx + \"a\"\n",
            vec![low(3, "RY092", "high")],
            vec![],
        ),
        // A stale callback contract is not enforced.
        (
            "purrr",
            "map_chr",
            "9.0.0",
            "library(purrr)\nmap_chr(1:3, function(i) 1L)\n",
            vec![low(2, "RY080", "medium")],
            vec![],
        ),
        // An audited return type proves code dead: the branch `is.character`
        // rules out, and the code after the assertion it fails. Without that
        // proof both are checked, but their findings are not audited ones.
        (
            "vctrs",
            "vec_size",
            "1.0.0",
            "library(vctrs)\nn <- vec_size(1:3)\nif (is.character(n)) n + 1\nrlang::check_string(n)\n1 + \"a\"\n",
            vec![low(4, "RY092", "high")],
            vec![],
        ),
        // The return type goes; the formals stay.
        (
            "vctrs",
            "vec_size",
            "1.0.0",
            SOURCE,
            vec![low(3, "RY070", "high"), low(4, "RY090", "medium")],
            vec![low(4, "RY090", "medium")],
        ),
    ];
    for (package, exports, drifted, source, audited_findings, drifted_findings) in cases {
        let audited = ry_typeshed_audited(package);
        let trusted = findings(package, exports, &audited, source);
        assert_eq!(trusted, audited_findings, "{package} {audited}");
        let degraded = findings(package, exports, drifted, source);
        assert_eq!(degraded, drifted_findings, "{package} {drifted}");
        assert!(
            degraded.iter().all(|finding| trusted.contains(finding)),
            "{package}: {degraded:?} not within {trusted:?}"
        );
    }
}

/// The audited release of `package`, from the vendored versions file.
fn ry_typeshed_audited(package: &str) -> String {
    let versions: serde_json::Value =
        serde_json::from_str(include_str!("../../../ry-typeshed/upstream-versions.json")).unwrap();
    versions[package].as_str().unwrap().to_string()
}

#[test]
fn typeshed_trust_degrades_base_and_explains_provenance() {
    let tmp = tempfile::tempdir().unwrap();
    let src = "x <- base::sub(\"a\", \"b\", \"abc\") + 1L\nbase::sub(\"a\", \"b\", \"abc\", bogus = 1)\ny <- base::nchar(\"abc\") + \"bad\"\n";
    fs::write(tmp.path().join("main.R"), src).unwrap();

    // Default (`typeshed-trust = "off"`): both return types (RY040) and formals (RY090) fire.
    let default_codes = check()
        .cwd(tmp.path())
        .args(["main.R", "--output-format", "json"])
        .run()
        .codes();
    assert_eq!(default_codes, ["RY040", "RY090", "RY040"]);

    // With `typeshed-trust = "audited"`: `authored` `base::sub` degrades its
    // return type while keeping formals (RY090), whereas `base::nchar` carries
    // `provenance.return = "audited"` in r-typeshed 0.9.0 and keeps RY040.
    fs::write(tmp.path().join("ry.toml"), "typeshed-trust = \"audited\"\n").unwrap();
    let audited_codes = check()
        .cwd(tmp.path())
        .args(["main.R", "--output-format", "json"])
        .run()
        .codes();
    assert_eq!(audited_codes, ["RY090", "RY040"]);

    // `ry explain typeshed` reports the active threshold and per-package tiers.
    let explain = ry!().args(["explain", "typeshed"]).cwd(tmp.path()).run();
    assert!(explain.success(), "{explain:?}");
    let out = explain.stdout();
    assert!(
        out.contains("stub provenance trust (typeshed-trust = audited):\n"),
        "{out}"
    );
    assert!(out.contains("\n  base: "), "{out}");
    assert!(
        out.contains("below audited: return and parameter types unknown"),
        "{out}"
    );
}
