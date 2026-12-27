//! End-to-end tests for `ry.toml` discovery, merging with CLI flags, and
//! its effect on diagnostics.

use std::fs;
use std::path::Path;

use ry_testkit::CliOutput;
use serde_json::json;

use crate::support::{Files, check, native, write};

fn stub(package: &str, function: &str, mode: &str) -> String {
    format!(
        r#"{{
            "schema_version": "1",
            "package": "{package}",
            "version": "test",
            "functions": {{
                "{function}": {{
                    "params": [],
                    "return": {{"mode": "{mode}", "length": "1"}}
                }}
            }}
        }}"#
    )
}

/// `ry check <args>` from `cwd`.
fn check_in(cwd: &Path, args: &[&str]) -> CliOutput {
    check().cwd(cwd).args(args).run()
}

/// `ry check <path>` with the path spelled absolutely.
fn ry_check(path: &Path) -> CliOutput {
    check().arg(path).run()
}

/// User stubs load from config-relative `typeshed` dirs (even when checked
/// from a subdirectory), a `--typeshed` dir wins over the config's, and a
/// malformed stub warns without hiding a valid sibling. Each positive case
/// asserts a stub-dependent `RY040` (`bar() + 1L` with a `character` stub),
/// which cannot fire if stub loading silently fails.
#[test]
fn user_stub_dirs_resolve_relative_to_config_and_cli_wins() {
    let integer = stub("foo", "bar", "integer");
    let character = stub("foo", "bar", "character");
    // (files besides sub/use.R, extra args from sub/, expect RY040, stub warning naming a file)
    let cases: [(Files, &[&str], bool, Option<&str>); 4] = [
        // Config-relative `typeshed = ["stubs"]` resolves relative to `ry.toml`, not `sub/`.
        (
            &[
                ("ry.toml", b"typeshed = [\"stubs\"]\n"),
                ("stubs/foo.json", character.as_bytes()),
            ],
            &[],
            true,
            None,
        ),
        // CLI `--typeshed` (character) overrides config's integer stub -> emits RY040.
        (
            &[
                ("ry.toml", b"typeshed = [\"config-stubs\"]\n"),
                ("config-stubs/foo.json", integer.as_bytes()),
                ("cli-stubs/foo.json", character.as_bytes()),
            ],
            &["--typeshed", "../cli-stubs"],
            true,
            None,
        ),
        // CLI `--typeshed` (integer) overrides config's character stub -> clean.
        (
            &[
                ("ry.toml", b"typeshed = [\"config-stubs\"]\n"),
                ("config-stubs/foo.json", character.as_bytes()),
                ("cli-stubs/foo.json", integer.as_bytes()),
            ],
            &["--typeshed", "../cli-stubs"],
            false,
            None,
        ),
        // Malformed sibling stub warns without hiding valid `foo.json` (character -> RY040).
        (
            &[
                ("ry.toml", b"typeshed = [\"stubs\"]\n"),
                ("stubs/bad.json", b"not json"),
                ("stubs/foo.json", character.as_bytes()),
            ],
            &[],
            true,
            Some("bad.json"),
        ),
    ];
    for (files, args, expect_ry040, warning) in cases {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), files);
        write(
            tmp.path(),
            &[("sub/use.R", b"library(foo)\nx <- bar() + 1L\n")],
        );
        let sub = tmp.path().join("sub");
        let output = check_in(&sub, &[args, &["use.R"]].concat());
        if expect_ry040 {
            assert!(!output.success(), "{args:?}: {output:?}");
            assert!(
                output.stdout().contains("RY040"),
                "expected stub-driven RY040 for {args:?}: {output:?}"
            );
        } else {
            assert!(output.success(), "{args:?}: {output:?}");
            assert!(output.stdout().is_empty(), "{args:?}: {output:?}");
        }
        let warned = output.stderr().contains("ry: warning:");
        assert_eq!(warned, warning.is_some(), "{args:?}: {output:?}");
        if let Some(file) = warning {
            assert!(output.stderr().contains(file), "{args:?}: {output:?}");
        }
    }
}

