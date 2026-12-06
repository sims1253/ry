//! Package `R/` code finds base before the search path; a whole-package
//! `import()`, or R's default one when NAMESPACE is missing, keeps the
//! conservative guard.
use ry_checker::Project;
use ry_config::Config;
use ry_core::RParser;

fn check_package(namespace: Option<&str>, files: &[(&str, &str)]) -> Vec<String> {
    check_package_depending(&[], namespace, files)
}

fn check_package_depending(
    depends: &[&str],
    namespace: Option<&str>,
    files: &[(&str, &str)],
) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("R")).unwrap();
    let depends: String = depends
        .iter()
        .map(|package| format!(", {package}"))
        .collect();
    std::fs::write(
        dir.path().join("DESCRIPTION"),
        format!("Package: fixture\nVersion: 0.0.0\nDepends: R (>= 4.1){depends}\n"),
    )
    .unwrap();
    if let Some(namespace) = namespace {
        std::fs::write(dir.path().join("NAMESPACE"), namespace).unwrap();
    }
    check_files(dir.path(), "R", files)
}

/// A standalone script, checked like the CLI does: the workspace attaches
/// every `library()` in the file before the checker runs.
fn check_script(source: &str) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    check_files(dir.path(), "", &[("script.R", source)])
}

fn check_files(root: &std::path::Path, subdir: &str, files: &[(&str, &str)]) -> Vec<String> {
    check_files_with(root, subdir, &Config::default(), &Default::default(), files)
}

fn check_files_with(
    root: &std::path::Path,
    subdir: &str,
    config: &Config,
    user_stubs: &std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
    files: &[(&str, &str)],
) -> Vec<String> {
    check_files_with_paths(root, subdir, config, user_stubs, files)
        .into_iter()
        .map(|(_, code)| code)
        .collect()
}

fn check_files_with_paths(
    root: &std::path::Path,
    subdir: &str,
    config: &Config,
    user_stubs: &std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
    files: &[(&str, &str)],
) -> Vec<(String, String)> {
    let mut parser = RParser::new().unwrap();
    let parsed: Vec<_> = files
        .iter()
        .map(|(name, source)| {
            let path = root.join(subdir).join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, source).unwrap();
            (
                path.to_string_lossy().into_owned(),
                parser.parse(path.to_str().unwrap(), source).unwrap(),
            )
        })
        .collect();
    let context = ry_workspace::resolve_workspace_context(
        root,
        config,
        parsed.iter().map(|(_, file)| file).collect(),
        user_stubs,
    )
    .unwrap();
    let mut project = Project::new();
    for (path, file) in parsed {
        project.add_file(path, file);
    }
    project.set_user_stubs(std::sync::Arc::new(user_stubs.clone()));
    project.set_loaded(context.attached_packages);
    project.set_bare_loaded(context.bare_bindings);
    project.set_external_bindings(context.external_bindings);
    project.set_package_facts(context.package_facts);
    project.set_imported_from(context.imported_bindings);
    project.set_external_s3_methods(context.s3_methods);
    project
        .check()
        .into_iter()
        .flat_map(|(path, diagnostics)| {
            diagnostics
                .into_iter()
                .map(move |diagnostic| (path.clone(), diagnostic.code.to_string()))
        })
        .collect()
}

const LOCATE: &str = "locate <- function(x) if (is.null(x)) NULL else \"path\"\n";

#[test]
fn package_local_null_return_reaches_switch() {
    let consume = "consume <- function(x = NULL) {\n  where <- locate(x)\n  switch(where, path = \"ok\")\n}\n";
    let codes = check_package(
        Some("export(consume)\nimportFrom(glue, glue)\n"),
        &[("locate.R", LOCATE), ("consume.R", consume)],
    );
    assert_eq!(codes, ["RY001"]);
    let codes = check_package(
        Some(""),
        &[("f.R", "f <- function() switch(NULL, a = 1)\n")],
    );
    assert_eq!(codes, ["RY001"]);
}

