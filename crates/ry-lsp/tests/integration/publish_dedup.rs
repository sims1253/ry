//! `textDocument/publishDiagnostics` skips unchanged files while still
//! publishing cross-file updates and empty clears (#1025).

use crate::harness::{
    change_published, count_code, file_uri, join_session, open_published, spawn_session,
    sync_barrier,
};
use ry_testkit::FixtureProject;
use serde_json::json;
use std::time::Duration;

const QUIET_WINDOW: Duration = Duration::from_millis(500);

fn assert_no_redundant_publication(
    session: &mut crate::harness::ClientSession,
    uri: &str,
    mark: u64,
    context: &str,
) {
    let result = session.published_diagnostics_within(uri, mark, QUIET_WINDOW);
    assert!(
        matches!(result, Err(ref error) if error.kind() == std::io::ErrorKind::TimedOut),
        "{context}: expected no redundant publishDiagnostics for {uri}, got {result:?}"
    );
}

#[test]
fn signature_stable_edit_skips_unchanged_sibling_but_return_change_updates_it() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("ry.toml", "\n").unwrap();
    let a_initial = "leaf <- function() { x <- 1L; x }\n";
    let b_source = "res <- leaf() + 1L\n";
    let a_path = fixture.write_file("a.R", a_initial).unwrap();
    let b_path = fixture.write_file("b.R", b_source).unwrap();
    let a_uri = file_uri(&a_path);
    let b_uri = file_uri(&b_path);

    let capabilities = json!({
        "textDocument": {
            "publishDiagnostics": {
                "dataSupport": true
            }
        }
    });
    let (mut session, server) = spawn_session(&[fixture.root()], capabilities, None);
    sync_barrier(&mut session, &a_uri);

    let a_open = open_published(&mut session, &a_uri, 1, a_initial);
    assert_eq!(count_code(&a_open, "RY040"), 0);
    // Wait specifically for b.R's open publication (version 1), not an earlier
    // in-flight closed-disk notification (version null) triggered by opening a.R.
    let mut b_mark = session.publication_mark();
    session.open(&b_uri, 1, b_source).unwrap();
    let b_open = loop {
        let msg = session.published_diagnostics_after(&b_uri, b_mark).unwrap();
        if msg["params"]["version"] == json!(1) {
            break msg;
        }
        b_mark = session.publication_mark();
    };
    assert_eq!(count_code(&b_open, "RY040"), 0);
    crate::harness::drain_publications(&mut session, &a_uri);
    crate::harness::drain_publications(&mut session, &b_uri);

    // Signature-stable body edit in a.R: a.R republishes for version 2,
    // while unchanged sibling b.R must not receive a redundant notification.
    let b_mark = session.publication_mark();
    let a_edit = change_published(
        &mut session,
        &a_uri,
        2,
        "leaf <- function() { y <- 1L; y }\n",
    );
    assert_eq!(count_code(&a_edit, "RY040"), 0);
    assert_no_redundant_publication(&mut session, &b_uri, b_mark, "signature-stable body edit");

    // Return-type-changing edit in a.R: b.R MUST receive updated diagnostics.
    let b_mark = session.publication_mark();
    let a_break = change_published(&mut session, &a_uri, 3, "leaf <- function() 'oops'\n");
    assert_eq!(count_code(&a_break, "RY040"), 0);
    let b_updated = session.published_diagnostics_after(&b_uri, b_mark).unwrap();
    assert_eq!(count_code(&b_updated, "RY040"), 1);
    let b_diag = b_updated["params"]["diagnostics"][0].clone();
    assert!(
        b_diag
            .pointer("/data/ry/generation")
            .is_some_and(|v| v.is_u64()),
        "dataSupport: true must include data.ry.generation on published diagnostics: {b_diag}"
    );

    // Another signature-stable edit in a.R while b.R has non-empty diagnostics
    // (with dataSupport: true so diag_generation advances): b.R must NOT republish.
    let b_mark = session.publication_mark();
    let _ = change_published(
        &mut session,
        &a_uri,
        4,
        "leaf <- function() { z <- 'still_chr'; z }\n",
    );
    assert_no_redundant_publication(
        &mut session,
        &b_uri,
        b_mark,
        "signature-stable edit with existing sibling diagnostic",
    );

    // Code actions on the un-republished sibling b.R MUST still work even
    // though diag_generation advanced past b_diag's data.ry.generation.
    let actions = session
        .request(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": b_uri },
                "range": b_diag["range"],
                "context": { "diagnostics": [b_diag] }
            }),
        )
        .unwrap();
    assert!(
        actions.as_array().is_some_and(|arr| !arr.is_empty()),
        "code actions must still be returned for un-republished sibling b.R: {actions}"
    );

    // A diagnostic stamped with a stale document version or wrong generation
    // MUST still be rejected.
    for (field, value, label) in [
        ("version", json!(99), "stale-version"),
        ("generation", json!(0), "stale-generation"),
    ] {
        let mut stale_diag = b_updated["params"]["diagnostics"][0].clone();
        stale_diag["data"]["ry"][field] = value;
        let stale_actions = session
            .request(
                "textDocument/codeAction",
                json!({
                    "textDocument": { "uri": b_uri },
                    "range": stale_diag["range"],
                    "context": { "diagnostics": [stale_diag] }
                }),
            )
            .unwrap();
        assert!(
            stale_actions.is_null() || stale_actions.as_array().is_some_and(Vec::is_empty),
            "{label} diagnostic must not yield code actions: {stale_actions}"
        );
    }

    // Fixing the return type in a.R MUST clear b.R's diagnostics with [].
    let b_mark = session.publication_mark();
    let _ = change_published(&mut session, &a_uri, 5, "leaf <- function() 1L\n");
    let b_cleared = session.published_diagnostics_after(&b_uri, b_mark).unwrap();
    assert_eq!(count_code(&b_cleared, "RY040"), 0);
    assert!(
        b_cleared["params"]["diagnostics"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "expected empty diagnostics array when clearing b.R, got {b_cleared:?}"
    );

    join_session(session, server);
}