/// A scoped rule override selects files by their native path: a Unix
/// backslash is a filename byte, and a non-UTF-8 filename never matches the
/// lossy spelling of its display name.
#[cfg(unix)]
#[test]
fn scoped_severity_matches_native_filenames() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    // Each source yields one RY040 whose message names its operand order.
    let text_first = ("\"text\" + 1L\n", "`character` and `integer`");
    let integer_first = ("1L + \"text\"\n", "`integer` and `character`");
    let backslash = OsString::from("back\\slash.R");
    let mut cases = vec![
        ("back\\slash.R", vec![(backslash, text_first, "error")]),
        (
            "back\\slash.R",
            vec![(OsString::from("back/slash.R"), text_first, "warning")],
        ),
    ];
    // APFS requires valid UTF-8 filenames.
    if cfg!(not(target_os = "macos")) {
        let unicode = OsString::from("bad\u{fffd}.R");
        let raw = OsString::from_vec(b"bad\xff.R".to_vec());
        cases.push((
            "bad\u{fffd}.R",
            vec![(unicode.clone(), text_first, "error")],
        ));
        cases.push(("bad\u{fffd}.R", vec![(raw.clone(), text_first, "warning")]));
        // Both display as `bad\u{fffd}.R` in one run yet keep their own policy.
        cases.push((
            "bad\u{fffd}.R",
            vec![
                (raw, text_first, "warning"),
                (unicode, integer_first, "error"),
            ],
        ));
    }
    for (pattern, files) in cases {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("ry.toml"),
            format!(
                "warn = ['RY040']\n[[rule-overrides]]\npaths = ['{pattern}']\nerror = ['RY040']\n"
            ),
        )
        .unwrap();
        let mut process = check().args(["--output-format", "json"]);
        for (file, (source, _), _) in &files {
            let path = temp.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, source).unwrap();
            process = process.arg(path);
        }
        let output = process.run();
        let findings = output.json();
        let findings = findings.as_array().unwrap();
        assert_eq!(findings.len(), files.len(), "{output:?}");
        for (file, (_, operands), severity) in &files {
            let finding = findings
                .iter()
                .find(|finding| finding["message"].as_str().unwrap().contains(operands))
                .unwrap_or_else(|| panic!("{file:?}: {output:?}"));
            assert_eq!(finding["code"], "RY040");
            assert_eq!(finding["severity"], *severity, "{file:?}");
        }
    }
}

