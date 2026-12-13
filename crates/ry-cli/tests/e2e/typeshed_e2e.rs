use std::fs;

use ry_testkit::{CliOutput, ry};

fn stub(package: &str, functions: &str) -> String {
    format!(
        r#"{{
  "schema_version": "1",
  "package": "{package}",
  "version": "test",
  "functions": {{{functions}}}
}}"#
    )
}

fn validate(dir: &std::path::Path) -> CliOutput {
    ry!().args(["typeshed", "validate"]).arg(dir).run()
}

fn output_text(output: &CliOutput) -> String {
    output.stdout() + &output.stderr()
}

#[test]
fn validates_flat_and_nested_stub_layouts() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("flat.json"),
        stub(
            "flat",
            r#""one": {"params": [], "return": {"mode": "integer", "length": "1"}}"#,
        ),
    )
    .unwrap();
    fs::create_dir(tmp.path().join("nested")).unwrap();
    fs::write(
        tmp.path().join("nested/nested.json"),
        stub("nested", r#""two": {"params": [], "return": "arg0"}"#),
    )
    .unwrap();

    let output = validate(tmp.path());
    assert!(output.success(), "{}", output_text(&output));
    assert!(output.stdout().contains("Validated 2 stub files"));
}

/// Each invalid stub fails validation with a message that names the
/// problem.
#[test]
fn rejects_invalid_stubs() {
    // (file stem and package, functions, expected message)
    let cases = [
        (
            "bad",
            r#""f": {"params": [], "return": {"mode": "imaginary", "length": "1"}}"#,
            "invalid mode `imaginary`",
        ),
        (
            "aliases",
            r#""first": {"params": [], "return": "arg0", "aliases": ["shared"]},
               "second": {"params": [], "return": "arg0", "aliases": ["shared"]}"#,
            "duplicate function name `shared`",
        ),
        (
            "canonical",
            r#""first": {"params": [], "return": "arg0", "aliases": ["second"]},
               "second": {"params": [], "return": "arg0"}"#,
            "duplicate function name `second`",
        ),
        (
            "unknown",
            r#""f": {"params": [], "return": "arg0", "checker_hint": true}"#,
            "unknown field `checker_hint`",
        ),
    ];
    for (package, functions, message) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(format!("{package}.json"));
        fs::write(&path, stub(package, functions)).unwrap();
        let output = validate(tmp.path());
        let text = output_text(&output);
        assert!(!output.success(), "{text}");
        assert!(text.contains(&path.display().to_string()), "{text}");
        assert!(text.contains(message), "{text}");
    }
}

#[test]
fn rejects_package_name_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("actual.json"),
        stub("different", r#""f": {"params": [], "return": "arg0"}"#),
    )
    .unwrap();

    let output = validate(tmp.path());
    let text = output_text(&output);
    assert!(!output.success(), "{text}");
    assert!(
        text.contains("package `different` does not match"),
        "{text}"
    );
}

#[test]
fn quiet_prints_summary_only() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("bad.json"),
        stub("wrong", r#""f": {"params": [], "return": "arg0"}"#),
    )
    .unwrap();
    let output = ry!()
        .args(["typeshed", "validate", "--quiet"])
        .arg(tmp.path())
        .run();
    assert!(!output.success());
    assert!(output.stderr().is_empty(), "{}", output_text(&output));
    assert!(output.stdout().contains("1 errors"));
}

#[test]
fn function_key_order_does_not_affect_validation() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("order.json"),
        stub(
            "order",
            r#"
    "zebra": {"params": [], "return": "arg0"},
    "alpha": {"params": [], "return": "arg0"}
"#,
        ),
    )
    .unwrap();

    let output = validate(tmp.path());
    let text = output_text(&output);
    assert!(output.success(), "{text}");
    assert!(text.contains("0 errors."), "{text}");
}

/// Regression witnesses for #1067: running `ry check` with embedded stubs
/// (no `--typeshed` override) exercises `SpecialCallProvenance::Proven` and
/// embedded drift degradation end-to-end across special forms, assertions,
/// network effects, and version drift — whereas `--typeshed <vendor>` turns
/// every stub into a user override and suppresses `SpecialCallProvenance::Proven`.
#[test]
fn embedded_special_call_provenance_witnesses() {
    let vendor = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ry-typeshed/vendor");
    let run_check = |src: &str, with_override: bool, r_libs: Option<&std::path::Path>| {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("witness.R"), src).unwrap();
        let mut cmd = crate::support::check().cwd(tmp.path());
        if with_override {
            cmd = cmd.arg("--typeshed").arg(&vendor);
        }
        cmd = cmd.args(["witness.R", "--output-format", "json"]);
        if let Some(libs) = r_libs {
            cmd = cmd
                .env_remove("RY_NO_INSTALLED_LIBRARIES")
                .env("R_LIBS", libs);
        }
        cmd.run().codes()
    };

    // 1. Special forms (`local("a") + 1L` witness from #1067, plus cli template).
    assert_eq!(run_check("local(\"a\") + 1L\n", false, None), ["RY040"]);
    assert_eq!(
        run_check("local(\"a\") + 1L\n", true, None),
        Vec::<String>::new()
    );
    assert_eq!(
        run_check(
            "f <- function(x) cli::cli_abort(\"cols: {ncol(data)}\")\n",
            false,
            None
        ),
        ["RY125"]
    );
    assert_eq!(
        run_check(
            "f <- function(x) cli::cli_abort(\"cols: {ncol(data)}\")\n",
            true,
            None
        ),
        Vec::<String>::new()
    );

    // 2. Assertion provenance (`StandaloneTypesCheck` under embedded stubs).
    assert_eq!(
        run_check(
            "x <- c(\"a\", \"b\")\nrlang::check_string(x)\n",
            false,
            None
        ),
        ["RY092"]
    );

    // 3. Network calls / effects (`RY124` requires Proven special call provenance).
    let net_src = "season <- utils::download.file(\"https://example.invalid/x.csv\", tempfile())\n";
    assert_eq!(run_check(net_src, false, None), ["RY124"]);
    assert_eq!(run_check(net_src, true, None), Vec::<String>::new());

    // 4. Version drift: embedded stubs degrade return types on major drift while
    // keeping formals; a `--typeshed` user override bypasses embedded drift.
    let lib_tmp = tempfile::tempdir().unwrap();
    let library = lib_tmp.path().join("library");
    crate::support::install_namespace(&library, "vctrs", "vec_size");
    fs::write(
        library.join("vctrs/DESCRIPTION"),
        "Package: vctrs\nVersion: 1.0.0\n",
    )
    .unwrap();
    let drift_src = "library(vctrs)\nn <- vec_size(1:3)\nn()\nvec_size(1:3, bogus = 1)\n";
    assert_eq!(run_check(drift_src, false, Some(&library)), ["RY090"]);
    assert_eq!(
        run_check(drift_src, true, Some(&library)),
        ["RY070", "RY090"]
    );
}