#[test]
fn guarded_or_masked_switch_stays_silent() {
    let guarded = "consume <- function(x = NULL) {\n  where <- locate(x)\n  if (is.null(where)) return(NULL)\n  switch(where, path = \"ok\")\n}\n";
    let codes = check_package(Some(""), &[("locate.R", LOCATE), ("consume.R", guarded)]);
    assert!(codes.is_empty(), "{codes:?}");
    // A package-local definition masks base.
    let local = "switch <- function(EXPR, ...) NULL\nf <- function() switch(NULL, a = 1)\n";
    let codes = check_package(Some(""), &[("f.R", local)]);
    assert!(!codes.contains(&"RY001".to_string()), "{codes:?}");
    // A whole-package import may supply `switch` first.
    let codes = check_package(
        Some("import(notInstalledFixturePkg)\n"),
        &[("f.R", "f <- function() switch(NULL, a = 1)\n")],
    );
    assert!(!codes.contains(&"RY001".to_string()), "{codes:?}");
    // Without a NAMESPACE, R imports every Imports/Depends package.
    let codes = check_package(None, &[("f.R", "f <- function() switch(NULL, a = 1)\n")]);
    assert!(!codes.contains(&"RY001".to_string()), "{codes:?}");
}

#[test]
fn unproven_local_block_closures_read_later_bindings() {
    // From spatstat (issue #690): a whole-package import may mask `local`,
    // so its block is inferred as an ordinary call argument. Closures in it
    // still read the helpers it binds later; an unbound name still fires.
    let scaled = "scaled_total <- local({\n  scaled_total <- function(xs) sum(vapply(xs, get_x, numeric(1))) * SCALE\n  get_x <- function(z) z[[\"x\"]]\n  SCALE <- 2\n  scaled_total\n})\n";
    let namespace = Some("export(scaled_total)\nimport(stats)\n");
    let codes = check_package(namespace, &[("scaled.R", scaled)]);
    assert!(codes.is_empty(), "{codes:?}");
    let unbound = scaled.replace("* SCALE", "* not_bound");
    let codes = check_package(namespace, &[("scaled.R", &unbound)]);
    assert_eq!(codes, ["RY010"]);
}

#[test]
fn search_path_package_masks_base_only_when_imported() {
    // Issue #933: package code with a whole-package import finds
    // lubridate's `date()` (a Date) before base's (a character timestamp).
    let uses_date = "f <- function(t) date(t) + 1\n";
    let codes = check_package(Some("import(lubridate)\n"), &[("f.R", uses_date)]);
    assert!(codes.is_empty(), "{codes:?}");
    // Without one, R looks up base before the search path, so a Depends
    // package does not mask base's `date()`.
    let base_date = "f <- function() date() + 1\n";
    let codes = check_package_depending(&["lubridate"], Some("export(f)\n"), &[("f.R", base_date)]);
    assert_eq!(codes, ["RY040"]);
    // An import with exclusions does not mask base, nor does an `importFrom`
    // of a standard package lose to a whole import.
    let codes = check_package(
        Some("import(lubridate, except = date)\n"),
        &[("f.R", base_date)],
    );
    assert_eq!(codes, ["RY040"]);
    let codes = check_package(
        Some("import(Matrix)\nimportFrom(utils, head)\n"),
        &[("f.R", "f <- function() head(letters) + 1\n")],
    );
    assert_eq!(codes, ["RY040"]);
    // Importing another package whole does not let a Depends one mask base.
    let codes = check_package_depending(
        &["lubridate"],
        Some("import(stats)\n"),
        &[("f.R", base_date)],
    );
    assert_eq!(codes, ["RY040"]);
}

