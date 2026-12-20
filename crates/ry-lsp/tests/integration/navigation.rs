//! Cross-file Go-to-Definition and Find-References LSP integration tests (#88).

use ry_testkit::FixtureProject;
use serde_json::{Value, json};

use crate::harness::{file_uri, join_session, spawn_session};

fn goto_definition(
    session: &mut crate::harness::ClientSession,
    uri: &str,
    line: u32,
    character: u32,
) -> Option<Value> {
    let result = session
        .request(
            "textDocument/definition",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character}
            }),
        )
        .unwrap();
    if result.is_null() { None } else { Some(result) }
}

fn find_references(
    session: &mut crate::harness::ClientSession,
    uri: &str,
    line: u32,
    character: u32,
    include_declaration: bool,
) -> Vec<Value> {
    let result = session
        .request(
            "textDocument/references",
            json!({
                "textDocument": {"uri": uri},
                "position": {"line": line, "character": character},
                "context": {"includeDeclaration": include_declaration}
            }),
        )
        .unwrap();
    if result.is_null() {
        Vec::new()
    } else {
        result.as_array().unwrap().clone()
    }
}

#[test]
fn capabilities_advertise_definition_and_references_but_not_rename() {
    let fixture = FixtureProject::empty().unwrap();
    let (mut session, server) = crate::harness::spawn_server();
    let init = session
        .request(
            "initialize",
            json!({
                "processId": null,
                "rootUri": file_uri(fixture.root()),
                "capabilities": {}
            }),
        )
        .unwrap();
    session.notify("initialized", json!({})).unwrap();
    let caps = &init["capabilities"];
    assert_eq!(caps["definitionProvider"], json!(true));
    assert_eq!(caps["referencesProvider"], json!(true));
    assert!(
        caps.get("renameProvider").is_none() || caps["renameProvider"].is_null(),
        "renameProvider must not be advertised: {caps}"
    );
    join_session(session, server);
}

#[test]
fn cross_file_definition_to_unopened_file_with_utf16_unicode_range() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("DESCRIPTION", "Package: navdemo\nVersion: 0.1.0\n")
        .unwrap();
    // Line 0: "# 😀 heading"
    // Line 1: "x <- \"😀\"; greet <- function(name) paste0(\"hi \", name)"
    // `greet` starts at UTF-16 column 11 (since `😀` is 2 UTF-16 code units!)
    let helpers_src = "# 😀 heading\nx <- \"😀\"; greet <- function(name) paste0(\"hi \", name)\n";
    fixture.write_file("R/helpers.R", helpers_src).unwrap();
    fixture
        .write_file("R/main.R", "res <- greet(\"world\")\n")
        .unwrap();

    let helpers_uri = file_uri(&fixture.path("R/helpers.R"));
    let main_uri = file_uri(&fixture.path("R/main.R"));

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    // Open ONLY R/main.R; R/helpers.R stays unopened on disk.
    session
        .open(&main_uri, 1, "res <- greet(\"world\")\n")
        .unwrap();
    // Wait for initial workspace index + publication.
    session.published_diagnostics_after(&main_uri, 0).unwrap();

    let def = goto_definition(&mut session, &main_uri, 0, 8)
        .expect("expected cross-file definition in unopened R/helpers.R");
    assert_eq!(def["uri"], helpers_uri);
    assert_eq!(
        def["range"],
        json!({
            "start": {"line": 1, "character": 11},
            "end": {"line": 1, "character": 16}
        })
    );
    join_session(session, server);
}

