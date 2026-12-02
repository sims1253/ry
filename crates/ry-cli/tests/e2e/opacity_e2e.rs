//! Opacity statistics (#809): `ry check --statistics` and
//! `ry dump-facts --opacity` report how many call results analysis left
//! opaque and why, without changing diagnostics or exit codes.

use std::path::Path;

use serde_json::Value;

use crate::support::{check, write};
use ry_testkit::ry;

const STUB: &[u8] = br#"{
  "schema_version": "1",
  "package": "pkgz",
  "version": "test",
  "functions": {"zap": {"params": [{"name": "x"}], "return": {"mode": "integer", "length": "1"}}}
}"#;

/// A package importing `zap` from `pkgz`, which ships no stub, plus calls
/// for every other attributed reason, an unattributed opaque result, and
/// one RY040 so the diagnostic stream is not empty. Each attributed call
/// runs before any unmodeled call in its frame, which could bind its name.
fn project(root: &Path) {
    write(
        root,
        &[
            ("DESCRIPTION", b"Package: demo\nVersion: 0.0.1\n"),
            ("NAMESPACE", b"importFrom(pkgz, zap)\nexport(run)\n"),
            (
                "R/run.R",
                b"run <- function(x) {
  n <- nchar(\"known\")
  zap(x)
}
twice <- function(x) zap(x)
probe <- function(x) mystery(x)
show <- function(x) print(x)
opaque_helper <- function() mystery(1)
value <- opaque_helper()
bad <- \"a\" + 1L
",
            ),
            ("R/more.R", b"more <- function() mystery(2)\n"),
        ],
    );
}

/// The opacity section of a `--statistics` run: every stderr line from the
/// `ry: opacity:` header, which follows the `ry: checked` summary, to the
/// end of stderr.
fn opacity_section(stderr: &str) -> String {
    stderr
        .lines()
        .skip_while(|line| !line.starts_with("ry: opacity:"))
        .map(|line| line.replace('\\', "/"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn statistics(root: &Path, extra: &[&str]) -> ry_testkit::CliOutput {
    check()
        .cwd(root)
        .args(["--statistics", "--output-format", "json"])
        .args(extra)
        .arg(".")
        .run()
}

#[test]
fn statistics_report_opacity_reasons_and_unstubbed_callees() {
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path());
    let first = statistics(tmp.path(), &[]);
    let second = statistics(tmp.path(), &[]);
    let section = opacity_section(&first.stderr());
    assert_eq!(section, opacity_section(&second.stderr()), "deterministic");
    insta::assert_snapshot!(section);
}

#[test]
fn a_stub_for_the_callee_drops_its_reason() {
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path());
    write(tmp.path(), &[("stubs/pkgz.json", STUB)]);
    let without = opacity_section(&statistics(tmp.path(), &[]).stderr());
    let with = opacity_section(&statistics(tmp.path(), &["--typeshed", "stubs"]).stderr());
    assert!(
        without.contains("  import-without-stub      2"),
        "{without}"
    );
    assert!(with.contains("  import-without-stub      0"), "{with}");
    // The stub must make both calls known, not merely drop the reason.
    assert!(
        without.contains("ry: opacity: 8 call result(s), 1 known (12.5%), 7 opaque"),
        "{without}"
    );
    assert!(
        with.contains("ry: opacity: 8 call result(s), 3 known (37.5%), 5 opaque"),
        "{with}"
    );
    assert!(without.contains("pkgz::zap"), "{without}");
    assert!(!with.contains("pkgz::zap"), "{with}");
}

#[test]
fn statistics_never_change_diagnostics_or_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path());
    let plain = check()
        .cwd(tmp.path())
        .args(["--output-format", "json", "."])
        .run();
    let with = statistics(tmp.path(), &[]);
    assert_eq!(plain.stdout(), with.stdout());
    assert_eq!(plain.code(), with.code());
    assert!(plain.stdout().contains("RY040"), "{}", plain.stdout());
    assert!(!plain.stderr().contains("opacity"), "{}", plain.stderr());
}

#[test]
fn dump_facts_exports_per_file_and_per_function_opacity() {
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path());
    let output = ry!()
        .env("RY_NO_INSTALLED_LIBRARIES", "1")
        .cwd(tmp.path())
        .args(["dump-facts", "--opacity", "R"])
        .run();
    assert!(output.success(), "{}", output.stderr());
    let facts: Value = serde_json::from_str(&output.stdout()).unwrap();
    assert_eq!(facts["schema_version"], 2);
    assert_eq!(facts["capabilities"]["opacity_statistics"], "call_results");
    let run = facts["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["path"].as_str().unwrap().ends_with("run.R"))
        .unwrap();
    let opacity = &run["opacity"];
    assert_eq!(opacity["calls"], 7);
    assert_eq!(opacity["opaque"], 6);
    assert_eq!(opacity["unattributed"], 1);
    assert_eq!(opacity["reasons"]["import-without-stub"], 2);
    assert_eq!(opacity["unstubbed_callees"]["pkgz::zap"], 2);
    let functions = opacity["functions"].as_array().unwrap();
    let names: Vec<_> = functions.iter().map(|f| f["name"].clone()).collect();
    assert_eq!(
        names,
        ["run", "twice", "probe", "show", "opaque_helper"].map(Value::from)
    );
    assert_eq!(functions[0]["calls"], 2);
    assert_eq!(functions[0]["opaque"], 1);
    // Each call is listed in source order with its reason and owner.
    let sites = opacity["call_sites"].as_array().unwrap();
    assert_eq!(sites.len(), 7);
    let starts: Vec<_> = sites
        .iter()
        .map(|site| site["span"]["bytes"][0].as_u64().unwrap())
        .collect();
    assert!(starts.is_sorted(), "{starts:?}");
    let zap: Vec<_> = sites
        .iter()
        .filter(|site| site["callee"] == "pkgz::zap")
        .map(|site| (site["reason"].clone(), site["function"].clone()))
        .collect();
    assert_eq!(
        zap,
        [
            (Value::from("import-without-stub"), Value::from(0)),
            (Value::from("import-without-stub"), Value::from(1)),
        ]
    );
    let known = sites.iter().find(|site| site["opaque"] == false).unwrap();
    assert!(
        known["reason"].is_null() && known["callee"].is_null(),
        "{known}"
    );
    // Without the flag the field is absent and schema 1 is unchanged.
    let plain = ry!()
        .env("RY_NO_INSTALLED_LIBRARIES", "1")
        .cwd(tmp.path())
        .args(["dump-facts", "R"])
        .run();
    let plain: Value = serde_json::from_str(&plain.stdout()).unwrap();
    assert_eq!(plain["schema_version"], 1);
    let plain_files = plain["files"].as_array().unwrap();
    assert!(!plain_files.is_empty(), "{plain}");
    assert!(
        plain_files.iter().all(|file| file.get("opacity").is_none()),
        "{plain}"
    );
}