#[test]
fn path_rule_overrides_keep_all_files_in_inference_and_respect_cli_choice() {
    let temp = tempfile::tempdir().unwrap();
    write(
        temp.path(),
        &[
            ("DESCRIPTION", b"Package: scoped\nVersion: 0.1\n"),
            ("ry.toml", b"warn = [\"RY040\"]\n[[rule-overrides]]\npaths = [\"R/**\"]\nerror = [\"RY040\"]\n[[rule-overrides]]\npaths = [\"R/scratch/**\"]\nwarn = [\"RY040\"]\n"),
            ("R/defs.R", b"shared <- 1L\n\"x\" + 1L\n"),
            ("R/scratch/try.R", b"\"x\" + 1L\n"),
            ("scripts/use.R", b"shared\n\"x\" + 1L\n"),
        ],
    );

    let run = |args: &[&str]| {
        let output = check()
            .cwd(temp.path())
            .args(args)
            .args([".", "--output-format", "json"])
            .run();
        assert!(matches!(output.code(), Some(0 | 1)), "{output:?}");
        output.findings()
    };
    let ry040 = |findings: &[[String; 3]]| {
        findings
            .iter()
            .filter(|[_, code, _]| code == "RY040")
            .map(|[path, _, severity]| [path.clone(), severity.clone()])
            .collect::<Vec<_>>()
    };
    let findings = run(&[]);
    assert_eq!(
        ry040(&findings),
        [
            [native("./R/defs.R"), "error".into()],
            [native("./R/scratch/try.R"), "warning".into()],
            [native("./scripts/use.R"), "warning".into()],
        ]
    );
    assert!(
        findings.iter().all(|[_, code, _]| code != "RY010"),
        "scripts/use.R must still resolve bindings from R/defs.R: {findings:?}"
    );

    // A direct file input from a different working directory must resolve
    // the same owning ry.toml and report the same scoped severity.
    let direct = check_in(
        &temp.path().join("scripts"),
        &["../R/defs.R", "--output-format", "json"],
    );
    // A file operand keeps its spelling, so compare by path components.
    let direct = ry040(&direct.findings());
    assert!(
        matches!(&direct[..], [[path, severity]]
            if Path::new(path) == Path::new("../R/defs.R") && severity == "error"),
        "{direct:?}"
    );

    let cli = run(&["--error", "RY040"]);
    assert!(
        ry040(&cli).iter().all(|[_, severity]| severity == "error"),
        "{cli:?}"
    );

    let high = run(&["--min-confidence", "high"]);
    assert!(
        ry040(&high).is_empty(),
        "scoped errors must retain their original medium confidence: {high:?}"
    );

    let snapshot = check_in(temp.path(), &[".", "--write-baseline", "baseline.json"]);
    assert!(matches!(snapshot.code(), Some(0 | 1)), "{snapshot:?}");
    fs::write(
        temp.path().join("ry.toml"),
        "warn = [\"RY040\"]\nbaseline = \"baseline.json\"\n[[rule-overrides]]\npaths = [\"R/**\"]\nerror = [\"RY040\"]\n[[rule-overrides]]\npaths = [\"R/scratch/**\"]\nwarn = [\"RY040\"]\n",
    )
    .unwrap();
    let accepted = run(&[]);
    assert!(
        accepted.is_empty(),
        "baseline subtraction must see scoped diagnostics: {accepted:?}"
    );

    fs::write(
        temp.path().join("ry.toml"),
        "[[rule-overrides]]\npaths = [\"R/defs.R\"]\nignore = [\"RY040\"]\n",
    )
    .unwrap();
    let suppressed = run(&[]);
    assert!(
        ry040(&suppressed)
            .iter()
            .all(|[path, _]| *path != native("./R/defs.R")),
        "source-local suppression must hide its own diagnostic: {suppressed:?}"
    );
    assert!(
        suppressed.iter().all(|[_, code, _]| code != "RY010"),
        "the suppressed defining file must still supply its binding: {suppressed:?}"
    );
}

#[test]
fn path_rule_overrides_normalize_equivalent_in_root_operands() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join("R/sub")).unwrap();
    fs::create_dir_all(temp.path().join("scripts")).unwrap();
    write(
        temp.path(),
        &[
            ("anchor.R", b"x <- 1L\n"),
            ("R/a.R", b"\"bad\" + 1L\n"),
            ("ry.toml", b"warn = [\"RY040\"]\noutput-format = \"json\"\n[[rule-overrides]]\npaths = [\"R/**\"]\nerror = [\"RY040\"]\n"),
        ],
    );

    let root = temp.path().to_str().unwrap();
    let scripts = temp.path().join("scripts");
    let absolute_anchor = temp.path().join("anchor.R");
    let absolute_source = temp.path().join("R/a.R");
    let cases = [
        (
            temp.path(),
            vec!["anchor.R".to_string(), "R/a.R".to_string()],
        ),
        (
            temp.path(),
            vec!["anchor.R".to_string(), "R/sub/../a.R".to_string()],
        ),
        (temp.path(), vec!["anchor.R".to_string(), "R".to_string()]),
        (
            scripts.as_path(),
            vec![
                absolute_anchor.to_string_lossy().into_owned(),
                "../R/a.R".to_string(),
            ],
        ),
        (
            scripts.as_path(),
            vec![
                "../anchor.R".to_string(),
                absolute_source.to_string_lossy().into_owned(),
            ],
        ),
    ];
    for (cwd, args) in cases {
        let output = check().cwd(cwd).args(&args).run();
        assert_eq!(output.code(), Some(1), "{root} {args:?}: {output:?}");
        let findings = output.json();
        assert!(
            findings
                .as_array()
                .unwrap()
                .iter()
                .any(|finding| { finding["code"] == "RY040" && finding["severity"] == "error" }),
            "{args:?}: {findings}"
        );
    }
}

