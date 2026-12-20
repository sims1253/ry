//! Machine-applicable fixes (#817): an additive JSON field, and
//! `ry check --fix` applying the safe ones in place.
use ry_testkit::{CliOutput, FixtureProject};
use serde_json::{Value, json};

use crate::support::check;

const SOURCE: &str = "d <- data.frame(mpg = c(21, 22.8), disp = 1)
m <- mean(d$mpgg)
n <- d[[\"dsp\"]]
f <- function(scale, x) scale * x
f(sclae = 2, x = 1)
x <- 1 # ry: ignore[RY999]
same <- 1L == 1L # ry: ignore[RY034]
";

fn ry(files: &FixtureProject, args: &[&str]) -> CliOutput {
    check()
        .args(["--warn", "RY113"])
        .args(args)
        .cwd(files.root())
        .run()
}

fn project(source: &str) -> FixtureProject {
    let files = FixtureProject::empty().unwrap();
    files.write_file("a.R", source).unwrap();
    files
}

fn edit(line: usize, start: usize, end_line: usize, end: usize, replacement: &str) -> Value {
    json!({
        "path": "a.R",
        "start": {"line": line, "column": start},
        "end": {"line": end_line, "column": end},
        "replacement": replacement,
    })
}

#[test]
fn json_output_carries_unique_fixes() {
    let files = project(SOURCE);
    let output = ry(&files, &["a.R", "--output-format", "json", "--exit-zero"]);
    let fixes: Vec<_> = output
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["code"].as_str().unwrap().to_string(), d["fixes"].clone()))
        .collect();
    let fix = |message: &str, applicability: &str, edit: Value| json!([{"message": message, "applicability": applicability, "edits": [edit]}]);
    assert_eq!(
        fixes,
        [
            (
                "RY060".into(),
                fix(
                    "replace `mpgg` with column `mpg`",
                    "unsafe",
                    edit(2, 13, 2, 17, "mpg")
                )
            ),
            (
                "RY060".into(),
                fix(
                    "replace `dsp` with column `disp`",
                    "unsafe",
                    edit(3, 9, 3, 14, "\"disp\"")
                )
            ),
            ("RY091".into(), Value::Null),
            (
                "RY090".into(),
                fix(
                    "rename argument `sclae` to `scale`",
                    "unsafe",
                    edit(5, 3, 5, 8, "scale")
                )
            ),
            (
                "RY112".into(),
                fix(
                    "remove the invalid ignore directive",
                    "unsafe",
                    edit(6, 7, 6, 27, "")
                )
            ),
            (
                "RY113".into(),
                fix(
                    "remove the unused ignore directive",
                    "safe",
                    edit(7, 17, 7, 37, "")
                )
            ),
        ]
    );
}

