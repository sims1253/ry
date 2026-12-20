//! Live buffer overlays into workspace/package context resolution,
//! `.Rbuildignore` watcher registration and rescan handling, tightened JSON
//! rescan triggers, and LSP-vs-materialized-CLI equivalence.

use crate::harness;

use harness::{
    Published, answer_watcher_registration, cli_diagnostics, count_code, file_uri, join_session,
    notify_changed, open_published, spawn_session, spawn_watching_session, sync_barrier,
    watching_capabilities,
};
use ry_lsp::test_seam::Seam;
use ry_testkit::FixtureProject;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

fn stub_json(package: &str, return_mode: &str) -> String {
    serde_json::to_string(&json!({
        "schema_version": "1",
        "package": package,
        "version": "test",
        "functions": {
            "my_func": {
                "params": [],
                "return": {"mode": return_mode, "length": "1"}
            }
        }
    }))
    .unwrap()
}

fn published_from_lsp_text(diagnostics: &[Value], relative: &str, source: &str) -> Vec<Published> {
    let mut diags: Vec<_> = diagnostics
        .iter()
        .map(|value| {
            let start = &value["range"]["start"];
            let position = ry_testkit::normalize_position(
                source,
                &ry_testkit::ObservedPosition {
                    line: start["line"].as_u64().unwrap_or(0) as u32,
                    character: start["character"].as_u64().unwrap_or(0) as u32,
                    encoding: ry_testkit::PositionEncoding::Utf16,
                },
            )
            .expect("diagnostic start position must normalize");
            Published {
                path: relative.to_string(),
                code: value["code"].as_str().unwrap_or("").to_string(),
                severity: match value["severity"].as_u64() {
                    Some(1) => "error",
                    Some(2) => "warning",
                    Some(3) => "info",
                    Some(4) => "hint",
                    _ => "unknown",
                }
                .to_string(),
                message: value["message"].as_str().unwrap_or("").to_string(),
                line: position.line,
                byte_column: position.character,
            }
        })
        .collect();
    diags.sort();
    diags
}

fn diagnostics_from_burst(
    burst: &BTreeMap<String, Vec<Value>>,
    root: &Path,
    files: &[(&str, &str)],
) -> Vec<Published> {
    let mut all = Vec::new();
    for (relative, source) in files {
        let uri = file_uri(&root.join(relative));
        if let Some(diags) = burst.get(&uri) {
            all.extend(published_from_lsp_text(diags, relative, source));
        }
    }
    all.sort();
    all
}

/// Unsaved edits to an R buffer that add a `library()` attachment and a
/// namespace `assign()` call update workspace context resolution immediately
/// and match `ry check` run on the same state materialized to disk.
#[test]
fn unsaved_r_buffer_context_matches_materialized_cli() {
    let live = FixtureProject::empty().unwrap();
    let materialized = FixtureProject::empty().unwrap();
    let stub = stub_json("localdep", "list");

    for project in [&live, &materialized] {
        project
            .write_file("DESCRIPTION", "Package: demo\nVersion: 0.1.0\n")
            .unwrap();
        project
            .write_file("ry.toml", "typeshed = [\"stubs\"]\n")
            .unwrap();
        project.write_file("stubs/localdep.json", &stub).unwrap();
    }

    let disk_setup = "x <- 1L\n";
    let unsaved_setup = "assign(\"unsaved_ns_var\", 1L)\n";
    let disk_use = "y <- unsaved_ns_var\nif (my_func()) print(1)\n";
    let unsaved_use = "library(localdep)\ny <- unsaved_ns_var\nif (my_func()) print(1)\n";

    live.write_file("R/setup.R", disk_setup).unwrap();
    live.write_file("R/use.R", disk_use).unwrap();

    // Materialize the unsaved editor state on disk for the CLI oracle.
    materialized.write_file("R/setup.R", unsaved_setup).unwrap();
    materialized.write_file("R/use.R", unsaved_use).unwrap();

    let (mut session, server) = spawn_session(&[live.root()], json!({}), None);
    let setup_uri = file_uri(&live.path("R/setup.R"));
    let use_uri = file_uri(&live.path("R/use.R"));
    sync_barrier(&mut session, &use_uri);

    let initial = open_published(&mut session, &use_uri, 1, disk_use);
    assert_eq!(count_code(&initial, "RY010"), 1, "{initial}");
    assert_eq!(count_code(&initial, "RY001"), 0, "{initial}");

    // Apply unsaved edits to both R/setup.R and R/use.R (never written to disk).
    let mark = session.publication_mark();
    session.open(&setup_uri, 1, unsaved_setup).unwrap();
    session
        .change(&use_uri, 2, json!([{"text": unsaved_use}]))
        .unwrap();
    let burst = session
        .quiesce_diagnostics(&use_uri, mark, Duration::from_millis(500))
        .unwrap();
    let use_after = burst.get(&use_uri).cloned().unwrap_or_default();
    assert!(
        use_after.iter().all(|d| d["code"] != "RY010"),
        "unsaved assign() in R/setup.R must clear RY010 in R/use.R: {use_after:?}"
    );
    assert!(
        use_after.iter().any(|d| d["code"] == "RY001"),
        "unsaved library(localdep) must enable RY001 in R/use.R: {use_after:?}"
    );
    let lsp_after = diagnostics_from_burst(
        &burst,
        live.root(),
        &[("R/setup.R", unsaved_setup), ("R/use.R", unsaved_use)],
    );
    let cli_after = cli_diagnostics(materialized.root(), ".", &[]);
    assert_eq!(
        lsp_after, cli_after,
        "unsaved R buffer overlay must match materialized CLI"
    );

    join_session(session, server);
}

