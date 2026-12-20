//! End-to-end tests for DESCRIPTION `Collate:` ordering and sibling script
//! project installed-library isolation (#1068).

use std::fs;
use std::path::Path;

use ry_testkit::ry;
use serde_json::Value;

use crate::support::{check, install_namespace};

fn write(root: &Path, files: &[(&str, &str)]) {
    for (rel, contents) in files {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }
}

fn install_versioned(library: &Path, name: &str, version: &str, exports: &[&str]) {
    let dir = library.join(name);
    fs::create_dir_all(&dir).unwrap();
    let ns: String = exports.iter().map(|e| format!("export({e})\n")).collect();
    fs::write(dir.join("NAMESPACE"), ns).unwrap();
    fs::write(
        dir.join("DESCRIPTION"),
        format!("Package: {name}\nVersion: {version}\n"),
    )
    .unwrap();
}

#[test]
fn collate_order_controls_shadowed_bindings_and_quoted_multiline_entries() {
    let run = |description: &str, defs_rel: &str| {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            &[
                ("DESCRIPTION", description),
                ("NAMESPACE", "export(run)\n"),
                (defs_rel, "helper <- function(x) paste0(x, \"!\")\n"),
                ("R/a_uses.R", "helper <- function(x) x + 1L\n"),
                ("R/use.R", "run <- function() helper(1L) + 1L\n"),
            ],
        );
        let out = check()
            .cwd(tmp.path())
            .args([".", "--output-format", "json"])
            .run();
        out.codes()
    };

    // Without Collate:, alphabetical order puts a_uses.R before z_defs.R, so
    // the character-returning definition in z_defs.R wins and RY040 fires.
    let without_collate = run("Package: demo\nVersion: 0.1.0\n", "R/z_defs.R");
    assert!(
        without_collate.contains(&"RY040".to_string()),
        "expected RY040 without Collate:, got {without_collate:?}"
    );

    // With Collate: putting z_defs.R before a_uses.R, the numeric-returning
    // definition in a_uses.R wins and RY040 clears.
    let with_collate = run(
        "Package: demo\nVersion: 0.1.0\nCollate:\n    'z defs.R'\n    a_uses.R\n    use.R\n",
        "R/z defs.R",
    );
    assert!(
        !with_collate.contains(&"RY040".to_string()),
        "expected no RY040 with Collate:, got {with_collate:?}"
    );

    // OS-specific Collate overrides fallback Collate:.
    let os_field = if cfg!(windows) {
        "Collate.windows"
    } else {
        "Collate.unix"
    };
    let with_os_collate = run(
        &format!(
            "Package: demo\nVersion: 0.1.0\nCollate: a_uses.R z_defs.R use.R\n{os_field}: z_defs.R a_uses.R use.R\n"
        ),
        "R/z_defs.R",
    );
    assert!(
        !with_os_collate.contains(&"RY040".to_string()),
        "expected no RY040 with {os_field}:, got {with_os_collate:?}"
    );
}

