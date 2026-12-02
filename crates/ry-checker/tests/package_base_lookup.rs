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
    let mut parser = RParser::new().unwrap();
    let parsed: Vec<_> = files
        .iter()
        .map(|(name, source)| {
            let path = root.join(subdir).join(name);
            std::fs::write(&path, source).unwrap();
            (
                path.to_string_lossy().into_owned(),
                parser.parse(path.to_str().unwrap(), source).unwrap(),
            )
        })
        .collect();
    let context = ry_workspace::resolve_workspace_context(
        root,
        &Config::default(),
        parsed.iter().map(|(_, file)| file).collect(),
        &Default::default(),
    )
    .unwrap();
    let mut project = Project::new();
    for (path, file) in parsed {
        project.add_file(path, file);
    }
    project.set_loaded(context.attached_packages);
    project.set_bare_loaded(context.bare_bindings);
    project.set_external_bindings(context.external_bindings);
    project.set_package_facts(context.package_facts);
    project.set_imported_from(context.imported_bindings);
    project.set_external_s3_methods(context.s3_methods);
    project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .map(|diagnostic| diagnostic.code.to_string())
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
