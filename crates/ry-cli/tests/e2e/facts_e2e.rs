use std::fs;

use ry_testkit::{CliOutput, ry};
use serde_json::{Value, json};

fn invoke(directory: &std::path::Path, command: &str, args: &[&str]) -> CliOutput {
    ry!().cwd(directory).arg(command).args(args).run()
}

fn facts(directory: &std::path::Path, args: &[&str]) -> Value {
    let output = invoke(directory, "dump-facts", args);
    assert!(output.success(), "{output:?}");
    output.json()
}

fn binding<'a>(scope: &'a Value, name: &str) -> &'a Value {
    scope["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap()
}

#[test]
fn scope_exit_and_first_assignment_are_not_reference_facts() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("scope.R"),
        "x <- 1L\ny <- x\nx <- \"later\"\nf <- function(x) x\n",
    )
    .unwrap();
    let output = facts(dir.path(), &["scope.R"]);
    assert_eq!(output["schema_version"], 1);
    assert_eq!(output["snapshot_kind"], "scope_exit");
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let top = scopes.iter().find(|scope| scope["kind"] == "top").unwrap();
    let x = binding(top, "x");
    assert_eq!(x["type"]["mode"], "character");
    assert_eq!(x["declaration"]["kind"], "first_assignment");
    assert_eq!(x["declaration"]["span"]["bytes"], json!([0, 1]));
    assert_eq!(x["declaration"]["defines_final_value"], "not_established");
    assert_eq!(binding(top, "y")["type"]["mode"], "integer");
    let inner = scopes.iter().find(|scope| scope["name"] == "f").unwrap();
    assert_eq!(binding(inner, "x")["kind"], "param");
    assert_ne!(
        binding(inner, "x")["declaration"]["span"],
        x["declaration"]["span"]
    );
    for scope in scopes {
        assert_eq!(scope["snapshot_kind"], "scope_exit");
        for entry in scope["bindings"].as_array().unwrap() {
            assert_eq!(entry["snapshot_kind"], "scope_exit");
            assert!(entry.get("type_at_reference").is_none());
        }
    }
    let rejected = invoke(dir.path(), "dump-facts", &["scope.R", "--position", "2:6"]);
    assert!(!rejected.success());
    let old = invoke(dir.path(), "dump-types", &["scope.R", "--position", "2:6"]);
    assert!(old.success());
    let old = old.json();
    assert!(old.get("schema_version").is_none());
    assert_eq!(
        binding(&old["files"][0]["scopes"][0], "x")["type"],
        "character<len=1>"
    );
}

#[test]
fn classed_union_retains_union_level_facts() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("union.R"),
        "f <- function(flag) { x <- structure(if (flag) 1L else \"a\", class = \"tagged\"); x }\n",
    )
    .unwrap();
    let output = facts(dir.path(), &["union.R"]);
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let inner = scopes.iter().find(|scope| scope["name"] == "f").unwrap();
    let ty = &binding(inner, "x")["type"];
    assert_eq!(ty["mode"], "union");
    assert_eq!(ty["class"]["names"], json!(["tagged"]));
    assert_eq!(ty["members"]["kind"], "known");
    assert_eq!(ty["members"]["types"].as_array().unwrap().len(), 2);
}

#[test]
fn primitive_ops_fallback_does_not_export_a_known_empty_class() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("ops.R"),
        "a <- Sys.Date() + 1\nb <- structure(1, class = \"foo\") * 2\nx <- readRDS(\"x.rds\")\nz <- x + 1\nn <- 1 + 2\n",
    )
    .unwrap();
    let output = facts(dir.path(), &["ops.R"]);
    let top = &output["files"][0]["scopes"][0];
    let class = |name| &binding(top, name)["type"]["class"];
    // `+.Date` decides `a`'s class, which the checker does not model.
    assert_eq!(class("a")["kind"], "unknown");
    assert_eq!(class("b")["kind"], "known");
    assert_eq!(class("b")["names"], json!(["foo"]));
    assert_eq!(class("z")["kind"], "unknown");
    assert_eq!(class("n")["kind"], "known");
    assert_eq!(class("n")["names"], json!([]));
}

