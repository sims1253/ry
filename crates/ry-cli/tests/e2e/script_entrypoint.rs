//! CLI end-to-end tests for opt-in script-entrypoint mode (#586).

use crate::support::{check, write};
use serde_json::Value;

fn check_json(dir: &std::path::Path, args: &[&str]) -> Vec<Value> {
    let output = check()
        .arg("--output-format")
        .arg("json")
        .args(args.iter().map(|arg| dir.join(arg)))
        .run();
    let stdout = output.stdout();
    let stderr = output.stderr();
    assert!(
        matches!(output.code(), Some(0 | 1)),
        "unexpected exit code {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.code()
    );
    serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("invalid json output: {err}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

fn codes_for(diags: &[Value], suffix: &str) -> Vec<String> {
    diags
        .iter()
        .filter(|d| {
            d["path"]
                .as_str()
                .is_some_and(|p| p.replace('\\', "/").ends_with(suffix))
        })
        .map(|d| d["code"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn pooled_default_unchanged_and_entrypoint_opt_in_isolates_scripts() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("a.R", b"x <- \"oops\"\n"),
            ("unused.R", b"neighbor_var <- 1L\n"),
            ("entry.R", b"source(\"a.R\")\nx + 1L\nneighbor_var\n"),
        ],
    );

    // Default (pooled) keeps existing behavior: no RY010 for neighbor_var and no RY040 for x.
    let pooled = check_json(tmp.path(), &["."]);
    assert!(codes_for(&pooled, "entry.R").is_empty(), "{pooled:#?}");

    // Opt-in entrypoint mode propagates x's character type (RY040) and isolates neighbor_var (RY010).
    write(
        tmp.path(),
        &[("ry.toml", b"script-mode = \"entrypoint\"\n")],
    );
    let entrypoint = check_json(tmp.path(), &["."]);
    let entry_codes = codes_for(&entrypoint, "entry.R");
    assert!(
        entry_codes.contains(&"RY040".to_string()),
        "{entrypoint:#?}"
    );
    assert!(
        entry_codes.contains(&"RY010".to_string()),
        "{entrypoint:#?}"
    );
}

#[test]
fn script_working_dir_and_chdir_work_via_cli() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            (
                "ry.toml",
                b"script-mode = \"entrypoint\"\nscript-working-dir = \"work\"\n",
            ),
            ("work/sub/loader.R", b"source(\"nested.R\")\n"),
            ("work/sub/nested.R", b"x <- 1L\n"),
            ("work/nested.R", b"x <- \"from_work_root\"\n"),
            (
                "scripts/entry_chdir.R",
                b"base::source(\"sub/loader.R\", chdir = TRUE)\nx + 1L\n",
            ),
            (
                "scripts/entry_no_chdir.R",
                b"source(\"sub/loader.R\", local = FALSE)\nx + 1L\n",
            ),
        ],
    );

    let diags = check_json(tmp.path(), &["scripts"]);
    assert!(
        !codes_for(&diags, "entry_chdir.R").contains(&"RY040".to_string()),
        "chdir = TRUE must resolve sub/nested.R (integer x), got: {diags:#?}"
    );
    assert!(
        codes_for(&diags, "entry_no_chdir.R").contains(&"RY040".to_string()),
        "chdir = FALSE must resolve work/nested.R (character x), got: {diags:#?}"
    );
}

#[test]
fn package_groups_remain_pooled_when_script_mode_is_entrypoint() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("ry.toml", b"script-mode = \"entrypoint\"\n"),
            ("DESCRIPTION", b"Package: demo\nVersion: 0.1.0\n"),
            ("R/a.R", b"pkg_var <- 1L\n"),
            ("R/b.R", b"use_pkg <- function() pkg_var\n"),
        ],
    );

    let diags = check_json(tmp.path(), &["."]);
    assert!(
        diags.is_empty(),
        "package namespace pooling must remain unchanged: {diags:#?}"
    );
}

#[test]
fn dump_facts_context_id_tracks_disk_only_sourced_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    write(
        tmp.path(),
        &[
            ("ry.toml", b"script-mode = \"entrypoint\"\n"),
            ("disk_helper.R", b"x <- 1L\n"),
            ("entry.R", b"source(\"disk_helper.R\")\nx + 1L\n"),
        ],
    );

    let first_out = ry_testkit::ry!()
        .arg("dump-facts")
        .arg(tmp.path().join("entry.R"))
        .env("RY_NO_INSTALLED_LIBRARIES", "1")
        .run();
    assert!(
        first_out.success(),
        "dump-facts failed:\nstdout:\n{}\nstderr:\n{}",
        first_out.stdout(),
        first_out.stderr()
    );
    let first: Value = serde_json::from_str(&first_out.stdout()).unwrap();
    let first_id = first["contexts"][0]["id"].as_str().unwrap().to_string();
    assert!(
        first["contexts"][0]["inputs"]["script_sources"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "expected script_sources in entrypoint context: {first:#?}"
    );

    write(tmp.path(), &[("disk_helper.R", b"x <- \"changed\"\n")]);
    let second_out = ry_testkit::ry!()
        .arg("dump-facts")
        .arg(tmp.path().join("entry.R"))
        .env("RY_NO_INSTALLED_LIBRARIES", "1")
        .run();
    assert!(
        second_out.success(),
        "dump-facts failed:\nstdout:\n{}\nstderr:\n{}",
        second_out.stdout(),
        second_out.stderr()
    );
    let second: Value = serde_json::from_str(&second_out.stdout()).unwrap();
    let second_id = second["contexts"][0]["id"].as_str().unwrap().to_string();
    assert_ne!(
        first_id, second_id,
        "editing disk-only sourced helper must change dump-facts context_id"
    );
}
