//! LSP integration tests for DESCRIPTION `Collate:` ordering and sibling
//! script project installed-library isolation (#1068).

use crate::harness::{
    cli_diagnostics, file_uri, has_ry040, join_session, spawn_session, sync_barrier,
};
use ry_testkit::FixtureProject;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

fn codes(publish: &[Value]) -> Vec<&str> {
    publish
        .iter()
        .filter_map(|diagnostic| diagnostic.get("code")?.as_str())
        .collect()
}

fn install_versioned(library: &Path, name: &str, version: &str, exports: &[&str]) {
    let dir = library.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let ns: String = exports.iter().map(|e| format!("export({e})\n")).collect();
    std::fs::write(dir.join("NAMESPACE"), ns).unwrap();
    std::fs::write(
        dir.join("DESCRIPTION"),
        format!("Package: {name}\nVersion: {version}\n"),
    )
    .unwrap();
}

#[test]
fn lsp_honors_description_collate_order_and_refreshes_on_description_change() {
    let fixture = FixtureProject::empty().unwrap();
    let defs = "helper <- function(x) paste0(x, \"!\")\n";
    let uses = "helper <- function(x) x + 1L\n";
    let caller = "run <- function() helper(1L) + 1L\n";
    fixture
        .write_file(
            "DESCRIPTION",
            "Package: demo\nVersion: 0.1.0\nCollate: z_defs.R a_uses.R use.R\n",
        )
        .unwrap();
    fixture.write_file("NAMESPACE", "export(run)\n").unwrap();
    fixture.write_file("R/z_defs.R", defs).unwrap();
    fixture.write_file("R/a_uses.R", uses).unwrap();
    fixture.write_file("R/use.R", caller).unwrap();

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let use_uri = file_uri(&fixture.path("R/use.R"));
    sync_barrier(&mut session, &use_uri);

    let mark = session.publication_mark();
    session.open(&use_uri, 1, caller).unwrap();
    let with_collate = session.published_diagnostics_after(&use_uri, mark).unwrap();
    assert!(
        !has_ry040(&with_collate),
        "expected no RY040 when Collate puts z_defs.R before a_uses.R, got: {with_collate:?}"
    );

    // Flip Collate order in DESCRIPTION and send a watched-file event; LSP
    // must rescan and re-publish RY040 on R/use.R.
    let mark = session.publication_mark();
    fixture
        .write_file(
            "DESCRIPTION",
            "Package: demo\nVersion: 0.1.0\nCollate: a_uses.R z_defs.R use.R\n",
        )
        .unwrap();
    session
        .notify(
            "workspace/didChangeWatchedFiles",
            json!({
                "changes": [{
                    "uri": file_uri(&fixture.path("DESCRIPTION")),
                    "type": 2
                }]
            }),
        )
        .unwrap();
    let reversed = session.published_diagnostics_after(&use_uri, mark).unwrap();
    assert!(
        has_ry040(&reversed),
        "expected RY040 after reversing Collate order, got: {reversed:?}"
    );

    join_session(session, server);
}

#[test]
fn lsp_isolates_sibling_script_project_libraries_and_drift() {
    if std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_some_and(|v| !v.is_empty() && v != "0") {
        return;
    }
    let fixture = FixtureProject::empty().unwrap();
    let audited_vctrs = ry_typeshed::audited_version("vctrs").unwrap();
    let major: u64 = audited_vctrs.split('.').next().unwrap().parse().unwrap();
    let drifted_vctrs = format!("{}.0.0", major + 1);

    let lib_a = fixture.path("proj_a/renv/library/R-4.5/x86_64-pc-linux-gnu");
    install_versioned(&lib_a, "sharedpkg", "1.0.0", &["only_a"]);
    install_versioned(&lib_a, "vctrs", audited_vctrs, &["vec_size"]);

    let lib_b = fixture.path("proj_b/rv/library/4.5/x86_64-pc-linux-gnu");
    fixture
        .write_file("proj_b/rproject.toml", "[project]\nname = \"b\"\n")
        .unwrap();
    install_versioned(&lib_b, "sharedpkg", "2.0.0", &["only_b"]);
    install_versioned(&lib_b, "vctrs", &drifted_vctrs, &["vec_size"]);

    let script = concat!(
        "library(vctrs)\n",
        "n <- vec_size(1:3)\n",
        "n()\n",
        "vec_size(1:3, bogus = 1)\n",
    );
    fixture.write_file("proj_a/a.R", script).unwrap();
    fixture.write_file("proj_b/b.R", script).unwrap();

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let uri_a = file_uri(&fixture.path("proj_a/a.R"));
    let uri_b = file_uri(&fixture.path("proj_b/b.R"));
    sync_barrier(&mut session, &uri_b);

    let mark = session.publication_mark();
    session.open(&uri_a, 1, script).unwrap();
    session.open(&uri_b, 1, script).unwrap();
    let burst = session
        .quiesce_diagnostics(&uri_b, mark, Duration::from_millis(500))
        .unwrap();

    let diags_a = burst.get(&uri_a).cloned().unwrap_or_default();
    assert!(
        codes(&diags_a).contains(&"RY070"),
        "proj_a uses audited vctrs so RY070 must fire: {diags_a:?}"
    );
    assert!(
        codes(&diags_a).contains(&"RY090"),
        "proj_a must report RY090: {diags_a:?}"
    );

    let diags_b = burst.get(&uri_b).cloned().unwrap_or_default();
    assert!(
        !codes(&diags_b).contains(&"RY070"),
        "proj_b uses drifted vctrs so RY070 must be suppressed: {diags_b:?}"
    );
    assert!(
        codes(&diags_b).contains(&"RY090"),
        "proj_b must still report RY090: {diags_b:?}"
    );

    join_session(session, server);
}

#[test]
fn lsp_matches_cli_package_order_without_collate() {
    let fixture = FixtureProject::empty().unwrap();
    let non_r_def = "helper <- function(x) x + 1L\n";
    let r_def = "helper <- function(x) paste0(x, \"!\")\n";
    let caller = "run <- function() helper(1L) + 1L\n";
    fixture
        .write_file("DESCRIPTION", "Package: demo\nVersion: 0.1.0\n")
        .unwrap();
    fixture.write_file("NAMESPACE", "export(run)\n").unwrap();
    // Non-`R/` path sorts before `R/` by full path string, so naive ordering
    // lets `R/z_defs.R` override `A/defs.R` and emit RY040. Package ordering
    // places `R/` files before non-`R/` files even without `Collate:`, so
    // `A/defs.R` wins and RY040 stays silent in both CLI and LSP.
    fixture.write_file("A/defs.R", non_r_def).unwrap();
    fixture.write_file("R/z_defs.R", r_def).unwrap();
    fixture.write_file("R/use.R", caller).unwrap();

    let cli = cli_diagnostics(fixture.root(), ".", &[]);
    let cli_has_ry040 = cli
        .iter()
        .any(|diag| diag.code == "RY040" && diag.path.replace('\\', "/").ends_with("R/use.R"));
    assert!(
        !cli_has_ry040,
        "expected CLI to place R/ before non-R/ without Collate:, got: {cli:?}"
    );

    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);
    let use_uri = file_uri(&fixture.path("R/use.R"));
    sync_barrier(&mut session, &use_uri);

    let mark = session.publication_mark();
    session.open(&use_uri, 1, caller).unwrap();
    let published = session.published_diagnostics_after(&use_uri, mark).unwrap();
    assert_eq!(
        has_ry040(&published),
        cli_has_ry040,
        "expected LSP to match CLI package ordering without Collate:, got: {published:?}"
    );

    join_session(session, server);
}