#[test]
fn byte_spans_round_trip_unicode_tabs_and_multiline_functions() {
    let dir = tempfile::tempdir().unwrap();
    let source = "é <- 1L\r\nf <- function(λ) {\r\n\t結果 <- λ\r\n\t結果\r\n}\r\n`空 白` <- 1L\r\n";
    fs::write(dir.path().join("unicode.R"), source).unwrap();
    let output = facts(dir.path(), &["unicode.R"]);
    assert_eq!(output["coordinates"]["bytes"], "zero_based_half_open");
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    for scope in scopes {
        let range = scope["span"]["bytes"].as_array().unwrap();
        let slice =
            &source[range[0].as_u64().unwrap() as usize..range[1].as_u64().unwrap() as usize];
        if scope["kind"] == "function" {
            assert!(slice.starts_with("function(λ)"));
            assert!(slice.ends_with('}'));
        }
        for entry in scope["bindings"].as_array().unwrap() {
            if let Some(range) = entry["declaration"]["span"]["bytes"].as_array() {
                let actual = &source
                    [range[0].as_u64().unwrap() as usize..range[1].as_u64().unwrap() as usize];
                let name = entry["name"].as_str().unwrap();
                assert_eq!(actual, if name == "空 白" { "`空 白`" } else { name });
            }
        }
    }
    let inner = scopes.iter().find(|scope| scope["name"] == "f").unwrap();
    assert_eq!(
        binding(inner, "結果")["declaration"]["span"]["start"],
        json!([3, 2])
    );
    assert_eq!(
        binding(inner, "結果")["declaration"]["span"]["end"],
        json!([3, 4])
    );
    assert_eq!(binding(inner, "é")["kind"], "unclassified");
}

#[test]
fn aliases_and_unknown_search_paths_are_explicit() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("alias.R"),
        "f <- base::identity\nlibrary(package_which_does_not_exist_ry_facts)\nx <- unavailable_value_ry_facts\n",
    )
    .unwrap();
    let output = facts(dir.path(), &["alias.R"]);
    let scope = &output["files"][0]["scopes"][0];
    assert_eq!(scope["search_path_unknown"], true);
    assert_eq!(scope["data_mask_unknown"], false);
    assert_eq!(
        binding(scope, "f")["origin"]["callee_alias"]["target"],
        "base::identity"
    );
    assert_eq!(binding(scope, "x")["type"]["mode"], "opaque");
    assert_eq!(binding(scope, "x")["type"]["columns"]["kind"], "unknown");
}

#[test]
fn bounded_discovery_is_not_reported_as_complete() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ry.toml"), "[index]\nmax-file-bytes = 9\n").unwrap();
    fs::write(dir.path().join("a.R"), "a <- 1L\n").unwrap();
    fs::write(dir.path().join("b.R"), "b <- 2L # oversized\n").unwrap();
    let output = facts(dir.path(), &["."]);
    assert_eq!(output["discovery"]["complete"], false);
    assert_eq!(output["files"].as_array().unwrap().len(), 1);
    assert_eq!(
        output["discovery"]["truncations"][0]["oversized_files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn parse_failures_cannot_silently_omit_requested_facts() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("bad.R"), "function(\n").unwrap();
    let output = invoke(dir.path(), "dump-facts", &["bad.R"]);
    assert!(!output.success());
    assert!(output.stdout().is_empty());
}

#[test]
fn file_count_caps_reject_unstable_discovery_subsets() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ry.toml"), "[index]\nmax-files = 1\n").unwrap();
    fs::write(dir.path().join("a.R"), "a <- 1L\n").unwrap();
    fs::write(dir.path().join("b.R"), "b <- 2L\n").unwrap();
    let output = invoke(dir.path(), "dump-facts", &["."]);
    assert!(!output.success());
    assert!(output.stdout().is_empty());
    assert!(output.stderr().contains("max-files"));
}

#[test]
fn captured_data_masks_keep_uncertainty_in_nested_scopes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("mask.R"),
        "f <- function(df) with(df, { g <- function() column; g() })\n",
    )
    .unwrap();
    let output = facts(dir.path(), &["mask.R"]);
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let outer = scopes.iter().find(|scope| scope["name"] == "f").unwrap();
    let masked = scopes.iter().find(|scope| scope["name"] == "g").unwrap();
    assert_eq!(outer["data_mask_unknown"], false);
    assert_eq!(masked["data_mask_unknown"], true);
    assert_eq!(masked["snapshot_kind"], "scope_exit");
    assert_eq!(binding(masked, "df")["kind"], "unclassified");
}