#[test]
fn eager_code_sees_only_attachments_that_already_ran() {
    // R calls base `date()` before `library(lubridate)` runs (#933).
    let codes = check_script("d <- date() + 1\nlibrary(lubridate)\n");
    assert_eq!(codes, ["RY040"]);
    let codes = check_script("library(lubridate)\nd <- date(Sys.time()) + 1\n");
    assert!(codes.is_empty(), "{codes:?}");
    // A function body runs when called, after the whole file attached.
    let codes = check_script("f <- function() date(Sys.time()) + 1\nlibrary(lubridate)\n");
    assert!(codes.is_empty(), "{codes:?}");
    // A package attached only inside a function, or before the file runs,
    // has no search-path position ry can see; base stays first.
    let codes = check_script("g <- function() library(lubridate)\nd <- date() + 1\n");
    assert_eq!(codes, ["RY040"]);
    // A dead branch never attaches.
    let codes = check_script("if (FALSE) library(lubridate)\nd <- date() + 1\n");
    assert_eq!(codes, ["RY040"]);
}

#[test]
fn helper_returns_keep_base_ahead_of_depends_packages() {
    // The return-type pass has no per-file search path. It must not let a
    // Depends package mask base in package code, which the call site reads.
    let codes = check_package_depending(
        &["lubridate"],
        Some("export(g)\n"),
        &[
            ("f.R", "f <- function() date()\n"),
            ("g.R", "g <- function() f() + 1\n"),
        ],
    );
    assert_eq!(codes, ["RY040"]);
}

#[test]
fn namespace_import_except_applies_per_name_and_handles_empty_except() {
    // Issue #963 item 1: excluding `ymd` still imports lubridate's `date()`
    // ahead of base.
    let uses_date = "f <- function(t) date(t) + 1\n";
    let codes = check_package(
        Some("import(lubridate, except = ymd)\n"),
        &[("f.R", uses_date)],
    );
    assert!(codes.is_empty(), "{codes:?}");

    // Provably empty `except` arguments are equivalent to a whole import.
    for empty_except in ["NULL", "character(0)", "character()", "c()"] {
        let codes = check_package(
            Some(&format!("import(lubridate, except = {empty_except})\n")),
            &[("f.R", uses_date)],
        );
        assert!(codes.is_empty(), "{empty_except}: {codes:?}");
    }

    // Negative controls: excluding `date` (directly or in `c(...)`) or using a
    // dynamic `except` keeps base's `date()` ahead of lubridate.
    let base_date = "f <- function() date() + 1\n";
    for namespace in [
        "import(lubridate, except = date)\n",
        "import(lubridate, except = c(ymd, \"date\"))\n",
        "import(lubridate, except = get_excluded())\n",
    ] {
        let codes = check_package(Some(namespace), &[("f.R", base_date)]);
        assert_eq!(codes, ["RY040"], "{namespace}: {codes:?}");
    }

    // Excluded name from a namespace-only import does not fall through to the
    // below-base search path over a valid `Depends` provider, and stays
    // unbound when no other provider supplies it.
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"character","length":"1"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_b.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"double","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();

    let pkg_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("R")).unwrap();
    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\nDepends: R (>= 4.1), pkg_b\n",
    )
    .unwrap();
    std::fs::write(
        pkg_dir.path().join("NAMESPACE"),
        "import(pkg_a, except = shared_fn)\n",
    )
    .unwrap();
    let codes = check_files_with(
        pkg_dir.path(),
        "R",
        &Config::default(),
        &user_stubs,
        &[("f.R", "f <- function() shared_fn() + 1\n")],
    );
    assert!(codes.is_empty(), "Depends provider must win: {codes:?}");

    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\n",
    )
    .unwrap();
    let codes = check_files_with(
        pkg_dir.path(),
        "R",
        &Config::default(),
        &user_stubs,
        &[("f.R", "f <- function() shared_fn\n")],
    );
    assert_eq!(codes, ["RY010"], "excluded name stays unbound: {codes:?}");
}