/// `ry.toml` severities apply to files below the config, found by walking
/// up from a subdirectory, and `--error` adds to them. RY002 (`if` on a
/// length-2 logical) and RY010 default to warnings.
#[test]
fn severity_overrides_from_config_and_cli() {
    // (ry.toml, extra args, exit code, [code, severity] findings)
    type Case<'a> = (&'a str, &'a [&'a str], i32, [[&'a str; 2]; 2]);
    let cases: [Case; 3] = [
        ("", &[], 0, [["RY002", "warning"], ["RY010", "warning"]]),
        (
            "error = [\"RY002\"]\n",
            &[],
            1,
            [["RY002", "error"], ["RY010", "warning"]],
        ),
        (
            "error = [\"RY002\"]\n",
            &["--error", "RY010"],
            1,
            [["RY002", "error"], ["RY010", "error"]],
        ),
    ];
    for (config, args, code, expected) in cases {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            &[
                ("ry.toml", config.as_bytes()),
                (
                    "src/deep/bad.R",
                    b"if (c(TRUE, FALSE)) print(undefined_thing)\n",
                ),
            ],
        );
        let output = check()
            .cwd(tmp.path().join("src/deep"))
            .args([".", "--output-format", "json"])
            .args(args)
            .run();
        assert_eq!(output.code(), Some(code), "{config:?} {args:?}: {output:?}");
        let mut findings: Vec<_> = output
            .findings()
            .into_iter()
            .map(|[_, code, severity]| [code, severity])
            .collect();
        findings.sort();
        assert_eq!(findings, expected, "{config:?} {args:?}");
    }
}

#[test]
fn unused_ignore_audit_is_opt_in_and_updates_after_a_fix() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("example.R");
    fs::write(&path, "1L == 1L # ry: ignore[RY034]\n").unwrap();
    let default = ry_check(&path);
    assert!(!default.stdout().contains("RY113"));

    fs::write(tmp.path().join("ry.toml"), "warn = [\"RY113\"]\n").unwrap();
    let audited = ry_check(&path);
    let output = audited.stdout();
    assert!(
        output.contains("RY113") && output.contains("RY034"),
        "{output}"
    );

    fs::write(
        tmp.path().join("ry.toml"),
        "warn = [\"RY113\"]\nexclude = [\"example.R\"]\n",
    )
    .unwrap();
    let excluded = ry_check(tmp.path());
    assert!(!excluded.stdout().contains("RY113"));

    fs::write(tmp.path().join("ry.toml"), "warn = [\"RY113\"]\n").unwrap();
    fs::write(&path, "1L == 1L\n").unwrap();
    let fixed = check().args(["--output-format", "json"]).arg(&path).run();
    assert_eq!(fixed.json(), json!([]), "{fixed:?}");
}

#[test]
fn package_test_fixtures_are_skipped_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("DESCRIPTION", b"Package: fixturepkg\nVersion: 0.0.0.9000\n"),
            ("R/good.R", b"value <- 1L\n"),
            ("tests/testthat/test-live.R", b"live_missing_name\n"),
            ("tests/testthat/fixtures/bad.R", b"fixture_missing_name\n"),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        stdout.contains("live_missing_name"),
        "test code was skipped: {stdout}"
    );
    assert!(
        !stdout.contains("fixture_missing_name"),
        "fixture data must be skipped by default: {stdout}"
    );
}

