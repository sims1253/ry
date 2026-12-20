//! LSP integration tests for opt-in script-entrypoint mode (#586).

use crate::harness::{
    file_uri, join_session, notify_changed, notify_created, notify_deleted, open_published,
    spawn_watching_session, sync_barrier,
};
use ry_testkit::FixtureProject;
use serde_json::{Value, json};

fn diag_codes(params: &Value) -> Vec<String> {
    params.get("params").unwrap_or(params)["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| d["code"].as_str().unwrap_or("").to_string())
        .collect()
}

fn normalized_diags(params: &Value) -> Vec<(Value, Value, Value, Value)> {
    let mut diags: Vec<_> = params.get("params").unwrap_or(params)["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            (
                d["range"].clone(),
                d["severity"].clone(),
                d["code"].clone(),
                d["message"].clone(),
            )
        })
        .collect();
    diags.sort_by_key(|d| format!("{d:?}"));
    diags
}

#[test]
fn lsp_entrypoint_mode_tracks_unsaved_sourced_overlay_and_watched_file_edits() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "script-mode = \"entrypoint\"\n")
        .unwrap();
    fixture.write_file("helpers.R", "x <- 1L\n").unwrap();
    fixture
        .write_file("unused.R", "neighbor_only <- 1L\n")
        .unwrap();
    let entry_text = "source(\"helpers.R\")\nx + 1L\nneighbor_only\n";
    fixture.write_file("entry.R", entry_text).unwrap();

    let (mut session, server) = spawn_watching_session(&[fixture.root()]);
    let entry_uri = file_uri(&fixture.path("entry.R"));
    let helpers_uri = file_uri(&fixture.path("helpers.R"));

    // Initial open: helpers.R sets x <- 1L, unused.R does NOT leak neighbor_only.
    let initial = open_published(&mut session, &entry_uri, 1, entry_text);
    let initial_codes = diag_codes(&initial);
    assert!(
        initial_codes.contains(&"RY010".to_string()),
        "neighbor_only must remain unbound: {initial:#?}"
    );
    assert!(
        !initial_codes.contains(&"RY040".to_string()),
        "x <- 1L should keep x + 1L clean: {initial:#?}"
    );

    // Unsaved overlay on sourced helpers.R flips x to character -> entry.R emits RY040.
    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    session.open(&helpers_uri, 1, "x <- \"oops\"\n").unwrap();
    let after_overlay = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    assert!(
        diag_codes(&after_overlay).contains(&"RY040".to_string()),
        "unsaved helpers.R overlay must propagate RY040 to entry.R: {after_overlay:#?}"
    );

    // Close helpers.R (reverts to disk x <- 1L) -> RY040 clears.
    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    session
        .notify(
            "textDocument/didClose",
            json!({ "textDocument": { "uri": helpers_uri } }),
        )
        .unwrap();
    let after_close = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    let after_close_diags = normalized_diags(&after_close);
    assert_eq!(
        after_close_diags,
        normalized_diags(&initial),
        "closing helpers.R must restore initial diagnostics exactly: {after_close:#?}"
    );
    assert!(
        after_close["params"]["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|d| d["code"] == "RY010"
                && d["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("neighbor_only"))),
        "closing helpers.R must preserve RY010 for neighbor_only: {after_close:#?}"
    );

    // Watched-file edit on disk changes helpers.R to x <- "disk_oops" -> entry.R emits RY040.
    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    fixture
        .write_file("helpers.R", "x <- \"disk_oops\"\n")
        .unwrap();
    notify_changed(&mut session, &helpers_uri);
    let after_edit = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    assert!(
        diag_codes(&after_edit).contains(&"RY040".to_string()),
        "watched helpers.R edit must update entry.R: {after_edit:#?}"
    );

    // Watched-file delete on helpers.R degrades conservatively (no RY040, no RY010).
    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    std::fs::remove_file(fixture.path("helpers.R")).unwrap();
    notify_deleted(&mut session, &helpers_uri);
    let after_delete = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    let deleted_codes = diag_codes(&after_delete);
    assert!(
        !deleted_codes.contains(&"RY040".to_string())
            && !deleted_codes.contains(&"RY010".to_string()),
        "deleted sourced file must degrade conservatively: {after_delete:#?}"
    );

    // Watched-file create re-adds helpers.R and restores RY040 on entry.R.
    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    fixture.write_file("helpers.R", "x <- \"back\"\n").unwrap();
    notify_created(&mut session, &helpers_uri);
    let after_recreate = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    assert!(
        diag_codes(&after_recreate).contains(&"RY040".to_string()),
        "re-added helpers.R must restore RY040 on entry.R: {after_recreate:#?}"
    );

    join_session(session, server);
}

#[test]
fn lsp_entrypoint_matches_materialized_cli_diagnostics() {
    let live = FixtureProject::empty().unwrap();
    let materialized = FixtureProject::empty().unwrap();

    for project in [&live, &materialized] {
        project
            .write_file("ry.toml", "script-mode = \"entrypoint\"\n")
            .unwrap();
        project
            .write_file("unused.R", "neighbor_only <- 1L\n")
            .unwrap();
    }
    let entry_text = "source(\"helpers.R\")\nx + 1L\nneighbor_only\n";
    live.write_file("helpers.R", "x <- 1L\n").unwrap();
    live.write_file("entry.R", entry_text).unwrap();

    materialized
        .write_file("helpers.R", "x <- \"unsaved\"\n")
        .unwrap();
    materialized.write_file("entry.R", entry_text).unwrap();

    let (mut session, server) = spawn_watching_session(&[live.root()]);
    let entry_uri = file_uri(&live.path("entry.R"));
    let helpers_uri = file_uri(&live.path("helpers.R"));
    let _ = open_published(&mut session, &entry_uri, 1, entry_text);

    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    session.open(&helpers_uri, 1, "x <- \"unsaved\"\n").unwrap();
    let lsp_pub = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    let mut lsp_codes = diag_codes(&lsp_pub);
    lsp_codes.sort();

    let cli_diags = crate::harness::cli_diagnostics(materialized.root(), ".", &[]);
    let mut cli_codes: Vec<String> = cli_diags
        .into_iter()
        .filter(|d| d.path.ends_with("entry.R"))
        .map(|d| d.code)
        .collect();
    cli_codes.sort();
    assert_eq!(lsp_codes, cli_codes);

    join_session(session, server);
}

#[test]
fn lsp_entrypoint_invalidates_when_watched_non_r_sourced_file_changes() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "script-mode = \"entrypoint\"\n")
        .unwrap();
    fixture.write_file("helper.inc", "x <- 1L\n").unwrap();
    let entry_text = "source(\"helper.inc\")\nx + 1L\n";
    fixture.write_file("entry.R", entry_text).unwrap();

    let (mut session, server) = spawn_watching_session(&[fixture.root()]);
    let entry_uri = file_uri(&fixture.path("entry.R"));
    let helper_uri = file_uri(&fixture.path("helper.inc"));

    let initial = open_published(&mut session, &entry_uri, 1, entry_text);
    assert!(
        !diag_codes(&initial).contains(&"RY040".to_string()),
        "initial helper.inc defines integer x: {initial:#?}"
    );

    sync_barrier(&mut session, &entry_uri);
    let mark = session.publication_mark();
    fixture.write_file("helper.inc", "x <- \"oops\"\n").unwrap();
    notify_changed(&mut session, &helper_uri);
    let after_edit = session
        .published_diagnostics_after(&entry_uri, mark)
        .unwrap();
    assert!(
        diag_codes(&after_edit).contains(&"RY040".to_string()),
        "watched non-R helper.inc edit must invalidate script cache and update entry.R: {after_edit:#?}"
    );

    join_session(session, server);
}