#[test]
fn reattaching_pre_attached_package_does_not_promote_it() {
    // Issue #963 item 2: calling `library(pkg_a)` on an already-attached
    // package is a no-op in R, so `pkg_b` attached earlier in the file keeps
    // masking `pkg_a`.
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"character","length":"1"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_b.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"double","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();
    let script = "library(pkg_b)\nlibrary(pkg_a)\nx <- shared_fn() + 1\n";

    // Negative control: when `pkg_a` is NOT pre-attached, `library(pkg_a)`
    // attaches it last so `pkg_a::shared_fn` (character) masks `pkg_b`.
    let dir = tempfile::tempdir().unwrap();
    let codes = check_files_with(
        dir.path(),
        "",
        &Config::default(),
        &user_stubs,
        &[("script.R", script)],
    );
    assert_eq!(codes, ["RY040"]);

    // 1. Pre-attached via `ry.toml` `packages`.
    let config = Config {
        packages: vec!["pkg_a".to_string()],
        ..Default::default()
    };
    let codes = check_files_with(
        dir.path(),
        "",
        &config,
        &user_stubs,
        &[("script.R", script)],
    );
    assert!(codes.is_empty(), "ry.toml packages: {codes:?}");

    // A top-level repeat `library(pkg_a)` must also not outrank a package
    // attached inside a function body.
    let codes = check_files_with(
        dir.path(),
        "",
        &config,
        &user_stubs,
        &[(
            "fn_attach.R",
            "library(pkg_a)\nf <- function() {\n  library(pkg_b)\n  shared_fn() + 1\n}\n",
        )],
    );
    assert!(codes.is_empty(), "repeat call vs fn attachment: {codes:?}");

    // 2. Pre-attached via DESCRIPTION `Depends`.
    let pkg_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("R")).unwrap();
    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\nDepends: R (>= 4.1), pkg_a\n",
    )
    .unwrap();
    let codes = check_files_with(
        pkg_dir.path(),
        "tests",
        &Config::default(),
        &user_stubs,
        &[("test.R", script)],
    );
    assert!(codes.is_empty(), "DESCRIPTION Depends: {codes:?}");

    // 3. Pre-attached via a testthat helper file (top-level only).
    let test_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(test_dir.path().join("tests/testthat")).unwrap();
    std::fs::write(
        test_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\n",
    )
    .unwrap();
    std::fs::write(
        test_dir.path().join("tests/testthat/helper-setup.R"),
        "library(pkg_a)\n",
    )
    .unwrap();
    let codes = check_files_with(
        test_dir.path(),
        "tests/testthat",
        &Config::default(),
        &user_stubs,
        &[("test-order.R", script)],
    );
    assert!(codes.is_empty(), "testthat helper: {codes:?}");

    // An uncalled helper function or conditional branch does not pre-attach
    // `pkg_a`, so the test's `library(pkg_a)` genuinely attaches it last and
    // masks `pkg_b`.
    for helper in [
        "load_pkg <- function() library(pkg_a)\n",
        "if (FALSE) library(pkg_a)\n",
    ] {
        std::fs::write(
            test_dir.path().join("tests/testthat/helper-setup.R"),
            helper,
        )
        .unwrap();
        let codes = check_files_with(
            test_dir.path(),
            "tests/testthat",
            &Config::default(),
            &user_stubs,
            &[("test-order.R", script)],
        );
        assert_eq!(codes, ["RY040"], "{helper}: {codes:?}");
    }
}