#[test]
fn check_test_fixtures_config_opts_back_in() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("DESCRIPTION", b"Package: fixturepkg\nVersion: 0.0.0.9000\n"),
            ("ry.toml", b"check-test-fixtures = true\n"),
            ("R/good.R", b"value <- 1L\n"),
            ("tests/testthat/fixtures/bad.R", b"fixture_missing_name\n"),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        stdout.contains("fixture_missing_name"),
        "configured fixture data must be checked: {stdout}"
    );
}

#[test]
fn ry_toml_output_format_json() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "ry.toml",
                br#"output-format = "json"
"#,
            ),
            (
                "bad.R",
                br#"x <- "a" + 1L
"#,
            ),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    // JSON output lands on stdout (per check.rs's routing) and must
    // parse as a JSON array containing the RY040 diagnostic.
    assert!(
        stdout.trim_start().starts_with('['),
        "expected JSON array on stdout, got: {}",
        stdout
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        parsed
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["code"] == "RY040"),
        "expected RY040 in JSON diagnostics: {}",
        parsed
    );
}

#[test]
fn ry_toml_cli_flag_overrides_config_output_format() {
    // The config sets json; the CLI flag --output-format concise must
    // win (CLI overrides config for scalars).
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "ry.toml",
                br#"output-format = "json"
"#,
            ),
            (
                "bad.R",
                br#"x <- "a" + 1L
"#,
            ),
        ],
    );
    let output = check()
        .arg(tmp.path())
        .arg("--output-format")
        .arg("concise")
        .run();
    let stdout = output.stdout();
    // concise format goes to stdout and is NOT a
    // JSON array.
    assert!(
        stdout.contains("RY040"),
        "expected RY040 on stdout in concise format: {}",
        stdout
    );
    assert!(
        !stdout.trim_start().starts_with('['),
        "concise output must not be a JSON array (config json was overridden): {}",
        stdout
    );
}

#[test]
fn ry_toml_malformed_aborts_with_error() {
    // A syntactically broken ry.toml must surface an error and abort
    // rather than silently running with defaults.
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("ry.toml", b"this is not = = valid toml\n"),
            ("ok.R", b"x <- 1\n"),
        ],
    );

    let output = ry_check(tmp.path());
    let stderr = output.stderr();
    assert!(
        !output.success(),
        "malformed config must abort with non-zero exit: {output:?}"
    );
    assert!(
        stderr.contains("ry.toml") && stderr.to_lowercase().contains("pars"),
        "expected a parse error mentioning ry.toml, got: {}",
        stderr
    );
}

/// A reader that closes stdout early (`ry check | head`) ends the command
/// without a panic.
#[cfg(unix)]
#[test]
fn closed_stdout_does_not_panic() {
    use std::process::Stdio;

    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("bad.R"), "x <- 1 + 'a'\n").unwrap();
    for format in ["full", "concise", "json"] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ry"))
            .args(["check", "--exit-zero", "--output-format", format])
            .arg(temp.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let output = CliOutput(child.wait_with_output().unwrap());
        let stderr = output.stderr();
        assert!(!stderr.contains("panicked"), "{format}: {stderr}");
        assert_ne!(output.code(), Some(101), "{format}: {stderr}");
    }

    // Batch subcommands and clap `--help` / `--version` also route through
    // the broken-pipe-safe output seam (#920).
    for args in [
        vec!["version"],
        vec!["--version"],
        vec!["--help"],
        vec!["explain", "rule"],
        vec!["explain", "typeshed"],
        vec!["dump-facts", temp.path().to_str().unwrap()],
        vec!["dump-types", temp.path().to_str().unwrap()],
        vec!["generate-shell-completion", "bash"],
    ] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ry"))
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let output = CliOutput(child.wait_with_output().unwrap());
        let stderr = output.stderr();
        assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
        assert_ne!(output.code(), Some(101), "{args:?}: {stderr}");
    }

    // Closed stderr must not panic either, and invalid CLI flags keep a
    // non-zero exit status even when stderr is closed.
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ry"))
        .args(["check", "--exit-zero", "--statistics"])
        .arg(temp.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    let status = child.wait().unwrap();
    assert_ne!(status.code(), Some(101));

    let mut bad_child = std::process::Command::new(env!("CARGO_BIN_EXE_ry"))
        .arg("--not-an-option")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(bad_child.stderr.take());
    let bad_status = bad_child.wait().unwrap();
    assert!(!bad_status.success());
    assert_ne!(bad_status.code(), Some(101));
}