#[test]
fn cross_file_references_include_declaration_and_exclude_shadow_nse_s3() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("DESCRIPTION", "Package: refdemo\nVersion: 0.1.0\n")
        .unwrap();
    let a_src = "\
target_fn <- function(v) v + 1L
target_fn.sub <- function(v) v + 2L
";
    let b_src = "\
call_site <- function() {
  target_fn(1L)
}
shadowed <- function(target_fn) {
  target_fn(2L)
}
nse_case <- function(df) {
  target_fn <- 10L
  dplyr::filter(df, target_fn > 1)
}
s3_call <- function(x) target_fn.sub(x)
";
    fixture.write_file("R/a.R", a_src).unwrap();
    fixture.write_file("R/b.R", b_src).unwrap();

    let a_uri = file_uri(&fixture.path("R/a.R"));
    let b_uri = file_uri(&fixture.path("R/b.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    // Open only R/b.R; R/a.R remains unopened on disk.
    session.open(&b_uri, 1, b_src).unwrap();
    session.published_diagnostics_after(&b_uri, 0).unwrap();

    let with_decl = find_references(&mut session, &b_uri, 1, 3, true);
    assert_eq!(with_decl.len(), 2, "{with_decl:?}");
    assert_eq!(with_decl[0]["uri"], a_uri);
    assert_eq!(
        with_decl[0]["range"],
        json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 9}})
    );
    assert_eq!(with_decl[1]["uri"], b_uri);
    assert_eq!(
        with_decl[1]["range"],
        json!({"start": {"line": 1, "character": 2}, "end": {"line": 1, "character": 11}})
    );

    let without_decl = find_references(&mut session, &b_uri, 1, 3, false);
    assert_eq!(without_decl.len(), 1, "{without_decl:?}");
    assert_eq!(without_decl[0]["uri"], b_uri);

    // Open R/a.R and verify querying from definition site returns the exact same set.
    session.open(&a_uri, 1, a_src).unwrap();
    session.published_diagnostics_after(&a_uri, 0).unwrap();
    let from_def = find_references(&mut session, &a_uri, 0, 2, true);
    assert_eq!(from_def, with_decl);

    join_session(session, server);
}

#[test]
fn unsaved_buffer_overlay_updates_definition_and_references() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("DESCRIPTION", "Package: overlaydemo\nVersion: 0.1.0\n")
        .unwrap();
    fixture
        .write_file("R/defs.R", "compute <- function(x) x + 1L\n")
        .unwrap();
    fixture.write_file("R/use.R", "v <- compute(1L)\n").unwrap();

    let defs_uri = file_uri(&fixture.path("R/defs.R"));
    let use_uri = file_uri(&fixture.path("R/use.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(&defs_uri, 1, "compute <- function(x) x + 1L\n")
        .unwrap();
    session.open(&use_uri, 1, "v <- compute(1L)\n").unwrap();
    session.published_diagnostics_after(&use_uri, 0).unwrap();

    let def_before = goto_definition(&mut session, &use_uri, 0, 6).unwrap();
    assert_eq!(def_before["range"]["start"]["line"], 0);

    // Move `compute` down two lines in an unsaved buffer edit.
    session
        .change(
            &defs_uri,
            2,
            json!([{"text": "\n\ncompute <- function(x) x + 2L\n"}]),
        )
        .unwrap();
    let def_after = goto_definition(&mut session, &use_uri, 0, 6).unwrap();
    assert_eq!(def_after["uri"], defs_uri);
    assert_eq!(
        def_after["range"],
        json!({"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 7}})
    );
    join_session(session, server);
}

#[test]
fn script_entrypoint_mode_jumps_to_sourced_file_only() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "script-mode = \"entrypoint\"\n")
        .unwrap();
    fixture
        .write_file("helper.R", "\n# sourced\nmy_op <- function(x) x + 1L\n")
        .unwrap();
    fixture
        .write_file(
            "neighbor.R",
            "my_op <- function(x) x + 999L\nonly_neighbor <- function() 1L\n",
        )
        .unwrap();
    fixture
        .write_file(
            "main.R",
            "source(\"helper.R\")\na <- my_op(1L)\nb <- only_neighbor()\n",
        )
        .unwrap();

    let helper_uri = file_uri(&fixture.path("helper.R"));
    let main_uri = file_uri(&fixture.path("main.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    session
        .open(
            &main_uri,
            1,
            "source(\"helper.R\")\na <- my_op(1L)\nb <- only_neighbor()\n",
        )
        .unwrap();
    session.published_diagnostics_after(&main_uri, 0).unwrap();

    // `my_op` resolves to sourced `helper.R` line 2.
    let def = goto_definition(&mut session, &main_uri, 1, 6)
        .expect("expected definition in sourced helper.R");
    assert_eq!(def["uri"], helper_uri);
    assert_eq!(
        def["range"],
        json!({"start": {"line": 2, "character": 0}, "end": {"line": 2, "character": 5}})
    );

    // `only_neighbor` from unrelated sibling script must NOT resolve.
    assert_eq!(goto_definition(&mut session, &main_uri, 2, 6), None);
    join_session(session, server);
}