#[test]
fn ambiguous_or_bound_candidates_get_no_fix() {
    // Two columns in range, even when one is closer; formals already bound
    // by an exact or a quoted name.
    let files = project(
        "d <- data.frame(disp = 1, displ = 2)
m <- d$dispp
n <- d$displl
f <- function(scale, x) scale * x
f(scale = 1, scal = 2)
f(\"scale\" = 2L, sclae = 3L, x = 1)
f(\"\\x73cale\" = 2L, sclae = 3L, x = 1)
g <- function(`scale`, x) scale * x
g(\"scale\" = 1, x = 1)
h <- function(`scale`, scal = 10L, x) scale + scal * x
h(scale = 2L, x = 1)
f(\"sca\" = 2L, sclae = 3L, x = 1)
f(r\"(scale)\" = 2L, sclae = 3L, x = 1)
f(sca = 2L, sclae = 3L, x = 1)
wrap <- function(...) f(sclae = 1, ignored = ...)
wrap2 <- function(...) f(sclae = 1, ignored = `\\x2e..`)
",
    );
    let output = ry(&files, &["a.R", "--output-format", "json", "--exit-zero"]);
    let diagnostics = output.json();
    let codes: Vec<_> = diagnostics
        .as_array()
        .unwrap()
        .iter()
        .map(|d| (d["code"].as_str().unwrap(), d.get("fixes").is_some()))
        .collect();
    assert!(
        codes.iter().filter(|(code, _)| *code == "RY060").count() == 2,
        "{output:?}"
    );
    assert!(codes.iter().any(|(code, _)| *code == "RY090"), "{output:?}");
    assert!(codes.iter().all(|(_, fixed)| !fixed), "{output:?}");
    // Both dots wrappers still report the typo, without a fix.
    for line in [15, 16] {
        assert!(
            diagnostics
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["code"] == "RY090" && d["line"] == line),
            "line {line}: {output:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn fix_writes_through_a_symlink() {
    let files = project("");
    files
        .write_file("real.R", "same <- 1L == 1L # ry: ignore[RY034]\n")
        .unwrap();
    std::fs::remove_file(files.root().join("a.R")).unwrap();
    std::os::unix::fs::symlink("real.R", files.root().join("a.R")).unwrap();
    let fixed = ry(&files, &["a.R", "--fix"]);
    assert!(fixed.success(), "{fixed:?}");
    let link = files.root().join("a.R");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(
        std::fs::read_to_string(files.root().join("real.R")).unwrap(),
        "same <- 1L == 1L\n"
    );
}

#[test]
fn fix_applies_safe_fixes_only_and_is_idempotent() {
    // Both codes are unused, so their two fixes overlap on the `, `
    // between them: the first pass applies one and refuses the other, and
    // the re-check removes the directive the first edit left behind.
    let source = format!("{SOURCE}both <- 1L == 1L # ry: ignore[RY034, RY102]\n");
    let files = project(&source);
    let fixed = ry(&files, &["a.R", "--fix", "--output-format", "concise"]);
    let after = std::fs::read_to_string(files.root().join("a.R")).unwrap();
    let expected = SOURCE.replace(" # ry: ignore[RY034]", "") + "both <- 1L == 1L\n";
    assert_eq!(after, expected, "{fixed:?}");
    assert!(
        fixed
            .stderr()
            .contains("ry: a.R: applied 3 fix(es)\nry: applied 3 fix(es) in 1 file(s)"),
        "{fixed:?}"
    );
    // Unsafe fixes stay reported and unapplied; the run still fails on RY060.
    let remaining: Vec<_> = fixed
        .stdout()
        .lines()
        .map(|line| {
            line.split(" [")
                .nth(1)
                .unwrap_or(line)
                .get(..5)
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(
        remaining,
        ["RY060", "RY060", "RY091", "RY090", "RY112"],
        "{fixed:?}"
    );
    assert_eq!(fixed.code(), Some(1));

    let again = ry(&files, &["a.R", "--fix", "--output-format", "concise"]);
    assert!(
        again.stderr().contains("ry: no safe fixes to apply"),
        "{again:?}"
    );
    assert_eq!(
        std::fs::read_to_string(files.root().join("a.R")).unwrap(),
        after
    );
    assert_eq!(again.stdout(), fixed.stdout());
}

#[test]
fn fix_refuses_stdin_and_watch() {
    let files = project(SOURCE);
    let stdin = check()
        .args(["-", "--stdin-filename", "a.R", "--fix"])
        .cwd(files.root())
        .stdin(SOURCE)
        .run();
    assert!(!stdin.success(), "{stdin:?}");
    assert!(
        stdin.stderr().contains("--fix cannot be used with stdin"),
        "{stdin:?}"
    );
    let watch = ry(&files, &["a.R", "--fix", "--watch"]);
    assert_eq!(watch.code(), Some(2), "{watch:?}");
    let refusal = watch.stderr();
    assert!(
        refusal.contains("cannot be used with")
            && refusal.contains("'--fix'")
            && refusal.contains("'--watch'"),
        "{watch:?}"
    );
    assert_eq!(
        std::fs::read_to_string(files.root().join("a.R")).unwrap(),
        SOURCE
    );
}

#[cfg(target_os = "linux")]
#[test]
fn fix_refuses_display_paths_that_several_files_share() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let unused = "same <- 1L == 1L # ry: ignore[RY034]\n";
    let other = "same <- 1L == 1L # ry: ignore[RY034]\nkeep <- 1\n";
    let files = FixtureProject::empty().unwrap();
    let root = files.root();
    let raw = root.join(OsString::from_vec(b"bad\xff.R".to_vec()));
    let unicode = root.join("bad\u{fffd}.R");
    let alone = root.join(OsString::from_vec(b"solo\xff.R".to_vec()));
    std::fs::write(&raw, unused).unwrap();
    std::fs::write(&unicode, other).unwrap();
    std::fs::write(&alone, unused).unwrap();
    // Both `bad` files display as `bad\u{fffd}.R`, so neither JSON nor
    // `--fix` may locate an edit there.
    let json = ry(&files, &[".", "--output-format", "json", "--exit-zero"]);
    let fixed_paths: Vec<_> = json
        .json()
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d.get("fixes").is_some())
        .map(|d| d["path"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(fixed_paths, ["./solo\u{fffd}.R"], "{json:?}");
    let fixed = ry(&files, &[".", "--fix"]);
    assert_eq!(std::fs::read_to_string(&raw).unwrap(), unused, "{fixed:?}");
    assert_eq!(std::fs::read_to_string(&unicode).unwrap(), other);
    // A lossy name of its own is fixed at its native path.
    assert_eq!(
        std::fs::read_to_string(&alone).unwrap(),
        "same <- 1L == 1L\n",
        "{fixed:?}"
    );
}

#[test]
fn assignment_targets_get_no_column_rename() {
    let files = project(
        "frames <- list(data.frame(disp = 1L))
x <- frames[[1L]]$dispp
frames[[1L]]$dispp <- 2L
",
    );
    let output = ry(&files, &["a.R", "--output-format", "json", "--exit-zero"]);
    let ry060: Vec<_> = output
        .json()
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["code"] == "RY060")
        .map(|d| (d["line"].as_u64().unwrap(), d.get("fixes").is_some()))
        .collect();
    assert_eq!(ry060, [(2, true), (3, false)], "{output:?}");
}

#[cfg(unix)]
#[test]
fn fix_reports_an_unwritable_file_and_fixes_the_rest() {
    use std::os::unix::fs::PermissionsExt;
    let unused = "same <- 1L == 1L # ry: ignore[RY034]\n";
    let files = FixtureProject::empty().unwrap();
    files.write_file("ro/a.R", unused).unwrap();
    files.write_file("b.R", unused).unwrap();
    let locked = files.root().join("ro");
    /// Restores the directory's mode even when an assertion panics, so
    /// the fixture can still be deleted.
    struct Unlock<'a>(&'a std::path::Path);
    impl Drop for Unlock<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let _unlock = Unlock(&locked);
    // Root ignores directory permissions; nothing to test then.
    if tempfile::NamedTempFile::new_in(&locked).is_ok() {
        return;
    }
    let fixed = ry(&files, &[".", "--fix", "--output-format", "concise"]);
    assert_eq!(
        std::fs::read_to_string(files.root().join("b.R")).unwrap(),
        "same <- 1L == 1L\n",
        "{fixed:?}"
    );
    assert_eq!(std::fs::read_to_string(locked.join("a.R")).unwrap(), unused);
    assert!(fixed.stderr().contains("a.R: not fixed:"), "{fixed:?}");
    // The run still reports what remains, and fails.
    assert!(fixed.stdout().contains("[RY113]"), "{fixed:?}");
    assert_eq!(fixed.code(), Some(1));
}

#[test]
fn fix_removes_leading_utf8_bom() {
    let files = FixtureProject::empty().unwrap();
    let path = files.root().join("bom.R");
    std::fs::write(&path, b"\xef\xbb\xbfx <- 1L\n").unwrap();
    let fixed = ry(&files, &["bom.R", "--fix", "--output-format", "concise"]);
    assert!(fixed.success(), "{fixed:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"x <- 1L\n");
    assert!(fixed.stdout().is_empty(), "{fixed:?}");
}

#[test]
fn unsafe_fixes_flag_applies_ry034_and_ry102_fixes() {
    let source = "x <- 1L\ny <- x == NA\nz <- list(\"a\" <- 1L)\n";
    let files = project(source);

    // Without `--unsafe-fixes`, `--fix` leaves unsafe fixes untouched.
    let safe_only = ry(&files, &["a.R", "--fix", "--output-format", "concise"]);
    assert_eq!(
        std::fs::read_to_string(files.root().join("a.R")).unwrap(),
        source,
        "{safe_only:?}"
    );

    // `--unsafe-fixes` requires `--fix`.
    let refused = ry(&files, &["a.R", "--unsafe-fixes"]);
    assert_eq!(refused.code(), Some(2), "{refused:?}");

    // With `--fix --unsafe-fixes`, both unsafe fixes apply cleanly.
    let applied = ry(
        &files,
        &[
            "a.R",
            "--fix",
            "--unsafe-fixes",
            "--output-format",
            "concise",
        ],
    );
    assert!(applied.success(), "{applied:?}");
    assert!(
        applied.stderr().contains(
            "ry: a.R: applied 2 fix(es) (2 unsafe)\nry: applied 2 fix(es) (2 unsafe) in 1 file(s)"
        ),
        "{applied:?}"
    );
    assert_eq!(
        std::fs::read_to_string(files.root().join("a.R")).unwrap(),
        "x <- 1L\ny <- is.na(x)\nz <- list(\"a\" = 1L)\n"
    );
}

#[test]
fn profile_flag_and_config_select_curated_rule_sets() {
    // Contains: RY040 (error), RY010 (warning), RY003 (opt-in info).
    let source = "a <- \"x\" + 1L\nb <- missing_name\nif (1L) 2L\n";
    let files = project(source);

    let errors_only = check()
        .args([
            "a.R",
            "--profile",
            "errors-only",
            "--output-format",
            "json",
            "--exit-zero",
        ])
        .cwd(files.root())
        .run();
    let codes = |out: &CliOutput| -> Vec<String> {
        out.json()
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["code"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(codes(&errors_only), ["RY040"], "{errors_only:?}");

    let recommended = check()
        .args([
            "a.R",
            "--profile",
            "recommended",
            "--output-format",
            "json",
            "--exit-zero",
        ])
        .cwd(files.root())
        .run();
    let rec_codes = codes(&recommended);
    assert!(rec_codes.contains(&"RY040".to_string()), "{rec_codes:?}");
    assert!(rec_codes.contains(&"RY010".to_string()), "{rec_codes:?}");
    assert!(!rec_codes.contains(&"RY003".to_string()), "{rec_codes:?}");

    let strict = check()
        .args([
            "a.R",
            "--profile",
            "strict",
            "--output-format",
            "json",
            "--exit-zero",
        ])
        .cwd(files.root())
        .run();
    let strict_codes = codes(&strict);
    assert!(
        strict_codes.contains(&"RY040".to_string()),
        "{strict_codes:?}"
    );
    assert!(
        strict_codes.contains(&"RY010".to_string()),
        "{strict_codes:?}"
    );
    assert!(
        strict_codes.contains(&"RY003".to_string()),
        "{strict_codes:?}"
    );

    // `ry.toml` `profile = "errors-only"` works identically without the flag.
    files
        .write_file("ry.toml", "profile = \"errors-only\"\n")
        .unwrap();
    let from_cfg = check()
        .args(["a.R", "--output-format", "json", "--exit-zero"])
        .cwd(files.root())
        .run();
    assert_eq!(codes(&from_cfg), ["RY040"], "{from_cfg:?}");
}