#[test]
fn color_flag_styles_human_output_only() {
    assert!(check().arg("--help").run().stdout().contains("--color"));
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), &[("bad.R", b"x <- genuinely_missing\n")]);
    // (output format, --color, whether stdout carries ANSI escapes)
    for (format, color, styled) in [
        ("concise", "always", true),
        ("full", "always", true),
        ("full", "never", false),
        ("json", "always", false),
    ] {
        let output = check()
            .arg(tmp.path())
            .args(["--output-format", format, "--color", color])
            .run();
        let stdout = output.stdout();
        assert_eq!(
            stdout.contains("\x1b["),
            styled,
            "{format} {color}: {stdout}"
        );
        assert!(stdout.contains("RY010"), "{format} {color}: {stdout}");
        if format == "json" {
            output.json();
        }
    }
}

#[test]
fn package_namespace_imports_activate_nse_and_pipe_models() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "DESCRIPTION",
                b"Package: namespacefixture\nVersion: 0.0.0.9000\nImports: dplyr, magrittr\n",
            ),
            (
                "NAMESPACE",
                b"import(dplyr)\nimportFrom(magrittr,\"%>%\")\n",
            ),
            (
                "R/use.R",
                b"filter_rows <- function(df) filter(df, column > 0)\n\
         pull_column <- function(df) df %>% .$column\n",
            ),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        !stdout.contains("RY010"),
        "NAMESPACE imports must activate package NSE and pipe semantics: {stdout}"
    );
}

#[test]
fn data_mask_column_shadows_same_named_base_function() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "DESCRIPTION",
                b"Package: namespacefixture\nVersion: 0.0.0.9000\nImports: dplyr\n",
            ),
            ("NAMESPACE", b"import(dplyr)\n"),
            (
                "R/use.R",
                b"keep_class <- function() {\n\
           df <- data.frame(class = \"wanted\")\n\
           filter(df, class == \"wanted\")\n\
         }\n",
            ),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        !stdout.contains("RY030"),
        "the data-mask column must shadow base::class: {stdout}"
    );
}

#[test]
fn description_depends_activate_nse_without_namespace() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "DESCRIPTION",
                b"Package: dependsfixture\nVersion: 0.0.0.9000\nDepends: dplyr\n",
            ),
            (
                "R/use.R",
                b"top <- function(df) count(df, service_request_type)\n",
            ),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        !stdout.contains("RY010"),
        "DESCRIPTION Depends must activate package NSE semantics: {stdout}"
    );
}

#[test]
fn package_namespace_import_from_binds_imported_value() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "DESCRIPTION",
                b"Package: namespacefixture\nVersion: 0.0.0.9000\n",
            ),
            ("NAMESPACE", b"importFrom(shiny,tags)\n"),
            ("R/use.R", b"page <- tags\noops <- genuinely_missing\n"),
        ],
    );

    let output = ry_check(tmp.path());
    let stdout = output.stdout();
    assert!(
        stdout.contains("variable `genuinely_missing` is not bound"),
        "control diagnostic must still fire: {stdout}"
    );
    assert!(
        !stdout.contains("variable `tags` is not bound"),
        "importFrom(shiny, tags) must bind tags as an opaque value: {stdout}"
    );
}