#[test]
fn relative_package_input_records_import_origin() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("R")).unwrap();
    fs::write(
        dir.path().join("DESCRIPTION"),
        "Package: factsfixture\nVersion: 1.0\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("NAMESPACE"),
        "importFrom(facts_dependency, imported_function)\n",
    )
    .unwrap();
    fs::write(dir.path().join("R/main.R"), "x <- imported_function()\n").unwrap();
    let output = facts(dir.path(), &["R/main.R"]);
    assert_eq!(
        output["files"][0]["imports"]["imported_function"],
        "facts_dependency"
    );
    // Workspace imports are resolver metadata, not captured lexical bindings.
    assert!(
        output["files"][0]["scopes"][0]["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["name"] != "imported_function")
    );
    let legacy = invoke(dir.path(), "dump-types", &["R/main.R"]);
    assert!(legacy.success(), "{}", legacy.stderr());
}

#[cfg(unix)]
#[test]
fn duplicate_canonical_file_ids_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("source.R"), "x <- 1L\n").unwrap();
    std::os::unix::fs::symlink(dir.path().join("source.R"), dir.path().join("alias.R")).unwrap();
    let output = invoke(dir.path(), "dump-facts", &["source.R", "alias.R"]);
    assert!(!output.success());
    assert!(output.stdout().is_empty());
    assert!(output.stderr().contains("same physical file"));
}

#[test]
fn unnamed_list_elements_export_schema_keys_without_named_field_claims() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("list.R"), "x <- list(1L, label = \"a\")\n").unwrap();
    let output = facts(dir.path(), &["list.R"]);
    let columns = &binding(&output["files"][0]["scopes"][0], "x")["type"]["columns"];
    assert_eq!(columns["kind"], "complete");
    assert_eq!(columns["entries"][0]["key"], "[[1]]");
    assert_eq!(columns["entries"][1]["key"], "label");
    assert!(columns["entries"][0].get("name").is_none());
}

/// The witnesses from #861, #863, and #864, checked against GNU R 4.6.1.
#[test]
fn loop_elements_list_writes_and_dots_lists_export_r_lengths_and_modes() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("shapes.R"),
        "\
factor_loop <- function() { g <- factor(c(\"a\", \"b\")); for (v in g) NULL; v }
date_loop <- function() { g <- Sys.Date(); for (v in g) NULL; v }
unknown_loop <- function(g) { for (v in g) NULL; v }
dynamic_factor_loop <- function(k) { g <- structure(c(1, 2), class = k, levels = c(\"a\", \"b\")); for (v in g) NULL; v }
grow <- function() { l <- list(); for (i in 1:3) l[[i]] <- i; l }
drop2 <- function() { l <- list(1, 2, 3, 4); l[[2]] <- NULL; l }
drop1 <- function() { l <- list(1, 2); l[2] <- NULL; l }
keep <- function() { x <- 1:3; x[2] <- 1L; x }
dots <- function(...) { rest <- list(...); rest }
lead <- function(a, ...) { rest <- list(a, ...); rest }
",
    )
    .unwrap();
    let output = facts(dir.path(), &["shapes.R"]);
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let ty = |scope: &str, name: &str| {
        let scope = scopes.iter().find(|entry| entry["name"] == scope).unwrap();
        binding(scope, name)["type"].clone()
    };

    // `factor()` has no known length, so the loop may run zero times and
    // `v` may still be unbound after it (#860); it must not claim integer.
    let v = ty("factor_loop", "v");
    assert_eq!(v["mode"], "opaque", "{v}");
    let v = ty("date_loop", "v");
    assert_eq!(v["mode"], "double", "{v}");
    assert_eq!(v["length"], json!({"kind": "known", "value": 1}), "{v}");
    let v = ty("unknown_loop", "v");
    assert_eq!(v["mode"], "opaque", "{v}");
    let v = ty("dynamic_factor_loop", "v");
    assert_eq!(v["mode"], "opaque", "{v}");

    assert_eq!(ty("grow", "l")["length"], json!({"kind": "unknown"}));
    assert_eq!(
        ty("drop2", "l")["length"],
        json!({"kind": "at_least", "value": 3})
    );
    assert_eq!(ty("drop1", "l")["length"], json!({"kind": "unknown"}));
    assert_eq!(
        ty("keep", "x")["length"],
        json!({"kind": "known", "value": 3})
    );

    assert_eq!(ty("dots", "rest")["length"], json!({"kind": "unknown"}));
    assert_eq!(ty("lead", "rest")["length"], json!({"kind": "nonempty"}));
}

#[test]
fn dynamic_assignments_do_not_invent_imported_or_captured_provenance() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("R")).unwrap();
    fs::write(
        dir.path().join("DESCRIPTION"),
        "Package: factsfixture\nVersion: 1.0\n",
    )
    .unwrap();
    fs::write(dir.path().join("NAMESPACE"), "importFrom(stats, median)\n").unwrap();
    fs::write(
        dir.path().join("R/main.R"),
        concat!(
            "assign(\"median\", 1L)\ny <- median\n",
            "x <- \"outer\"\nf <- function() { assign(\"x\", 1L); x }\n",
        ),
    )
    .unwrap();
    let output = facts(dir.path(), &["R/main.R"]);
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let top = scopes.iter().find(|scope| scope["kind"] == "top").unwrap();
    let nested = scopes.iter().find(|scope| scope["name"] == "f").unwrap();
    assert_eq!(output["files"][0]["imports"]["median"], "stats");
    for entry in [binding(top, "median"), binding(nested, "x")] {
        assert_eq!(entry["type"]["mode"], "integer");
        assert_eq!(entry["kind"], "unclassified");
        assert_eq!(entry["declaration"]["kind"], "unavailable");
        assert!(entry["declaration"]["span"].is_null());
        assert!(entry["origin"].get("imported_from").is_none());
    }
    let y = binding(top, "y");
    assert_eq!(y["type"]["mode"], "integer");
    assert_eq!(y["origin"]["callee_alias"]["target"], "median");
    assert_eq!(y["origin"]["callee_alias"]["resolution"], "not_established");
}