#[test]
fn return_type_pass_uses_definition_file_search_path() {
    // Issue #963 item 3: a script helper in a file with `library(lubridate)`
    // returns lubridate's Date, while another file without `library(lubridate)`
    // keeps base's character return for its own helper.
    let dir = tempfile::tempdir().unwrap();
    let diags = check_files_with_paths(
        dir.path(),
        "",
        &Config::default(),
        &Default::default(),
        &[
            (
                "a.R",
                "library(lubridate)\nf <- function(t) date(t)\nx <- f(Sys.time()) + 1\n",
            ),
            ("b.R", "g <- function() date()\ny <- g() + 1\n"),
        ],
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(diags[0].0.ends_with("b.R"), "{diags:?}");
    assert_eq!(diags[0].1, "RY040");

    // Package helper with `import(lubridate, except = ymd)` returns Date;
    // excluding `date` keeps base's character return.
    let codes = check_package(
        Some("import(lubridate, except = ymd)\n"),
        &[
            ("f.R", "f <- function(t) date(t)\n"),
            ("g.R", "g <- function(t) f(t) + 1\n"),
        ],
    );
    assert!(codes.is_empty(), "{codes:?}");

    let codes = check_package(
        Some("import(lubridate, except = date)\n"),
        &[
            ("f.R", "f <- function() date()\n"),
            ("g.R", "g <- function() f() + 1\n"),
        ],
    );
    assert_eq!(codes, ["RY040"]);

    // A package attached only in a test file must not leak into pass-2 return
    // inference for an `R/` helper over its `Depends` provider.
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"character","length":"1"}}}}"#,
    )
    .unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_b.json"),
        r#"{"version":"test","functions":{"shared_fn":{"params":[],"return":{"mode":"double","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();
    let pkg_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("R")).unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("tests/testthat")).unwrap();
    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\nDepends: R (>= 4.1), pkg_b\n",
    )
    .unwrap();
    std::fs::write(pkg_dir.path().join("NAMESPACE"), "export(g)\n").unwrap();
    let codes = check_files_with(
        pkg_dir.path(),
        "",
        &Config::default(),
        &user_stubs,
        &[
            ("R/f.R", "f <- function() shared_fn()\n"),
            ("R/g.R", "g <- function() f() + 1\n"),
            ("tests/testthat/test-a.R", "library(pkg_a)\n"),
        ],
    );
    assert!(
        codes.is_empty(),
        "test-only attachment must not leak into R/ return pass: {codes:?}"
    );
}

