//! RY090/RY091 related locations: an additive JSON field and one `note:`
//! line in full output. Other formats, baselines, and exit codes ignore them.
use ry_testkit::{CliOutput, FixtureProject};
use serde_json::json;

use crate::support::check;

const SOURCE: &str = "# Größe
helper <- function(lbl = \"𝑥\", scale) nchar(lbl) * scale
use <- function() {
  é <- \"a\"; helper(é)
}
typo <- function(é) helper(lbl = é, sclae = 2)
";

fn ry(files: &FixtureProject, args: &[&str]) -> CliOutput {
    check().args(args).arg("uni.R").cwd(files.root()).run()
}

fn fixture() -> FixtureProject {
    let files = FixtureProject::empty().unwrap();
    files.write_file("uni.R", SOURCE).unwrap();
    files
}

#[test]
fn json_and_full_output_carry_the_declared_formal() {
    let files = fixture();
    let output = ry(&files, &["--output-format", "json", "--exit-zero"]);
    let diagnostics = output.json();
    let declared =
        |message: &str| json!([{"message": message, "path": "uni.R", "line": 2, "column": 31}]);
    let missing = declared("`scale` is declared here without a default value");
    let related: Vec<_> = diagnostics
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["code"].as_str().unwrap(), d["related"].clone()))
        .collect();
    assert_eq!(
        related,
        [
            ("RY091", missing.clone()),
            ("RY091", missing),
            ("RY090", declared("`scale` is declared here")),
        ]
    );

    let full = ry(
        &files,
        &["--output-format", "full", "--color", "never", "--exit-zero"],
    );
    let notes: Vec<_> = full
        .stdout()
        .lines()
        .filter(|line| line.starts_with("  note: "))
        .map(str::to_string)
        .collect();
    assert_eq!(
        notes,
        [
            "  note: uni.R:2:31: `scale` is declared here without a default value",
            "  note: uni.R:2:31: `scale` is declared here without a default value",
            "  note: uni.R:2:31: `scale` is declared here",
        ]
    );
    let concise = ry(&files, &["--output-format", "concise", "--exit-zero"]);
    assert!(!concise.stdout().contains("declared"), "{concise:?}");
}

#[test]
fn baselines_and_exit_codes_ignore_related_locations() {
    let files = fixture();
    assert_eq!(ry(&files, &["--error-on-warning"]).code(), Some(1));
    let written = ry(&files, &["--write-baseline", "baseline.json"]);
    assert!(written.success(), "{written:?}");
    let baseline = std::fs::read_to_string(files.root().join("baseline.json")).unwrap();
    assert!(!baseline.contains("declared"), "{baseline}");
    let suppressed = ry(
        &files,
        &["--error-on-warning", "--baseline", "baseline.json"],
    );
    assert!(suppressed.success(), "{suppressed:?}");
}

#[test]
fn cross_file_unicode_related_locations_render_snippets_in_full_and_json() {
    let files = FixtureProject::empty().unwrap();
    files
        .write_file(
            "R/b.R",
            "# Größe\nneeds_num <- function(lbl = \"𝑥\", val) val + 1L\n",
        )
        .unwrap();
    files
        .write_file(
            "R/a.R",
            "run <- function() {\n  é <- \"bad\"\n  needs_num(val = é)\n}\n",
        )
        .unwrap();

    let output = check()
        .args(["--output-format", "json", "--exit-zero", "R/a.R", "R/b.R"])
        .cwd(files.root())
        .run();
    let diagnostics = output.json();
    let ry092 = diagnostics
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["code"] == "RY092")
        .unwrap_or_else(|| panic!("missing RY092: {diagnostics}"));
    // `val` starts at 1-based Unicode scalar column 34 on line 2 of R/b.R
    // (after `𝑥`, which is 4 UTF-8 bytes and 2 UTF-16 code units).
    assert_eq!(
        ry092["related"],
        json!([
            {
                "message": "`val` is declared here",
                "path": "R/b.R",
                "line": 2,
                "column": 34
            },
            {
                "message": "`é` is assigned here",
                "path": "R/a.R",
                "line": 2,
                "column": 3
            }
        ])
    );

    let full = check()
        .args([
            "--output-format",
            "full",
            "--color",
            "never",
            "--exit-zero",
            "R/a.R",
            "R/b.R",
        ])
        .cwd(files.root())
        .run();
    let stdout = full.stdout();
    assert!(
        stdout.contains("  note: R/b.R:2:34: `val` is declared here\n    needs_num <- function(lbl = \"𝑥\", val) val + 1L\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("  note: R/a.R:2:3: `é` is assigned here\n      é <- \"bad\"\n"),
        "{stdout}"
    );

    let concise = check()
        .args([
            "--output-format",
            "concise",
            "--exit-zero",
            "R/a.R",
            "R/b.R",
        ])
        .cwd(files.root())
        .run();
    assert!(
        !concise.stdout().contains("declared here"),
        "{}",
        concise.stdout()
    );
    assert!(
        !concise.stdout().contains("assigned here"),
        "{}",
        concise.stdout()
    );
}

#[test]
fn script_entrypoint_cli_renders_sourced_file_related_snippet() {
    let files = FixtureProject::empty().unwrap();
    files
        .write_file("ry.toml", "script-mode = \"entrypoint\"\n")
        .unwrap();
    files
        .write_file("defs.R", "shared_txt <- \"hello\"\n")
        .unwrap();
    files
        .write_file("main.R", "source(\"defs.R\")\nshared_txt + 1L\n")
        .unwrap();

    let output = check()
        .args(["--output-format", "json", "--exit-zero", "main.R"])
        .cwd(files.root())
        .run();
    let diagnostics = output.json();
    let ry040 = diagnostics
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["code"] == "RY040")
        .unwrap_or_else(|| panic!("missing RY040: {diagnostics}"));
    assert_eq!(ry040["related"].as_array().unwrap().len(), 1, "{ry040}");
    assert_eq!(ry040["related"][0]["line"], 1);
    assert_eq!(ry040["related"][0]["column"], 1);
    assert!(
        ry040["related"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("defs.R"),
        "{ry040}"
    );

    let full = check()
        .args([
            "--output-format",
            "full",
            "--color",
            "never",
            "--exit-zero",
            "main.R",
        ])
        .cwd(files.root())
        .run();
    assert!(
        full.stdout().contains("shared_txt <- \"hello\""),
        "{}",
        full.stdout()
    );
}
