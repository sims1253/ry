//! RY090/RY091 related locations reach `relatedInformation` only for
//! clients that advertise it. The range is UTF-16: `𝑥` is two units, so
//! the formal the CLI reports at 1-based scalar column 31 starts at
//! character 31 here.

use crate::harness;

use harness::{file_uri, join_session, normalize_diagnostics, spawn_session};
use ry_testkit::FixtureProject;
use serde_json::{Value, json};

const SOURCE: &str = "# Größe
helper <- function(lbl = \"𝑥\", scale) nchar(lbl) * scale
use <- function() {
  é <- \"a\"; helper(é)
}
";

/// The `relatedInformation` of each published diagnostic.
fn related(published: &Value) -> Vec<Value> {
    normalize_diagnostics(published)
        .iter()
        .map(|d| d.get("relatedInformation").cloned().unwrap_or(Value::Null))
        .collect()
}

#[test]
fn related_information_follows_the_capability_and_edits() {
    let fixture = FixtureProject::empty().unwrap();
    let path = fixture.write_file("uni.R", SOURCE).unwrap();
    let uri = file_uri(&path);
    let declared = |line: u32| {
        json!([{
            "location": {
                "uri": uri,
                "range": {"start": {"line": line, "character": 31}, "end": {"line": line, "character": 36}},
            },
            "message": "`scale` is declared here without a default value",
        }])
    };

    let capabilities =
        json!({"textDocument": {"publishDiagnostics": {"relatedInformation": true}}});
    let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
    let published = harness::open_published(&mut session, &uri, 1, SOURCE);
    assert_eq!(related(&published), [declared(1)], "{published}");

    let mark = session.publication_mark();
    let moved = format!("\n{SOURCE}");
    session.change(&uri, 2, json!([{"text": moved}])).unwrap();
    let published = session.published_diagnostics_after(&uri, mark).unwrap();
    assert_eq!(related(&published), [declared(2)], "{published}");
    join_session(session, server);

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let published = harness::open_published(&mut session, &uri, 1, SOURCE);
    assert_eq!(related(&published), [Value::Null], "{published}");
    join_session(session, server);
}

#[test]
fn cross_file_unicode_related_information_and_unsaved_overlay() {
    let fixture = FixtureProject::empty().unwrap();
    let callee_src = "# Größe\nneeds_num <- function(lbl = \"𝑥\", val) val + 1L\n";
    let caller_src = "run <- function() {\n  é <- \"bad\"\n  needs_num(val = é)\n}\n";
    let callee_path = fixture.write_file("R/b.R", callee_src).unwrap();
    let caller_path = fixture.write_file("R/a.R", caller_src).unwrap();
    let callee_uri = file_uri(&callee_path);
    let caller_uri = file_uri(&caller_path);

    let capabilities =
        json!({"textDocument": {"publishDiagnostics": {"relatedInformation": true}}});
    let (mut session, server) = spawn_session(&[fixture.root()], capabilities.clone(), None);
    let _ = harness::open_published(&mut session, &callee_uri, 1, callee_src);
    let published = harness::open_published(&mut session, &caller_uri, 1, caller_src);

    // On line 1 of R/b.R, `𝑥` is a surrogate pair (2 UTF-16 code units), so
    // `val` is at UTF-16 character 34..37 (CLI 1-based scalar column 34).
    let expected = |callee_line: u32| {
        json!([
            {
                "location": {
                    "uri": callee_uri,
                    "range": {
                        "start": {"line": callee_line, "character": 34},
                        "end": {"line": callee_line, "character": 37}
                    }
                },
                "message": "`val` is declared here"
            },
            {
                "location": {
                    "uri": caller_uri,
                    "range": {
                        "start": {"line": 1, "character": 2},
                        "end": {"line": 1, "character": 12}
                    }
                },
                "message": "`é` is assigned here"
            }
        ])
    };
    assert_eq!(related(&published), [expected(1)], "{published}");

    // Unsaved buffer edit in R/b.R shifts the cross-file related location in
    // R/a.R immediately without saving to disk.
    let mark = session.publication_mark();
    let moved_callee = format!("\n{callee_src}");
    session
        .change(&callee_uri, 2, json!([{"text": moved_callee}]))
        .unwrap();
    let republished = session
        .published_diagnostics_after(&caller_uri, mark)
        .unwrap();
    assert_eq!(related(&republished), [expected(2)], "{republished}");
    join_session(session, server);

    // Unopened workspace target: opening only R/a.R still resolves R/b.R via
    // path_to_uri and related_sources.
    let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
    let published = harness::open_published(&mut session, &caller_uri, 1, caller_src);
    assert_eq!(related(&published), [expected(1)], "{published}");
    join_session(session, server);

    // Capability off: cross-file relatedInformation is omitted.
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let published = harness::open_published(&mut session, &caller_uri, 1, caller_src);
    assert_eq!(related(&published), [Value::Null], "{published}");
    join_session(session, server);
}
