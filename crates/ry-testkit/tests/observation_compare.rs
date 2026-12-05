//! The comparator binary's exit status and report file (#843).

use std::fs;
use std::process::Command;

use serde_json::json;

fn run(observed_mode: &str) -> (Option<i32>, String, serde_json::Value) {
    let dir = tempfile::tempdir().unwrap();
    let ty = json!({
        "kind": "r_type", "mode": "integer", "length": {"kind": "known", "value": 1},
        "class": {"kind": "known", "names": [], "capacity": 4, "may_be_truncated": false},
        "columns": {"kind": "unknown"}, "members": {"kind": "not_applicable"},
        "function": {"kind": "not_applicable"}
    });
    let facts = json!({"schema_version": 1, "files": [{
        // As dump-facts writes it; on Windows this differs from std canonicalize.
        "path": ry_config::canonical_path(dir.path()).unwrap().join("a.R"), "source_hash": "sha256:1",
        "scopes": [{"kind": "top", "name": null, "span": {"bytes": [0, 8]},
            "bindings": [{"name": "x", "kind": "local", "type": ty}]}]
    }]});
    let profile = json!({
        "schema_version": 1, "producer": {"name": "test", "version": "0"},
        "runtime_version": "R 4.6.2",
        "files": [{"path": "a.R", "source_hash": "sha256:1", "scopes": [{
            "kind": "top", "span": {"bytes": [0, 8]}, "calls": 1,
            "bindings": [{"name": "x", "observed": [
                {"exit": "normal", "mode": observed_mode, "length": 1, "class": []}
            ]}]
        }]}]
    });
    fs::write(dir.path().join("facts.json"), facts.to_string()).unwrap();
    fs::write(dir.path().join("observed.json"), profile.to_string()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ry-observation-compare"))
        .current_dir(dir.path())
        .args(["--facts", "facts.json", "--observed", "observed.json"])
        .args(["--report", "report.json"])
        .output()
        .unwrap();
    let report = fs::read_to_string(dir.path().join("report.json")).unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
        serde_json::from_str(&report).unwrap(),
    )
}

#[test]
fn agreement_exits_zero() {
    let (code, stdout, report) = run("integer");
    assert_eq!(code, Some(0), "{stdout}");
    assert_eq!(report["bindings"][0]["verdict"], "agree");
}

#[test]
fn unsound_conflict_exits_one() {
    let (code, stdout, report) = run("character");
    assert_eq!(code, Some(1), "{stdout}");
    assert_eq!(report["summary"]["unsound"], 1);
    assert_eq!(report["bindings"][0]["conflict"], "unsound");
    assert!(stdout.contains("unsound: a.R@0 x: fact mode integer but observed character[1]"));
}

#[test]
fn help_exits_zero() {
    for flag in ["-h", "--help"] {
        let output = Command::new(env!("CARGO_BIN_EXE_ry-observation-compare"))
            .arg(flag)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{flag}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("usage: ry-observation-compare"), "{stdout}");
    }
}

#[test]
fn invalid_input_exits_two() {
    for args in [
        &["--facts", "missing.json"][..],
        &[
            "--facts",
            "a.json",
            "--facts",
            "b.json",
            "--observed",
            "c.json",
        ],
        &["--facts", "--report", "out.json", "--observed", "c.json"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_ry-observation-compare"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
}