/// Unsaved edits to `NAMESPACE` and `DESCRIPTION` overlay disk reads during
/// workspace context resolution, and closing them without saving reverts to
/// the on-disk metadata.
#[test]
fn unsaved_namespace_and_description_overlay_matches_materialized_cli() {
    let live = FixtureProject::empty().unwrap();
    let materialized = FixtureProject::empty().unwrap();
    let stub = stub_json("localdep", "list");

    let disk_desc = "Package: demo\nVersion: 0.1.0\n";
    let unsaved_desc = "Package: demo\nVersion: 0.1.0\nImports: localdep\n";
    let disk_ns = "";
    let unsaved_ns = "importFrom(localdep, my_func)\n";
    let main_src = "if (my_func()) print(1)\n";

    for project in [&live, &materialized] {
        project
            .write_file("ry.toml", "typeshed = [\"stubs\"]\n")
            .unwrap();
        project.write_file("stubs/localdep.json", &stub).unwrap();
        project.write_file("R/main.R", main_src).unwrap();
    }
    live.write_file("DESCRIPTION", disk_desc).unwrap();
    live.write_file("NAMESPACE", disk_ns).unwrap();
    materialized
        .write_file("DESCRIPTION", unsaved_desc)
        .unwrap();
    materialized.write_file("NAMESPACE", unsaved_ns).unwrap();

    let (mut session, server) = spawn_session(&[live.root()], json!({}), None);
    let main_uri = file_uri(&live.path("R/main.R"));
    let desc_uri = file_uri(&live.path("DESCRIPTION"));
    let ns_uri = file_uri(&live.path("NAMESPACE"));
    sync_barrier(&mut session, &main_uri);

    let initial = open_published(&mut session, &main_uri, 1, main_src);
    assert_eq!(count_code(&initial, "RY001"), 0, "{initial}");

    // Open unsaved DESCRIPTION and NAMESPACE buffers (never written to disk).
    let mark = session.publication_mark();
    session.open(&desc_uri, 1, unsaved_desc).unwrap();
    session.open(&ns_uri, 1, unsaved_ns).unwrap();
    let after_ns = session
        .published_diagnostics_after(&main_uri, mark)
        .unwrap();
    let lsp_diags = harness::published_from_lsp(&after_ns, &live.path("R/main.R"), live.root());
    let cli_diags = cli_diagnostics(materialized.root(), ".", &[]);
    assert_eq!(count_code(&after_ns, "RY001"), 1, "{after_ns}");
    assert_eq!(
        lsp_diags, cli_diags,
        "unsaved DESCRIPTION/NAMESPACE overlay must match materialized CLI"
    );

    // Closing NAMESPACE without saving reverts to the empty on-disk file.
    let close_mark = session.publication_mark();
    session
        .notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": ns_uri}}),
        )
        .unwrap();
    let reverted = session
        .published_diagnostics_after(&main_uri, close_mark)
        .unwrap();
    assert_eq!(
        count_code(&reverted, "RY001"),
        0,
        "closing unsaved NAMESPACE must revert to disk: {reverted}"
    );

    join_session(session, server);
}