/// #867: writes to the current frame inside `eval(quote())`, `evalq()`,
/// `assign(envir = environment())`, `rm()`, and `on.exit()`. GNU R 4.6.1
/// returns `"a"` from `f`, `e`, and `g`, removes `x` in `h`, and leaves it
/// character when `k` exits. A write into another environment stays out.
#[test]
fn visible_frame_writes_reach_the_scope_exit_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("frame.R"),
        "\
f <- function() { x <- 1L; eval(quote(x <- \"a\")); x }
e <- function() { x <- 1L; evalq(x <- \"a\"); x }
g <- function() { x <- 1L; assign(\"x\", \"a\", envir = environment()); x }
g2 <- function() { x <- 1L; assign(envir = environment(), x = \"x\", value = \"a\", inherits = FALSE); x }
h <- function() { x <- 1L; rm(x); 1 }
h2 <- function() { x <- 1L; rm(x, inherits = FALSE); 1 }
k <- function() { x <- 1L; on.exit(x <- \"a\"); x }
other <- function() { x <- 1L; eval(quote(x <- \"a\"), new.env()); x }
",
    )
    .unwrap();
    let output = facts(dir.path(), &["frame.R"]);
    let scopes = output["files"][0]["scopes"].as_array().unwrap();
    let x_mode = |name: &str| {
        let scope = scopes.iter().find(|scope| scope["name"] == name).unwrap();
        binding(scope, "x")["type"]["mode"].clone()
    };
    for name in ["f", "e", "h", "h2", "k"] {
        assert_eq!(x_mode(name), "opaque", "{name}");
    }
    assert_eq!(x_mode("g"), "character");
    assert_eq!(x_mode("g2"), "character");
    assert_eq!(x_mode("other"), "integer");
}

#[cfg(unix)]
#[test]
fn unreadable_directory_fails_dump_facts_instead_of_claiming_complete() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ok.R"), "x <- 1L\n").unwrap();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden.R"), "y <- 2L\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    if fs::read_dir(&locked).is_ok() {
        let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o755));
        return;
    }

    // Unreadable subdirectory inside the walk root.
    let sub_out = invoke(dir.path(), "dump-facts", &["."]);
    // Unreadable root directory itself.
    let root_out = invoke(dir.path(), "dump-facts", &["locked"]);

    // Restore permissions before assertions so tempdir cleanup always succeeds.
    let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o755));

    for (label, out) in [("subdir", sub_out), ("root", root_out)] {
        assert!(
            !out.success(),
            "{label}: dump-facts must fail on unreadable directory: {out:?}"
        );
        assert!(
            out.stdout().trim().is_empty(),
            "{label}: dump-facts must not emit partial JSON on read error: {out:?}"
        );
        assert!(
            out.stderr().contains("locked"),
            "{label}: stderr should name unreadable directory: {out:?}"
        );
    }
}