#[test]
fn dump_facts_workspace_hash_tracks_collate_changes() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "DESCRIPTION",
                "Package: demo\nVersion: 0.1.0\nCollate: a.R z.R\n",
            ),
            ("R/a.R", "f <- function() 1L\n"),
            ("R/z.R", "f <- function() \"x\"\n"),
        ],
    );
    let dump = || {
        let out = ry!()
            .cwd(tmp.path())
            .args(["dump-facts", "R/a.R", "R/z.R"])
            .run();
        assert!(out.success(), "{out:?}");
        let value: Value = serde_json::from_str(&out.stdout()).unwrap();
        value["contexts"][0]["inputs"]["workspace_hash"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let first = dump();
    fs::write(
        tmp.path().join("DESCRIPTION"),
        "Package: demo\nVersion: 0.1.0\nCollate: z.R a.R\n",
    )
    .unwrap();
    let second = dump();
    assert_ne!(
        first, second,
        "changing Collate: must change workspace_hash"
    );
}

#[test]
fn sibling_script_projects_isolate_exports_and_stub_drift_when_checked_together() {
    let tmp = tempfile::tempdir().unwrap();
    let audited_vctrs = ry_typeshed::audited_version("vctrs").unwrap();
    let major: u64 = audited_vctrs.split('.').next().unwrap().parse().unwrap();
    let drifted_vctrs = format!("{}.0.0", major + 1);

    // proj_a uses renv/library with sharedpkg 1.0.0 (exports only_a) and
    // audited vctrs (no drift -> RY070 and RY090 both fire).
    let proj_a = tmp.path().join("proj_a");
    let lib_a = proj_a.join("renv/library/R-4.5/x86_64-pc-linux-gnu");
    install_versioned(&lib_a, "sharedpkg", "1.0.0", &["only_a"]);
    install_versioned(&lib_a, "onlyinapkg", "0.1.0", &["exclusive_a"]);
    install_versioned(&lib_a, "vctrs", audited_vctrs, &["vec_size"]);
    write(
        &proj_a,
        &[
            (
                "drift.R",
                "library(vctrs)\nn <- vec_size(1:3)\nn()\nvec_size(1:3, bogus = 1)\n",
            ),
            (
                "exports.R",
                "box::use(sharedpkg[only_a, only_b])\nonly_a()\nonly_b()\n",
            ),
            ("pkgs.R", "library(sharedpkg)\nlibrary(onlyinapkg)\n"),
        ],
    );

    // proj_b uses rv/library with sharedpkg 2.0.0 (exports only_b), no
    // onlyinapkg, and major-drifted vctrs (RY070 suppressed, RY090 stays).
    let proj_b = tmp.path().join("proj_b");
    let lib_b = proj_b.join("rv/library/4.5/x86_64-pc-linux-gnu");
    install_versioned(&lib_b, "sharedpkg", "2.0.0", &["only_b"]);
    install_versioned(&lib_b, "vctrs", &drifted_vctrs, &["vec_size"]);
    write(
        &proj_b,
        &[
            ("rproject.toml", "[project]\nname = \"b\"\n"),
            (
                "drift.R",
                "library(vctrs)\nn <- vec_size(1:3)\nn()\nvec_size(1:3, bogus = 1)\n",
            ),
            (
                "exports.R",
                "box::use(sharedpkg[only_a, only_b])\nonly_a()\nonly_b()\n",
            ),
            ("pkgs.R", "library(sharedpkg)\n"),
        ],
    );

    // proj_c uses .uvr/library with neither sharedpkg nor onlyinapkg.
    let proj_c = tmp.path().join("proj_c");
    let lib_c = proj_c.join(".uvr/library");
    install_namespace(&lib_c, "otheruvrpkg", "uvr_only");
    write(
        &proj_c,
        &[
            ("uvr.toml", "[project]\nname = \"c\"\n"),
            ("exports.R", "box::use(otheruvrpkg[uvr_only])\nuvr_only()\n"),
        ],
    );

    let per_file = |args: &[&str]| -> (std::collections::BTreeMap<String, Vec<String>>, String) {
        let out = check()
            .cwd(tmp.path())
            .env_remove("RY_NO_INSTALLED_LIBRARIES")
            .args(args)
            .args(["--explain-files", "--output-format", "json"])
            .run();
        let mut by_file: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for diag in out.json().as_array().unwrap() {
            let path = diag["path"].as_str().unwrap().replace('\\', "/");
            let entry = format!(
                "{}:{}",
                diag["code"].as_str().unwrap(),
                diag["message"].as_str().unwrap()
            );
            by_file.entry(path).or_default().push(entry);
        }
        for entries in by_file.values_mut() {
            entries.sort();
        }
        (by_file, out.stderr())
    };

    let (sep_a, _) = per_file(&["proj_a"]);
    let (sep_b, _) = per_file(&["proj_b"]);
    let (sep_c, _) = per_file(&["proj_c"]);
    let (together, stderr) = per_file(&["proj_a", "proj_b", "proj_c"]);

    for key in ["proj_a/drift.R", "proj_a/exports.R", "proj_a/pkgs.R"] {
        assert_eq!(together.get(key), sep_a.get(key), "{key}");
    }
    for key in ["proj_b/drift.R", "proj_b/exports.R", "proj_b/pkgs.R"] {
        assert_eq!(together.get(key), sep_b.get(key), "{key}");
    }
    assert_eq!(
        together.get("proj_c/exports.R"),
        sep_c.get("proj_c/exports.R")
    );

    let a_drift = &together["proj_a/drift.R"];
    assert!(
        a_drift.iter().any(|d| d.starts_with("RY070:")),
        "{a_drift:?}"
    );
    assert!(
        a_drift.iter().any(|d| d.starts_with("RY090:")),
        "{a_drift:?}"
    );

    let b_drift = &together["proj_b/drift.R"];
    assert!(
        !b_drift.iter().any(|d| d.starts_with("RY070:")),
        "proj_b drifted vctrs should suppress RY070: {b_drift:?}"
    );
    assert!(
        b_drift.iter().any(|d| d.starts_with("RY090:")),
        "{b_drift:?}"
    );

    assert!(
        stderr.contains("ry: package sharedpkg 1.0.0"),
        "expected sharedpkg 1.0.0 in stderr: {stderr}"
    );
    assert!(
        stderr.contains("ry: package sharedpkg 2.0.0"),
        "expected sharedpkg 2.0.0 in stderr: {stderr}"
    );
    assert!(
        stderr.contains("ry: package onlyinapkg 0.1.0"),
        "expected onlyinapkg 0.1.0 in stderr: {stderr}"
    );
}

#[test]
fn bare_cli_filename_finds_local_renv_library() {
    let tmp = tempfile::tempdir().unwrap();
    let proj = tmp.path().join("proj");
    let lib = proj.join("renv/library/R-4.5/x86_64-pc-linux-gnu");
    install_versioned(&lib, "localpkg", "1.2.3", &["local_fn"]);
    write(&proj, &[("analysis.R", "library(localpkg)\nlocal_fn()\n")]);

    let run = |arg: &str| {
        let out = check()
            .cwd(&proj)
            .env_remove("RY_NO_INSTALLED_LIBRARIES")
            .args([arg, "--explain-files", "--output-format", "json"])
            .run();
        assert!(out.success(), "{arg}: {out:?}");
        out.stderr()
    };

    let bare_stderr = run("analysis.R");
    let dot_stderr = run("./analysis.R");
    assert!(
        bare_stderr.contains("ry: package localpkg 1.2.3"),
        "expected bare analysis.R to find local renv library: {bare_stderr}"
    );
    assert!(
        dot_stderr.contains("ry: package localpkg 1.2.3"),
        "expected ./analysis.R to find local renv library: {dot_stderr}"
    );
}