/// Opening a file in a package group created after the initial index must
/// resolve a populated workspace context immediately rather than checking
/// against an empty default context.
#[test]
fn newly_created_package_group_gets_populated_context() {
    let fixture = FixtureProject::empty().unwrap();
    let stub = stub_json("localdep", "list");
    fixture
        .write_file("ry.toml", "typeshed = [\"stubs\"]\n")
        .unwrap();
    fixture.write_file("stubs/localdep.json", &stub).unwrap();
    fixture.write_file("root.R", "x <- 1L\n").unwrap();

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let root_uri = file_uri(&fixture.path("root.R"));
    sync_barrier(&mut session, &root_uri);
    let _ = open_published(&mut session, &root_uri, 1, "x <- 1L\n");

    // Create a brand new package on disk AFTER the initial scan, without
    // sending any `didChangeWatchedFiles` notification.
    let pkg_src = "if (my_func()) print(1)\n";
    fixture
        .write_file(
            "pkgNew/DESCRIPTION",
            "Package: pkgNew\nVersion: 0.1.0\nImports: localdep\n",
        )
        .unwrap();
    fixture
        .write_file("pkgNew/NAMESPACE", "importFrom(localdep, my_func)\n")
        .unwrap();
    fixture.write_file("pkgNew/R/use.R", pkg_src).unwrap();

    let pkg_uri = file_uri(&fixture.path("pkgNew/R/use.R"));
    let published = open_published(&mut session, &pkg_uri, 1, pkg_src);
    assert_eq!(
        count_code(&published, "RY001"),
        1,
        "new package group must receive populated context immediately: {published}"
    );

    let lsp_diags =
        harness::published_from_lsp(&published, &fixture.path("pkgNew/R/use.R"), fixture.root());
    let cli_diags = cli_diagnostics(fixture.root(), ".", &[]);
    assert_eq!(lsp_diags, cli_diags);

    join_session(session, server);
}

