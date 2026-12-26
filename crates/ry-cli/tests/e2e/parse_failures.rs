//! Files ry cannot parse at all still reach every output format (#743).

use crate::support::{check, write};

/// One call nested past ry's syntax nesting limit of 128, and past R's own
/// limit of 49 brackets, so R rejects it too.
fn too_deep() -> Vec<u8> {
    format!("{}1{}\n", "f(".repeat(512), ")".repeat(512)).into_bytes()
}

#[test]
fn unparseable_file_is_one_ry000_in_every_format() {
    let temp = tempfile::tempdir().unwrap();
    let deep = too_deep();
    write(temp.path(), &[("deep.R", &deep), ("ok.R", b"x <- 1\n")]);

    let json = check()
        .cwd(temp.path())
        .args(["--output-format", "json", "--exit-zero", "deep.R", "ok.R"])
        .run();
    assert!(json.success(), "{json:?}");
    assert_eq!(json.findings(), [["deep.R", "RY000", "error"]]);
    let diagnostic = &json.json()[0];
    // The column is where the parser stops, not the start of the file; the
    // other formats must agree with it.
    assert_eq!(diagnostic["line"], 1, "{diagnostic}");
    let column = diagnostic["column"].as_u64().unwrap();
    assert!(column > 1, "{diagnostic}");
    assert!(
        diagnostic["message"]
            .as_str()
            .unwrap()
            .contains("contextstack overflow"),
        "{diagnostic}"
    );

    for (format, expected) in [
        ("concise", format!("deep.R:1:{column}: error: [RY000]")),
        ("full", format!("deep.R:1:{column}: error: [RY000]")),
        (
            "github",
            format!("::error file=deep.R,line=1,col={column}::RY000:"),
        ),
        ("gitlab", "\"check_name\": \"RY000\"".to_owned()),
        ("junit", "<testcase name=\"RY000: deep.R:1\"".to_owned()),
    ] {
        let output = check()
            .cwd(temp.path())
            .args(["--output-format", format, "deep.R"])
            .run();
        assert_eq!(output.code(), Some(1), "{format}: {output:?}");
        assert!(output.stdout().contains(&expected), "{format}: {output:?}");
    }

    let human = check().cwd(temp.path()).arg("deep.R").run();
    assert!(
        human.stderr().contains("checked 0 file(s), 1 error(s)"),
        "{human:?}"
    );
}

/// The RY000's column counts characters, like every other finding's, so
/// multibyte characters before the parser's position move it by their
/// character count, not their byte length.
#[test]
fn unparseable_file_ry000_column_counts_characters() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = "s <- \"é😀\"; ";
    let mut prefixed = prefix.as_bytes().to_vec();
    prefixed.extend(too_deep());
    write(
        temp.path(),
        &[("deep.R", &too_deep()), ("wide.R", &prefixed)],
    );

    let column = |file: &str| {
        let json = check()
            .cwd(temp.path())
            .args(["--output-format", "json", "--exit-zero", file])
            .run();
        assert_eq!(json.findings(), [[file, "RY000", "error"]], "{json:?}");
        let diagnostic = &json.json()[0];
        assert_eq!(diagnostic["line"], 1, "{diagnostic}");
        diagnostic["column"].as_u64().unwrap()
    };
    let shift = column("wide.R") - column("deep.R");
    assert_eq!(shift, prefix.chars().count() as u64);
}

/// Invalid UTF-8 decodes lossily, so an unreadable file needs a permission
/// error. Root reads it anyway, so the test skips itself there.
#[cfg(unix)]
#[test]
fn unreadable_file_is_one_ry000_at_the_start() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), &[("locked.R", b"x <- 1\n")]);
    let locked = temp.path().join("locked.R");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&locked).is_ok() {
        eprintln!("skipping: permissions do not stop this user from reading");
        return;
    }

    let json = check()
        .cwd(temp.path())
        .args(["--output-format", "json", "locked.R"])
        .run();
    assert_eq!(json.code(), Some(1), "{json:?}");
    assert_eq!(json.findings(), [["locked.R", "RY000", "error"]]);
    let diagnostic = &json.json()[0];
    assert_eq!(
        (&diagnostic["line"], &diagnostic["column"]),
        (&1.into(), &1.into())
    );
    let message = diagnostic["message"].as_str().unwrap();
    assert!(
        message.starts_with("cannot read file: ") && message.ends_with("; file not checked"),
        "{diagnostic}"
    );
}

/// Source nested past ry's limit at a depth R allows is not a syntax error: R's parser accepts
/// 512 unary minuses. The file is one RY129 warning, the run does not fail,
/// and the other files are still checked (#887).
#[test]
fn valid_r_past_the_nesting_limit_is_one_ry129_warning() {
    let temp = tempfile::tempdir().unwrap();
    let deep = format!("x <- {}1\n", "-".repeat(512));
    write(
        temp.path(),
        &[("deep.R", deep.as_bytes()), ("ok.R", b"y <- undefined_y\n")],
    );

    let json = check()
        .cwd(temp.path())
        .args(["--output-format", "json", "deep.R", "ok.R"])
        .run();
    assert!(json.success(), "{json:?}");
    assert_eq!(
        json.findings(),
        [["deep.R", "RY129", "warning"], ["ok.R", "RY010", "warning"]]
    );
    let message = json.json()[0]["message"].as_str().unwrap().to_owned();
    assert_eq!(
        message,
        "source exceeds ry's syntax nesting limit of 128; file not checked"
    );

    let human = check().cwd(temp.path()).arg("deep.R").run();
    assert!(human.success(), "{human:?}");
    assert!(
        human.stderr().contains("deep.R: not analyzed at 1:"),
        "{human:?}"
    );
    assert!(!human.stderr().contains("parse error"), "{human:?}");
}

#[cfg(unix)]
#[test]
fn closed_stderr_pipe_preserves_failure_exit_code() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_ry"))
        .args(["explain-rule", "RY999"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(writer))
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(1),
        "closed stderr pipe must not turn a failing command into exit 0: {status:?}"
    );
}