#[test]
fn pre_attached_package_keeps_masking_base_in_scripts_and_tests() {
    // A package attached before a script/test starts (`ry.toml`, DESCRIPTION
    // `Depends`, or a testthat helper) sits ahead of `package:base` in R even
    // when the file redundantly re-calls `library(pkg_a)` (and even before
    // that repeat call runs).
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"date":{"params":[],"return":{"mode":"double","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();

    // 1. `ry.toml` `packages` with a repeat `library(pkg_a)` both before and
    // after the call, plus a pass-2 helper returning `date()`.
    let dir = tempfile::tempdir().unwrap();
    let config = Config {
        packages: vec!["pkg_a".to_string()],
        ..Default::default()
    };
    let script = "before <- date() + 1\nlibrary(pkg_a)\nafter <- date() + 1\nh <- function() date()\nfrom_helper <- h() + 1\n";
    let codes = check_files_with(
        dir.path(),
        "",
        &config,
        &user_stubs,
        &[("script.R", script)],
    );
    assert!(
        codes.is_empty(),
        "ry.toml pre-attached masks base: {codes:?}"
    );

    // 2. Testthat helper pre-attaching `pkg_a` via `suppressPackageStartupMessages`.
    let test_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(test_dir.path().join("tests/testthat")).unwrap();
    std::fs::write(
        test_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\n",
    )
    .unwrap();
    std::fs::write(
        test_dir.path().join("tests/testthat/helper-setup.R"),
        "suppressPackageStartupMessages(library(pkg_a))\n",
    )
    .unwrap();
    let codes = check_files_with(
        test_dir.path(),
        "tests/testthat",
        &Config::default(),
        &user_stubs,
        &[("test-date.R", "library(pkg_a)\nx <- date() + 1\n")],
    );
    assert!(
        codes.is_empty(),
        "helper pre-attached masks base: {codes:?}"
    );
}

#[test]
fn uncalled_function_attachment_does_not_mask_base_in_other_functions() {
    // An uncalled function's `library(pkg_a)` must not mask base inside a
    // sibling function, whereas a `library(pkg_a)` executed in the same
    // function body does mask base for subsequent statements in that body.
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"nchar":{"params":["x"],"return":{"mode":"character","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let codes = check_files_with(
        dir.path(),
        "",
        &Config::default(),
        &user_stubs,
        &[(
            "sibling.R",
            "load_pkg <- function() library(pkg_a)\nf <- function() nchar(\"a\") + 1\nx <- f()\n",
        )],
    );
    assert!(
        codes.is_empty(),
        "uncalled sibling attachment must not mask base: {codes:?}"
    );

    let codes = check_files_with(
        dir.path(),
        "",
        &Config::default(),
        &user_stubs,
        &[(
            "same_fn.R",
            "f <- function() {\n  library(pkg_a)\n  nchar(\"a\") + 1\n}\n",
        )],
    );
    assert_eq!(codes, ["RY040"]);
}

#[test]
fn return_type_pass_respects_definition_file_import_from() {
    // Pass-2 return inference must install the definition file's explicit
    // `importFrom` alongside `namespace_imports` so `importFrom(base, nzchar)`
    // beats a whole-package `import(pkg_a)` that also exports `nzchar`.
    let stubs_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        stubs_dir.path().join("pkg_a.json"),
        r#"{"version":"test","functions":{"nzchar":{"params":["x"],"return":{"mode":"character","length":"1"}}}}"#,
    )
    .unwrap();
    let user_stubs = ry_typeshed::load_stub_dir(stubs_dir.path()).unwrap();
    let pkg_dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(pkg_dir.path().join("R")).unwrap();
    std::fs::write(
        pkg_dir.path().join("DESCRIPTION"),
        "Package: fixture\nVersion: 0.0.0\n",
    )
    .unwrap();
    std::fs::write(
        pkg_dir.path().join("NAMESPACE"),
        "import(pkg_a)\nimportFrom(base, nzchar)\nexport(g)\n",
    )
    .unwrap();
    let codes = check_files_with(
        pkg_dir.path(),
        "R",
        &Config::default(),
        &user_stubs,
        &[
            ("f.R", "f <- function() nzchar(\"a\")\n"),
            ("g.R", "g <- function() f() + 1\n"),
        ],
    );
    assert!(
        codes.is_empty(),
        "pass-2 must keep importFrom(base, nzchar) over import(pkg_a): {codes:?}"
    );
}

#[test]
fn typed_purrr_maps_honor_namespace_imports_and_local_masks() {
    for namespace in [
        "importFrom(purrr, map_lgl)\n",
        "import(purrr)\n",
        "importFrom(purrr, map_lgl)\nimportFrom(base, list)\n",
    ] {
        let codes = check_package(
            Some(namespace),
            &[("map.R", "f <- function(x) map_lgl(x, function(y) NULL)\n")],
        );
        assert_eq!(
            codes.iter().filter(|code| *code == "RY080").count(),
            1,
            "{namespace}: {codes:?}"
        );
        for source in [
            "f <- function(x) map_lgl(x, ~ NULL)",
            "f <- function() map_lgl(list(list()), list('owners', 1, 'me'))",
        ] {
            let codes = check_package(Some(namespace), &[("map.R", source)]);
            assert_eq!(
                codes.iter().filter(|code| *code == "RY080").count(),
                1,
                "{namespace}: {source}: {codes:?}"
            );
        }
        for source in [
            "f <- function() map_lgl(list(list()), list('owners', 1, 'me'), .default = FALSE)",
            "f <- function(x, map_lgl) map_lgl(x, function(y) NULL)",
            "f <- function(x) { map_lgl <- function(...) TRUE; map_lgl(x, function(y) NULL) }",
            "map_lgl <- function(...) TRUE; f <- function(x) map_lgl(x, function(y) NULL)",
        ] {
            let codes = check_package(Some(namespace), &[("map.R", source)]);
            assert!(
                !codes.iter().any(|code| code == "RY080"),
                "{namespace}: {source}: {codes:?}"
            );
        }
    }
}