/// `.Rbuildignore` is registered in dynamic file watchers, triggers a rescan
/// on change, and keeps LSP diagnostics equal to `ry check` as files enter
/// and leave the build-ignored set. The wildcard `*.json` watcher is removed
/// and replaced by explicit watchers for configured baseline/typeshed paths.
#[test]
fn rbuildignore_watcher_and_rescan_match_materialized_cli() {
    let fixture = FixtureProject::empty().unwrap();
    let stub = stub_json("localdep", "list");
    fixture
        .write_file("DESCRIPTION", "Package: demo\nVersion: 0.1.0\n")
        .unwrap();
    fixture
        .write_file(
            "ry.toml",
            "typeshed = [\"stubs\"]\nbaseline = \"baseline.json\"\n",
        )
        .unwrap();
    fixture.write_file("stubs/localdep.json", &stub).unwrap();
    fixture
        .write_file("baseline.json", "{\"version\": 1, \"entries\": []}\n")
        .unwrap();
    fixture
        .write_file("extra/defs.R", "rbi_hidden <- 1L\n")
        .unwrap();
    let main_src = "x <- rbi_hidden\n";
    fixture.write_file("main.R", main_src).unwrap();

    let (mut session, server) = spawn_session(&[fixture.root()], watching_capabilities(), None);
    let watchers = answer_watcher_registration(&mut session);
    assert!(
        watchers
            .iter()
            .any(|w| w["globPattern"] == "**/.Rbuildignore"),
        "expected **/.Rbuildignore watcher in {watchers:?}"
    );
    assert!(
        !watchers.iter().any(|w| {
            w["globPattern"]
                .as_str()
                .is_some_and(|p| p == "**/*.{rda,RData,rdata,json}")
        }),
        "wildcard *.json watcher must be removed: {watchers:?}"
    );
    assert!(
        watchers.iter().any(|w| {
            w["globPattern"]
                .as_str()
                .is_some_and(|p| p.ends_with("baseline.json"))
        }),
        "expected configured baseline watcher in {watchers:?}"
    );
    assert!(
        watchers.iter().any(|w| {
            w["globPattern"]
                .as_str()
                .is_some_and(|p| p.ends_with("stubs/**/*.json"))
        }),
        "expected configured typeshed watcher in {watchers:?}"
    );

    let main_uri = file_uri(&fixture.path("main.R"));
    fixture.write_file(".Rbuildignore", "").unwrap();
    let rbi_uri = file_uri(&fixture.path(".Rbuildignore"));
    sync_barrier(&mut session, &main_uri);

    let initial = open_published(&mut session, &main_uri, 1, main_src);
    assert_eq!(count_code(&initial, "RY010"), 0, "{initial}");
    assert_eq!(
        harness::published_from_lsp(&initial, &fixture.path("main.R"), fixture.root()),
        cli_diagnostics(fixture.root(), ".", &[])
    );

    // Ignore `extra/` via `.Rbuildignore` and notify the server.
    fixture.write_file(".Rbuildignore", "^extra$\n").unwrap();
    let mark = session.publication_mark();
    notify_changed(&mut session, &rbi_uri);
    let ignored = session
        .published_diagnostics_after(&main_uri, mark)
        .unwrap();
    assert_eq!(
        count_code(&ignored, "RY010"),
        1,
        ".Rbuildignore change must drop extra/defs.R: {ignored}"
    );
    assert_eq!(
        harness::published_from_lsp(&ignored, &fixture.path("main.R"), fixture.root()),
        cli_diagnostics(fixture.root(), ".", &[])
    );

    // Un-ignore `extra/` and verify convergence back to clean.
    fixture.write_file(".Rbuildignore", "").unwrap();
    let mark = session.publication_mark();
    notify_changed(&mut session, &rbi_uri);
    let restored = session
        .published_diagnostics_after(&main_uri, mark)
        .unwrap();
    assert_eq!(
        count_code(&restored, "RY010"),
        0,
        "clearing .Rbuildignore must restore extra/defs.R: {restored}"
    );
    assert_eq!(
        harness::published_from_lsp(&restored, &fixture.path("main.R"), fixture.root()),
        cli_diagnostics(fixture.root(), ".", &[])
    );

    join_session(session, server);
}

/// Arbitrary unrelated `.json` files must not trigger workspace rescans, while
/// a configured typeshed stub JSON still does.
#[test]
fn unrelated_json_does_not_rescan_but_configured_stub_json_does() {
    let fixture = FixtureProject::empty().unwrap();
    fixture
        .write_file("ry.toml", "typeshed = [\"stubs\"]\n")
        .unwrap();
    fixture
        .write_file("stubs/localdep.json", stub_json("localdep", "list"))
        .unwrap();
    fixture.write_file("package.json", "{}\n").unwrap();
    fixture
        .write_file("main.R", "library(localdep)\nmy_func()\n")
        .unwrap();

    let (mut session, server) = spawn_watching_session(&[fixture.root()]);
    let main_uri = file_uri(&fixture.path("main.R"));
    sync_barrier(&mut session, &main_uri);
    let _ = open_published(&mut session, &main_uri, 1, "library(localdep)\nmy_func()\n");

    ry_lsp::test_seam::arm(Seam::Scan);
    fixture
        .write_file("package.json", "{\"name\": \"x\"}\n")
        .unwrap();
    notify_changed(&mut session, &file_uri(&fixture.path("package.json")));
    assert!(
        !ry_lsp::test_seam::arrived_within(Seam::Scan, Duration::from_millis(400)),
        "unrelated package.json must not trigger a rescan"
    );

    fixture
        .write_file("stubs/localdep.json", stub_json("localdep", "integer"))
        .unwrap();
    notify_changed(
        &mut session,
        &file_uri(&fixture.path("stubs/localdep.json")),
    );
    ry_lsp::test_seam::wait_arrived(Seam::Scan);
    ry_lsp::test_seam::release(Seam::Scan);

    join_session(session, server);
}
