//! Multi-file project tests. Verifies that functions and S3 methods
//! defined in one file are visible when checking another file in the
//! same project.

use ry_checker::Project;
use ry_core::RParser;
use std::sync::Arc;

fn parse(path: &str, src: &str) -> ry_core::SourceFile {
    let mut p = RParser::new().unwrap();
    p.parse(path, src).unwrap()
}

#[test]
fn qualified_project_calls_follow_package_identity_across_metadata_edits() {
    let dir = tempfile::tempdir().unwrap();
    let sources = [
        ("R/definitions.R", "helper <- function(x) { x; 'project' }"),
        (
            "R/consumer.R",
            "ownpkg::helper(1L) + 1L\nexternal::helper(1L) + 1L\nforward <- function() ownpkg::helper(1L)\nforward() + 1L\nownpkg::test_helper() + 1L",
        ),
        (
            "tests/testthat/helper-local.R",
            "test_helper <- function() 'test only'",
        ),
    ];
    for (path, source) in &sources {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let files: Vec<_> = sources
        .iter()
        .map(|(path, source)| {
            let path = dir.path().join(path).to_string_lossy().into_owned();
            (path.clone(), parse(&path, source))
        })
        .collect();
    let context = |package| {
        std::fs::write(
            dir.path().join("DESCRIPTION"),
            format!("Package: {package}\n"),
        )
        .unwrap();
        ry_workspace::resolve_workspace_context(
            dir.path(),
            &ry_config::Config::default(),
            files.iter().map(|(_, file)| file).collect(),
            &Default::default(),
        )
        .unwrap()
    };
    let project = |workspace| {
        let mut project = Project::new();
        ry_checker::frontend::set_workspace_context(&mut project, workspace);
        for (path, file) in &files {
            project.add_file(path.clone(), file.clone());
        }
        project
    };
    let mut warm = project(context("ownpkg"));
    let initial = warm.check_incremental();
    let errors: Vec<_> = initial
        .iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .filter(|d| d.code == "RY040")
        .map(|d| d.span.line)
        .collect();
    assert_eq!(errors, vec![0, 3], "{initial:?}");
    ry_checker::frontend::set_workspace_context(&mut warm, context("renamed"));
    let edited = warm.check_incremental();
    let cold = project(context("renamed")).check();
    assert_eq!(
        edited, cold,
        "a package rename must retract qualified project evidence"
    );
    assert!(
        edited
            .iter()
            .flat_map(|(_, d)| d)
            .all(|d| d.code != "RY040"),
        "{edited:?}"
    );
}

#[test]
fn cross_file_function_visibility() {
    // utils.R defines a function, analysis.R calls it. Without
    // project mode, the call would emit RY010 because the per-file
    // checker does not know about `double_it`.
    let mut project = Project::new();
    project.add_file(
        "utils.R".to_string(),
        parse("utils.R", "double_it <- function(x = 1L) { x * 2 }\n"),
    );
    project.add_file(
        "analysis.R".to_string(),
        parse("analysis.R", "result <- double_it(5)\n"),
    );
    let diags = project.check();
    let analysis_diags: Vec<_> = diags
        .into_iter()
        .filter(|(p, _)| p == "analysis.R")
        .flat_map(|(_, d)| d)
        .collect();
    assert!(
        analysis_diags.iter().all(|d| d.code != "RY010"),
        "double_it should be visible across files, got: {:?}",
        analysis_diags
    );
}

#[test]
fn cross_file_function_return_type_propagates() {
    // If utils.R defines a function returning character, calling it
    // from analysis.R and using the result arithmetically should
    // trigger RY040. This proves that the cross-file return-type
    // refinement from pass 2 reaches the per-file diagnostics in
    // pass 3.
    let mut project = Project::new();
    project.add_file(
        "utils.R".to_string(),
        parse("utils.R", "make_string <- function() { \"hello\" }\n"),
    );
    project.add_file(
        "analysis.R".to_string(),
        parse("analysis.R", "y <- make_string() + 1L\n"),
    );
    let diags = project.check();
    let all: Vec<_> = diags.into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        all.iter().any(|d| d.code == "RY040"),
        "expected RY040 from cross-file character-returning fn + int, got: {:?}",
        all
    );
}

#[test]
fn return_chains_cross_files_in_either_name_order() {
    for descending in [false, true] {
        let name = |index: usize| {
            let index = if descending { 13 - index } else { index };
            format!("f{index:02}")
        };
        let mut project = Project::new();
        let mut uses = String::new();
        for index in 1..=12 {
            let body = if index == 12 {
                "\"x\"".to_string()
            } else {
                format!("{}()", name(index + 1))
            };
            let path = format!("{}.R", name(index));
            let source = format!("{} <- function() {body}\n", name(index));
            project.add_file(path.clone(), parse(&path, &source));
            uses.push_str(&format!(
                "r{index:02} <- function() {}() + 1\n",
                name(index)
            ));
        }
        project.add_file("uses.R".into(), parse("uses.R", &uses));
        let flagged = project
            .check()
            .into_iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .filter(|diagnostic| diagnostic.code == "RY040")
            .count();
        assert_eq!(flagged, 12, "descending names: {descending}");
    }
}

#[test]
fn recursive_returns_keep_their_base_case_across_files() {
    let mut project = callback_project(&[
        (
            "g.R",
            "g <- function(n) {\n  if (n == 0L) return(\"done\")\n  h(n - 1L)\n}",
        ),
        ("h.R", "h <- function(n) g(n)"),
        ("use.R", "h(2L) + 1L"),
    ]);
    let diagnostics: Vec<_> = project.check().into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        diagnostics.iter().any(|d| d.code == "RY040"),
        "{diagnostics:?}"
    );
}

#[test]
fn cross_file_fixpoint_rebinding_overrides_null_narrowing() {
    // `make_writer` is opaque in the first fixpoint iteration, then its
    // function return type is refined. The branch assignment must still
    // replace the NULL-derived narrowing in either iteration.
    let mut project = Project::new();
    project.add_file(
        "writer.R".to_string(),
        parse(
            "writer.R",
            "make_writer <- function() { local({ function(value) value }) }\n",
        ),
    );
    project.add_file(
        "use.R".to_string(),
        parse(
            "use.R",
            "use_writer <- function(writer = NULL) {\n\
             if (is.null(writer)) writer <- make_writer()\n\
             writer(1L)\n\
             }\n\
             use_writer()\n",
        ),
    );
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().all(|diagnostic| diagnostic.code != "RY070"),
        "an opaque cross-file rebinding must override NULL narrowing: {all:?}"
    );
}

#[test]
fn incremental_edit_rechecks_cross_file_dependents() {
    let mut project = Project::new();
    project.add_file(
        "utils.R".to_string(),
        parse("utils.R", "make_value <- function() { \"hello\" }\n"),
    );
    project.add_file(
        "analysis.R".to_string(),
        parse("analysis.R", "result <- make_value() + 1L\n"),
    );

    let before = project.check_incremental();
    let before_analysis = before
        .iter()
        .find(|(path, _)| path == "analysis.R")
        .unwrap();
    assert!(
        before_analysis
            .1
            .iter()
            .any(|diagnostic| diagnostic.code == "RY040"),
        "character return should make analysis.R invalid: {before_analysis:?}"
    );

    project.update_file(
        "utils.R".to_string(),
        Arc::new(parse("utils.R", "make_value <- function() { 1L }\n")),
    );
    let after = project.check_incremental();
    let after_analysis = after.iter().find(|(path, _)| path == "analysis.R").unwrap();
    assert!(
        after_analysis
            .1
            .iter()
            .all(|diagnostic| diagnostic.code != "RY040"),
        "integer return should update analysis.R diagnostics: {after_analysis:?}"
    );
}

/// Issue #706: a `.onLoad` in a later-collated file fills top-level
/// `NULL` placeholders through `<<-`. Function bodies run after it, so
/// their reads see unknown types; removing the writer re-emits the reader.
#[test]
fn superassignment_from_another_file_reaches_function_bodies() {
    let api = "helper <- NULL\nstate <- NULL\nrun <- function(x) {\n  if (state) helper(x)\n}\n";
    let mut project = Project::new();
    project.add_file("R/api.R".to_string(), parse("R/api.R", api));
    project.add_file(
        "R/zzz.R".to_string(),
        parse(
            "R/zzz.R",
            ".onLoad <- function(libname, pkgname) {\n  helper <<- function(x) x * 2\n  state <<- TRUE\n}\n",
        ),
    );
    let api_codes = |diagnostics: Vec<(String, Vec<ry_checker::Diagnostic>)>| {
        diagnostics
            .into_iter()
            .filter(|(path, _)| path == "R/api.R")
            .flat_map(|(_, diagnostics)| diagnostics)
            .map(|diagnostic| diagnostic.code)
            .collect::<Vec<_>>()
    };
    let before = api_codes(project.check_incremental());
    assert!(before.is_empty(), "{before:?}");

    project.update_file(
        "R/zzz.R".to_string(),
        Arc::new(parse(
            "R/zzz.R",
            ".onLoad <- function(libname, pkgname) NULL\n",
        )),
    );
    let after = api_codes(project.check_incremental());
    assert!(
        after.contains(&"RY001") && after.contains(&"RY070"),
        "{after:?}"
    );
}

#[test]
fn cross_file_s3_method_dispatches() {
    // methods.R defines print.foo; usage.R creates a "foo"-classed
    // value and calls print on it. The S3 method table is shared
    // across files, so dispatch finds the method and RY050 stays
    // silent.
    let mut project = Project::new();
    project.add_file(
        "methods.R".to_string(),
        parse(
            "methods.R",
            "print.foo <- function(x, ...) { invisible(x) }\n",
        ),
    );
    project.add_file(
        "usage.R".to_string(),
        parse(
            "usage.R",
            "x <- structure(list(), class = \"foo\")\nprint(x)\n",
        ),
    );
    let diags = project.check();
    let all: Vec<_> = diags.into_iter().flat_map(|(_, d)| d).collect();
    assert!(
        all.iter().all(|d| d.code != "RY050"),
        "print.foo from methods.R should dispatch on usage.R's x, got: {:?}",
        all
    );
}

#[test]
fn cross_file_user_generic_dispatches_to_project_methods() {
    // The usage file sorts and collects before the generic and its methods.
    let mut project = Project::new();
    project.add_file(
        "a_usage.R".to_string(),
        parse(
            "a_usage.R",
            "circle <- structure(list(), class = \"circle\")\n\
             square <- structure(list(), class = c(\"square\", \"rect\"))\n\
             triangle <- structure(list(), class = \"triangle\")\n\
             lbl(circle) + 1\n\
             lbl(square) + 1\n\
             lbl(triangle)\n\
             f <- function(value) lbl(value) + 1\n\
             area(triangle) + 1\n",
        ),
    );
    project.add_file(
        "z_generic.R".to_string(),
        parse(
            "z_generic.R",
            "lbl <- function(x, ...) UseMethod(\"lbl\")\n\
             area <- function(shape) UseMethod(\"area\")\n",
        ),
    );
    project.add_file(
        "methods.R".to_string(),
        parse(
            "methods.R",
            "lbl.circle <- function(shape, ...) \"a circle\"\n\
             lbl.rect <- function(obj, ...) 4L\n\
             area.default <- function(shape) 0\n",
        ),
    );
    let diags = project.check();
    let mut usage: Vec<_> = diags
        .into_iter()
        .filter(|(path, _)| path == "a_usage.R")
        .flat_map(|(_, d)| d)
        .map(|d| (d.code, d.span.line))
        .collect();
    usage.sort();
    assert_eq!(
        usage,
        vec![("RY040", 3), ("RY050", 5)],
        "cross-file dispatch must reach `lbl.circle`/`lbl.rect`, report the \
         unhandled class, and stay silent on unknown classes and defaults"
    );
}

#[test]
fn registered_stub_generic_method_keeps_helper_return_class_open() {
    // `expand` is a tidyr generic; with this package's `expand.tbl_lazy`
    // registered, the helper's result need not carry the stub's
    // data-frame class, so dispatching on it proves no missing method.
    let check = |registered: bool| {
        let mut project = Project::new();
        project.add_file(
            "R/verbs.R".to_string(),
            parse(
                "R/verbs.R",
                "op_vars <- function(op) UseMethod(\"op_vars\")\n\
                 op_vars.tbl_lazy <- function(op) op$vars\n\
                 expand_vars <- function(data) tidyr::expand(data, a)\n",
            ),
        );
        project.add_file(
            "tests/use.R".to_string(),
            parse("tests/use.R", "op_vars(expand_vars(lazy))\n"),
        );
        let methods =
            std::collections::HashSet::from([("expand".to_string(), "tbl_lazy".to_string())]);
        project.set_external_s3_methods(
            ["R/verbs.R", "tests/use.R"]
                .into_iter()
                .map(|path| {
                    (
                        path.to_string(),
                        if registered {
                            methods.clone()
                        } else {
                            Default::default()
                        },
                    )
                })
                .collect(),
        );
        project
            .check()
            .into_iter()
            .flat_map(|(_, d)| d)
            .filter(|d| d.code == "RY050")
            .count()
    };
    assert_eq!(check(false), 1, "the stub class alone is the control case");
    assert_eq!(check(true), 0, "a registered method must reach pass 2");
}

#[test]
fn cross_file_s3_ops_method_precedes_storage_mode_error() {
    let mut project = Project::new();
    project.add_file(
        "methods.R".to_string(),
        parse(
            "methods.R",
            "Ops.rvar <- function(e1, e2) structure(list(), class = \"rvar\")\n",
        ),
    );
    project.add_file(
        "usage.R".to_string(),
        parse(
            "usage.R",
            "x <- structure(list(1), class = \"rvar\")\ny <- x + x\nz <- x == 1\n",
        ),
    );
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter()
            .all(|diagnostic| !matches!(diagnostic.code, "RY030" | "RY040")),
        "Ops.rvar should dispatch before primitive list errors: {all:?}"
    );
}

#[test]
fn external_binding_is_a_function_position_candidate() {
    use std::collections::{HashMap, HashSet};

    let mut project = Project::new();
    project.add_file(
        "usage.R".to_string(),
        parse("usage.R", "ndraws <- NULL\nn <- ndraws(x)\n"),
    );
    project.set_external_bindings(HashMap::from([(
        "usage.R".to_string(),
        HashSet::from(["ndraws".to_string()]),
    )]));
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().all(|diagnostic| diagnostic.code != "RY070"),
        "imported ndraws should remain callable despite a local data binding: {all:?}"
    );
}

#[test]
fn namespace_s3_registration_is_an_operator_candidate() {
    use std::collections::{HashMap, HashSet};

    let mut project = Project::new();
    project.add_file(
        "usage.R".to_string(),
        parse(
            "usage.R",
            "x <- structure(list(1), class = \"external_class\")\ny <- x + x\n",
        ),
    );
    project.set_external_s3_methods(HashMap::from([(
        "usage.R".to_string(),
        HashSet::from([("Ops".to_string(), "external_class".to_string())]),
    )]));
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().all(|diagnostic| diagnostic.code != "RY040"),
        "registered Ops method should be consulted before storage mode: {all:?}"
    );
}

#[test]
fn load_bindings_activate_at_the_load_statement() {
    use std::collections::{HashMap, HashSet};

    let file = parse(
        "usage.R",
        "before_load\nload(\"objects.rda\")\nafter_load\n",
    );
    let load_start = file
        .stmts
        .iter()
        .find_map(|statement| match statement {
            ry_core::ast::Stmt::Expr(ry_core::ast::Expr::Call { span, .. }) => Some(span.start),
            _ => None,
        })
        .unwrap();
    let mut project = Project::new();
    project.add_file("usage.R".to_string(), file);
    project.set_load_bindings(HashMap::from([(
        "usage.R".to_string(),
        HashMap::from([(load_start, HashSet::from(["after_load".to_string()]))]),
    )]));
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter()
            .any(|diagnostic| diagnostic.message.contains("before_load")),
        "a read before load must remain unbound: {all:?}"
    );
    assert!(
        all.iter()
            .all(|diagnostic| !diagnostic.message.contains("after_load")),
        "a loaded binding should resolve after load: {all:?}"
    );
}

/// A no-op environment reinstall must not re-emit any file (#86). The LSP
/// reinstalls all six environment setters on every check cycle; before the
/// setters were equality-aware that marked every file dirty on every
/// publish, defeating `check_incremental`'s emit scoping entirely.
#[test]
fn no_op_environment_reinstall_does_not_re_emit() {
    let mut project = Project::new();
    project.add_file("a.R".to_string(), parse("a.R", "f <- function(x) x + 1L\n"));
    project.add_file("b.R".to_string(), parse("b.R", "g <- function() f(1L)\n"));

    let loaded = HashSet::from(["dplyr".to_string()]);
    let bare_loaded =
        HashMap::from([("a.R".to_string(), HashSet::from(["bare_name".to_string()]))]);
    let external_bindings = HashMap::from([(
        "b.R".to_string(),
        HashSet::from(["external_name".to_string()]),
    )]);
    let imported_from = HashMap::from([(
        "a.R".to_string(),
        HashMap::from([("imported_helper".to_string(), "fixture".to_string())]),
    )]);
    let external_s3_methods = HashMap::from([(
        "a.R".to_string(),
        HashSet::from([("Ops".to_string(), "external_class".to_string())]),
    )]);
    let load_bindings = HashMap::from([(
        "b.R".to_string(),
        HashMap::from([(0, HashSet::from(["loaded_name".to_string()]))]),
    )]);
    let install = |project: &mut Project| {
        project.set_loaded(loaded.clone());
        project.set_bare_loaded(bare_loaded.clone());
        project.set_external_bindings(external_bindings.clone());
        project.set_imported_from(imported_from.clone());
        project.set_external_s3_methods(external_s3_methods.clone());
        project.set_load_bindings(load_bindings.clone());
    };

    install(&mut project);
    let first = project.check_incremental();
    assert_eq!(
        project.emit_count, 2,
        "first check must emit both files, got {}",
        project.emit_count
    );

    // Reinstalling the identical environment is a no-op: nothing is
    // re-emitted and the cached diagnostics are served unchanged.
    install(&mut project);
    let second = project.check_incremental();
    assert_eq!(
        project.emit_count, 0,
        "no-op reinstall must not re-emit any file"
    );
    assert_eq!(
        second, first,
        "no-op reinstall must serve the cached diagnostics unchanged"
    );

    // The same holds for stubs installed as the identical Arc.
    let stubs = generated_user_stubs(true);
    project.set_user_stubs(Arc::clone(&stubs));
    let _ = project.check_incremental();
    assert!(project.emit_count >= 1, "installing new stubs must re-emit");
    project.set_user_stubs(Arc::clone(&stubs));
    let _ = project.check_incremental();
    assert_eq!(
        project.emit_count, 0,
        "reinstalling the same stub Arc must not re-emit"
    );

    // A real change must still invalidate.
    project.set_loaded(HashSet::from(["dplyr".to_string(), "rlang".to_string()]));
    let _ = project.check_incremental();
    assert_eq!(
        project.emit_count, 2,
        "a changed environment must re-emit every file"
    );
}

#[test]
fn redefinition_in_different_files_shadows() {
    // If utils.R defines f and other.R also defines f, the later
    // definition wins (matching R's source() semantics). The order
    // files are added via `add_file` determines which one wins.
    let mut project = Project::new();
    project.add_file(
        "utils.R".to_string(),
        parse("utils.R", "f <- function() { 1L }\n"),
    );
    project.add_file(
        "other.R".to_string(),
        parse("other.R", "f <- function() { \"string\" }\n"),
    );
    project.add_file(
        "usage.R".to_string(),
        parse("usage.R", "result <- f() + 1L\n"),
    );
    let diags = project.check();
    let all: Vec<_> = diags.into_iter().flat_map(|(_, d)| d).collect();
    // The later definition (string) wins, so `result + 1L` is
    // character + int and should fire RY040.
    assert!(
        all.iter().any(|d| d.code == "RY040"),
        "expected shadowed definition to win, got: {:?}",
        all
    );
}

#[test]
fn files_sharing_a_display_path_each_contribute_definitions() {
    // A non-UTF-8 filename and a real U+FFFD filename share one lossy
    // display path; the CLI adds both under that path.
    let mut project = Project::new();
    project.add_file(
        "bad\u{fffd}.R".to_string(),
        parse("bad\u{fffd}.R", "a <- function() \"x\"\n"),
    );
    project.add_file(
        "bad\u{fffd}.R".to_string(),
        parse("bad\u{fffd}.R", "b <- function() \"y\"\n"),
    );
    project.add_file(
        "use.R".to_string(),
        parse("use.R", "x <- a() + 1L\ny <- b() + 1L\n"),
    );
    let use_codes: Vec<_> = project
        .check()
        .into_iter()
        .filter(|(path, _)| path == "use.R")
        .flat_map(|(_, diagnostics)| diagnostics)
        .map(|diagnostic| diagnostic.code)
        .collect();
    assert_eq!(use_codes, ["RY040", "RY040"]);
}

#[test]
fn diagnostics_returned_in_input_order() {
    // The per-file diagnostics vec should preserve the order files
    // were added. Callers (the CLI) rely on this to map paths back to
    // source text and sort consistently.
    let mut project = Project::new();
    project.add_file("a.R".to_string(), parse("a.R", "x <- 1L\n"));
    project.add_file("b.R".to_string(), parse("b.R", "y <- 2L\n"));
    project.add_file("c.R".to_string(), parse("c.R", "z <- 3L\n"));
    let diags = project.check();
    let paths: Vec<&str> = diags.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, vec!["a.R", "b.R", "c.R"]);
}

#[test]
fn empty_files_produce_no_diagnostics() {
    let mut project = Project::new();
    project.add_file("a.R".to_string(), parse("a.R", ""));
    project.add_file("b.R".to_string(), parse("b.R", "\n"));
    let diags = project.check();
    let total: usize = diags.into_iter().map(|(_, d)| d.len()).sum();
    assert_eq!(total, 0, "empty files should not produce diagnostics");
}

// ---------------------------------------------------------------------------
// Dirty-set pass 3
// ---------------------------------------------------------------------------

/// A one-line edit to a leaf file (one that no other file depends on) should
/// re-emit exactly one file. Verified via `Project::emit_count`, which counts
/// files actually emitted (not served from cache) in the most recent
/// `check_incremental` call.
#[test]
fn leaf_edit_emits_one_file() {
    let mut parser = RParser::new().unwrap();
    let mut project = Project::new();

    // Two independent leaf files: neither calls the other.
    project.add_file("a.R".to_string(), parser.parse("a.R", "x <- 1L\n").unwrap());
    project.add_file("b.R".to_string(), parser.parse("b.R", "y <- 2L\n").unwrap());

    // Cold check: both files emitted.
    let _ = project.check_incremental();
    #[cfg(test)]
    assert_eq!(project.emit_count, 2, "cold check should emit all files");

    // Edit only a.R (a leaf that b.R does not depend on).
    project.update_file(
        "a.R".to_string(),
        Arc::new(parser.parse("a.R", "x <- 3L\n").unwrap()),
    );
    let _ = project.check_incremental();

    // Only a.R should have been re-emitted; b.R served from cache.
    #[cfg(test)]
    assert_eq!(
        project.emit_count, 1,
        "leaf edit should re-emit exactly 1 file, got {}",
        project.emit_count
    );
}

/// Editing a file that another file calls must re-emit the caller too,
/// because the callee's return type may have changed.
#[test]
fn dependent_edit_emits_caller() {
    let mut parser = RParser::new().unwrap();
    let mut project = Project::new();

    project.add_file(
        "utils.R".to_string(),
        parser
            .parse("utils.R", "make <- function() \"hello\"\n")
            .unwrap(),
    );
    project.add_file(
        "call.R".to_string(),
        parser.parse("call.R", "r <- make() + 1L\n").unwrap(),
    );

    let _ = project.check_incremental();

    // Edit utils.R: make() now returns integer instead of character.
    project.update_file(
        "utils.R".to_string(),
        Arc::new(parser.parse("utils.R", "make <- function() 1L\n").unwrap()),
    );
    let _ = project.check_incremental();

    // Both utils.R (content changed) and call.R (calls make()) should
    // be re-emitted because make()'s return type changed.
    #[cfg(test)]
    assert_eq!(
        project.emit_count, 2,
        "dependent edit should re-emit 2 files (content + caller), got {}",
        project.emit_count
    );
}

/// The cold-vs-incremental equivalence property:
/// after a sequence of incremental edits, the diagnostics must be identical
/// to a fresh cold check on the same final state.
#[test]
fn incremental_matches_cold_after_edits() {
    let mut parser = RParser::new().unwrap();

    // Build a 5-file project with cross-file dependencies.
    let sources = [
        ("a.R", "fa <- function(x) x * 2\nva <- fa(1L)\n"),
        ("b.R", "fb <- function(x) fa(x) + 1\nvb <- fb(2L)\n"),
        ("c.R", "fc <- function(x) fb(x) * 3\nvc <- fc(3L)\n"),
        ("d.R", "fd <- function() \"text\"\nvd <- fd()\n"),
        ("e.R", "fe <- function(x) paste0(x)\nve <- fe(42L)\n"),
    ];

    // Cold check path.
    let mut cold_project = Project::new();
    for (path, src) in &sources {
        cold_project.add_file(path.to_string(), parser.parse(path, src).unwrap());
    }
    let _cold = cold_project.check();

    // Incremental path: add files one at a time.
    let mut inc_project = Project::new();
    let _ = inc_project.check_incremental(); // empty
    for (path, src) in &sources {
        inc_project.add_file(path.to_string(), parser.parse(path, src).unwrap());
    }
    let _ = inc_project.check_incremental();

    // Now make a few incremental edits, then compare with cold.
    // Edit 1: change fa's return type.
    let edited_a = parser
        .parse("a.R", "fa <- function(x) \"str\"\nva <- fa(1L)\n")
        .unwrap();
    inc_project.update_file("a.R".to_string(), Arc::new(edited_a));

    // Edit 2: change fd's body (leaf file, nothing depends on it).
    let edited_d = parser
        .parse("d.R", "fd <- function() 1L\nvd <- fd()\n")
        .unwrap();
    inc_project.update_file("d.R".to_string(), Arc::new(edited_d));

    let inc_result = inc_project.check_incremental();

    // Build the matching cold project.
    let edited_sources = [
        ("a.R", "fa <- function(x) \"str\"\nva <- fa(1L)\n"),
        ("b.R", "fb <- function(x) fa(x) + 1\nvb <- fb(2L)\n"),
        ("c.R", "fc <- function(x) fb(x) * 3\nvc <- fc(3L)\n"),
        ("d.R", "fd <- function() 1L\nvd <- fd()\n"),
        ("e.R", "fe <- function(x) paste0(x)\nve <- fe(42L)\n"),
    ];
    let mut cold_project2 = Project::new();
    for (path, src) in &edited_sources {
        cold_project2.add_file(path.to_string(), parser.parse(path, src).unwrap());
    }
    let cold_result = cold_project2.check();

    // Compare diagnostics file by file.
    assert_eq!(inc_result.len(), cold_result.len(), "file count mismatch");
    for ((inc_path, inc_diags), (cold_path, cold_diags)) in
        inc_result.iter().zip(cold_result.iter())
    {
        assert_eq!(inc_path, cold_path, "path order mismatch");
        // Compare diagnostic codes + messages (the property that matters).
        let inc_codes: Vec<_> = inc_diags.iter().map(|d| &d.code).collect();
        let cold_codes: Vec<_> = cold_diags.iter().map(|d| &d.code).collect();
        assert_eq!(
            inc_codes, cold_codes,
            "diagnostic codes differ for {inc_path}:\n  incremental: {inc_codes:?}\n  cold:        {cold_codes:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Shrinkable cold-vs-incremental equivalence
// ---------------------------------------------------------------------------

use proptest::prelude::*;
use ry_checker::Diagnostic;
use ry_typeshed::{Typeshed, load_package};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug)]
enum SourceModel {
    UnrelatedInteger,
    UnrelatedValue,
    IntegerReturn,
    CharacterReturn,
    RequiredParameter,
    DefaultedParameter,
    RenamedParameter,
    QuotingParameter,
    DefusedParameter,
    DirectCaller,
    ForwardingCaller,
    TransitiveCaller,
    S3Definition,
    S3Dispatch,
    S4Definition,
    S4Dispatch,
    MetadataBindings,
    LoadedPackage,
    Unicode,
    Empty,
}

impl SourceModel {
    fn source(&self) -> &'static str {
        match self {
            Self::UnrelatedInteger => "unrelated <- function() 1L\n",
            Self::UnrelatedValue => "unrelated <- 1L\n",
            Self::IntegerReturn => "target <- function(value) 1L\n",
            Self::CharacterReturn => "target <- function(value) \"text\"\n",
            Self::RequiredParameter => "target <- function(value) value\n",
            Self::DefaultedParameter => "target <- function(value = 1L) value\n",
            Self::RenamedParameter => "target <- function(renamed = 1L) renamed\n",
            Self::QuotingParameter => "target <- function(value) substitute(value)\n",
            Self::DefusedParameter => "target <- function(value) rlang::enquo(value)\n",
            Self::DirectCaller => "result <- target(not_bound) + 1L\n",
            Self::ForwardingCaller => "forward <- function(value) target(value)\n",
            Self::TransitiveCaller => "forward(not_bound)\n",
            Self::S3Definition => "value.foo <- function(x, ...) \"s3\"\n",
            Self::S3Dispatch => {
                "object <- structure(list(), class = \"foo\")\nresult <- value(object) + 1L\n"
            }
            Self::S4Definition => {
                "setClass(\"Widget\", slots = c(value = \"numeric\"))\nsetMethod(\"labels\", signature(\"Widget\"), function(object) c(label = \"ok\"))\n"
            }
            Self::S4Dispatch => "object <- new(\"Widget\")\nlabels(object)[[\"missing\"]]\n",
            Self::MetadataBindings => {
                "load(\"objects.rda\")\nloaded_name\nexternal_name\nimported_helper()\n"
            }
            Self::LoadedPackage => "mutate(data.frame(x = 1L), y = unknown_column)\n",
            Self::Unicode => "unicode <- function(名 = \"😀\") 名\nunicode(不存在)\n",
            Self::Empty => "\n",
        }
    }
}

#[derive(Clone, Debug)]
enum Operation {
    Add {
        file: u8,
        source: SourceModel,
    },
    Update {
        file: u8,
        source: SourceModel,
    },
    Remove {
        file: u8,
    },
    RemoveThenReadd {
        file: u8,
        source: SourceModel,
    },
    RepeatedUpdate {
        file: u8,
        first: SourceModel,
        second: SourceModel,
    },
    BatchRemoveAndUpdate {
        remove: u8,
        update: u8,
        source: SourceModel,
    },
    BatchUpdateTwo {
        first: u8,
        first_source: SourceModel,
        second: u8,
        second_source: SourceModel,
    },
    SetLoaded(bool),
    SetUserStubs(bool),
    SetExternalBinding {
        file: u8,
        enabled: bool,
    },
    SetImportedBinding {
        file: u8,
        enabled: bool,
    },
    SetLoadBinding {
        file: u8,
        enabled: bool,
    },
}

fn source_strategy() -> impl Strategy<Value = SourceModel> {
    prop_oneof![
        Just(SourceModel::UnrelatedInteger),
        Just(SourceModel::UnrelatedValue),
        Just(SourceModel::IntegerReturn),
        Just(SourceModel::CharacterReturn),
        Just(SourceModel::RequiredParameter),
        Just(SourceModel::DefaultedParameter),
        Just(SourceModel::RenamedParameter),
        Just(SourceModel::QuotingParameter),
        Just(SourceModel::DefusedParameter),
        Just(SourceModel::DirectCaller),
        Just(SourceModel::ForwardingCaller),
        Just(SourceModel::TransitiveCaller),
        Just(SourceModel::S3Definition),
        Just(SourceModel::S3Dispatch),
        Just(SourceModel::S4Definition),
        Just(SourceModel::S4Dispatch),
        Just(SourceModel::MetadataBindings),
        Just(SourceModel::LoadedPackage),
        Just(SourceModel::Unicode),
        Just(SourceModel::Empty),
    ]
}

fn operation_strategy() -> impl Strategy<Value = Operation> {
    let file = 0u8..6;
    prop_oneof![
        5 => (file.clone(), source_strategy())
            .prop_map(|(file, source)| Operation::Add { file, source }),
        7 => (file.clone(), source_strategy())
            .prop_map(|(file, source)| Operation::Update { file, source }),
        2 => file.clone().prop_map(|file| Operation::Remove { file }),
        2 => (file.clone(), source_strategy())
            .prop_map(|(file, source)| Operation::RemoveThenReadd { file, source }),
        2 => (file.clone(), source_strategy(), source_strategy()).prop_map(
            |(file, first, second)| Operation::RepeatedUpdate { file, first, second }
        ),
        1 => (file.clone(), file.clone(), source_strategy()).prop_map(
            |(remove, update, source)| Operation::BatchRemoveAndUpdate {
                remove,
                update,
                source,
            }
        ),
        1 => (file.clone(), source_strategy(), file.clone(), source_strategy()).prop_map(
            |(first, first_source, second, second_source)| Operation::BatchUpdateTwo {
                first,
                first_source,
                second,
                second_source,
            }
        ),
        1 => any::<bool>().prop_map(Operation::SetLoaded),
        1 => any::<bool>().prop_map(Operation::SetUserStubs),
        1 => (file.clone(), any::<bool>()).prop_map(|(file, enabled)| {
            Operation::SetExternalBinding { file, enabled }
        }),
        1 => (file.clone(), any::<bool>()).prop_map(|(file, enabled)| {
            Operation::SetImportedBinding { file, enabled }
        }),
        1 => (file, any::<bool>()).prop_map(|(file, enabled)| {
            Operation::SetLoadBinding { file, enabled }
        }),
    ]
}

fn operation_sequence_strategy() -> impl Strategy<Value = Vec<Operation>> {
    // Keep issue #52 in the generated alphabet as a first-class shrink target,
    // not only as an example test. The final edit changes only caller-visible
    // evaluation metadata while leaving the return type effectively opaque.
    let caller_invalidation = Just(vec![
        Operation::Add {
            file: 0,
            source: SourceModel::QuotingParameter,
        },
        Operation::Add {
            file: 1,
            source: SourceModel::ForwardingCaller,
        },
        Operation::Add {
            file: 2,
            source: SourceModel::TransitiveCaller,
        },
        Operation::Update {
            file: 0,
            source: SourceModel::RequiredParameter,
        },
    ]);

    // This batch shifts return-slot indices while changing `target` to the
    // type formerly stored in the vacated slot. Index-keyed invalidation sees
    // a false equality; name-keyed snapshots correctly re-emit the caller.
    let shifted_return_slot = Just(vec![
        Operation::Add {
            file: 0,
            source: SourceModel::UnrelatedInteger,
        },
        Operation::Add {
            file: 1,
            source: SourceModel::CharacterReturn,
        },
        Operation::Add {
            file: 2,
            source: SourceModel::DirectCaller,
        },
        Operation::BatchUpdateTwo {
            first: 0,
            first_source: SourceModel::UnrelatedValue,
            second: 1,
            second_source: SourceModel::IntegerReturn,
        },
    ]);

    prop_oneof![
        1 => caller_invalidation,
        1 => shifted_return_slot,
        5 => prop::collection::vec(operation_strategy(), 1..16),
    ]
}

#[derive(Default)]
struct ProjectState {
    files: Vec<(u8, SourceModel)>,
    loaded: HashSet<String>,
    user_stubs: bool,
    external_bindings: HashMap<String, HashSet<String>>,
    imported_from: HashMap<String, HashMap<String, String>>,
    load_bindings: HashMap<String, HashMap<usize, HashSet<String>>>,
}

fn path(file: u8) -> String {
    format!("generated-{file}.R")
}

fn update_state_file(state: &mut ProjectState, file: u8, source: SourceModel) {
    if let Some((_, existing)) = state.files.iter_mut().find(|(id, _)| *id == file) {
        *existing = source;
    } else {
        state.files.push((file, source));
    }
}

fn generated_user_stubs(enabled: bool) -> Arc<BTreeMap<String, Typeshed>> {
    let mut stubs = BTreeMap::new();
    if enabled {
        stubs.insert(
            "dplyr".to_string(),
            load_package("dplyr")
                .expect("embedded dplyr typeshed")
                .clone(),
        );
    }
    Arc::new(stubs)
}

fn apply_operation(project: &mut Project, state: &mut ProjectState, operation: Operation) {
    match operation {
        Operation::Add { file, source } | Operation::Update { file, source } => {
            let file_path = path(file);
            project.update_file(
                file_path.clone(),
                Arc::new(parse(&file_path, source.source())),
            );
            update_state_file(state, file, source);
        }
        Operation::Remove { file } => {
            project.remove_file(&path(file));
            state.files.retain(|(id, _)| *id != file);
        }
        Operation::RemoveThenReadd { file, source } => {
            let file_path = path(file);
            project.remove_file(&file_path);
            state.files.retain(|(id, _)| *id != file);
            project.update_file(
                file_path.clone(),
                Arc::new(parse(&file_path, source.source())),
            );
            state.files.push((file, source));
        }
        Operation::RepeatedUpdate {
            file,
            first,
            second,
        } => {
            let file_path = path(file);
            project.update_file(
                file_path.clone(),
                Arc::new(parse(&file_path, first.source())),
            );
            update_state_file(state, file, first);
            project.update_file(
                file_path.clone(),
                Arc::new(parse(&file_path, second.source())),
            );
            update_state_file(state, file, second);
        }
        Operation::BatchRemoveAndUpdate {
            remove,
            update,
            source,
        } => {
            let removed_path = path(remove);
            project.remove_file(&removed_path);
            state.files.retain(|(id, _)| *id != remove);

            let updated_path = path(update);
            project.update_file(
                updated_path.clone(),
                Arc::new(parse(&updated_path, source.source())),
            );
            update_state_file(state, update, source);
        }
        Operation::BatchUpdateTwo {
            first,
            first_source,
            second,
            second_source,
        } => {
            let first_path = path(first);
            project.update_file(
                first_path.clone(),
                Arc::new(parse(&first_path, first_source.source())),
            );
            update_state_file(state, first, first_source);

            let second_path = path(second);
            project.update_file(
                second_path.clone(),
                Arc::new(parse(&second_path, second_source.source())),
            );
            update_state_file(state, second, second_source);
        }
        Operation::SetLoaded(enabled) => {
            state.loaded = if enabled {
                HashSet::from(["dplyr".to_string()])
            } else {
                HashSet::new()
            };
            project.set_loaded(state.loaded.clone());
        }
        Operation::SetUserStubs(enabled) => {
            state.user_stubs = enabled;
            project.set_user_stubs(generated_user_stubs(enabled));
        }
        Operation::SetExternalBinding { file, enabled } => {
            let file_path = path(file);
            if enabled {
                state
                    .external_bindings
                    .insert(file_path, HashSet::from(["external_name".to_string()]));
            } else {
                state.external_bindings.remove(&file_path);
            }
            project.set_external_bindings(state.external_bindings.clone());
        }
        Operation::SetImportedBinding { file, enabled } => {
            let file_path = path(file);
            if enabled {
                state.imported_from.insert(
                    file_path,
                    HashMap::from([("imported_helper".to_string(), "fixture".to_string())]),
                );
            } else {
                state.imported_from.remove(&file_path);
            }
            project.set_imported_from(state.imported_from.clone());
        }
        Operation::SetLoadBinding { file, enabled } => {
            let file_path = path(file);
            if enabled {
                state.load_bindings.insert(
                    file_path,
                    HashMap::from([(0, HashSet::from(["loaded_name".to_string()]))]),
                );
            } else {
                state.load_bindings.remove(&file_path);
            }
            project.set_load_bindings(state.load_bindings.clone());
        }
    }
}

fn cold_check(state: &ProjectState) -> Vec<(String, Vec<Diagnostic>)> {
    let mut project = Project::new();
    for (file, source) in &state.files {
        let file_path = path(*file);
        project.add_file(file_path.clone(), parse(&file_path, source.source()));
    }
    project.set_loaded(state.loaded.clone());
    project.set_user_stubs(generated_user_stubs(state.user_stubs));
    project.set_external_bindings(state.external_bindings.clone());
    project.set_imported_from(state.imported_from.clone());
    project.set_load_bindings(state.load_bindings.clone());
    project.check()
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        max_shrink_iters: 10_000,
        .. ProptestConfig::default()
    })]

    /// Every generated operation is a checkpoint. Direct equality compares
    /// the complete Diagnostic value: path, code, severity, confidence, span,
    /// message, and any future structured fix field added to Diagnostic.
    #[test]
    fn incremental_matches_cold_property(
        operations in operation_sequence_strategy(),
    ) {
        let mut incremental_project = Project::new();
        let mut state = ProjectState::default();

        for (step, operation) in operations.into_iter().enumerate() {
            let operation_debug = format!("{operation:?}");
            apply_operation(&mut incremental_project, &mut state, operation);
            let incremental = incremental_project.check_incremental();
            let cold = cold_check(&state);
            prop_assert_eq!(
                &incremental,
                &cold,
                "cold/incremental mismatch after step {}: {}",
                step,
                operation_debug,
            );
        }
    }
}

/// Issue #52: changing a callee from quoting to evaluating a parameter must
/// invalidate callers even when the callee's return type stays unchanged.
#[test]
fn parameter_signature_change_reemits_transitive_callers() {
    let mut project = Project::new();
    project.add_file(
        "callee.R".to_string(),
        parse("callee.R", "capture <- function(value) substitute(value)\n"),
    );
    project.add_file(
        "wrapper.R".to_string(),
        parse("wrapper.R", "forward <- function(value) capture(value)\n"),
    );
    project.add_file(
        "caller.R".to_string(),
        parse("caller.R", "forward(not_bound)\n"),
    );

    let before = project.check_incremental();
    assert!(
        before
            .iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .all(|diagnostic| diagnostic.code != "RY010"),
        "the initially quoted argument should not be evaluated: {before:?}",
    );

    project.update_file(
        "callee.R".to_string(),
        Arc::new(parse("callee.R", "capture <- function(value) value\n")),
    );
    let incremental = project.check_incremental();

    let mut cold = Project::new();
    cold.add_file(
        "callee.R".to_string(),
        parse("callee.R", "capture <- function(value) value\n"),
    );
    cold.add_file(
        "wrapper.R".to_string(),
        parse("wrapper.R", "forward <- function(value) capture(value)\n"),
    );
    cold.add_file(
        "caller.R".to_string(),
        parse("caller.R", "forward(not_bound)\n"),
    );
    let cold = cold.check();

    assert_eq!(incremental, cold);
}

/// Macroscope 3741748510: changing an S3 method from quoting to eager must
/// clear the generic's propagated quoting metadata during an incremental check.
#[test]
fn s3_method_quoting_change_matches_cold() {
    let mut project = Project::new();
    project.add_file(
        "generic.R".to_string(),
        parse(
            "generic.R",
            "tabyl <- function(data, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    project.add_file(
        "method.R".to_string(),
        parse(
            "method.R",
            "tabyl.data.frame <- function(data, ...) rlang::ensyms(...)\n",
        ),
    );
    project.add_file(
        "caller.R".to_string(),
        parse("caller.R", "data <- data.frame()\ntabyl(data, not_bound)\n"),
    );
    let before = project.check_incremental();
    assert!(
        before
            .iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .all(|diagnostic| diagnostic.code != "RY010"),
        "the initially quoted argument should not be evaluated: {before:?}",
    );

    project.update_file(
        "method.R".to_string(),
        Arc::new(parse(
            "method.R",
            "tabyl.data.frame <- function(data, ...) print(...)\n",
        )),
    );
    let incremental = project.check_incremental();

    let mut cold = Project::new();
    cold.add_file(
        "generic.R".to_string(),
        parse(
            "generic.R",
            "tabyl <- function(data, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    cold.add_file(
        "method.R".to_string(),
        parse(
            "method.R",
            "tabyl.data.frame <- function(data, ...) print(...)\n",
        ),
    );
    cold.add_file(
        "caller.R".to_string(),
        parse("caller.R", "data <- data.frame()\ntabyl(data, not_bound)\n"),
    );
    let cold = cold.check();

    assert_eq!(incremental, cold);
}

/// Macroscope review follow-up: S3 method keys may retain source backticks.
/// Their semantic name must still connect to the UseMethod generic.
#[test]
fn quoted_s3_method_quoting_change_matches_cold() {
    let mut project = Project::new();
    project.add_file(
        "generic.R".to_string(),
        parse(
            "generic.R",
            "tabyl <- function(data, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    project.add_file(
        "method.R".to_string(),
        parse(
            "method.R",
            "`tabyl.data.frame` <- function(data, ...) rlang::ensyms(...)\n",
        ),
    );
    project.add_file(
        "caller.R".to_string(),
        parse("caller.R", "data <- data.frame()\ntabyl(data, not_bound)\n"),
    );
    let before = project.check_incremental();
    assert!(
        before
            .iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .all(|diagnostic| diagnostic.code != "RY010"),
        "the initially quoted argument should not be evaluated: {before:?}",
    );

    project.update_file(
        "method.R".to_string(),
        Arc::new(parse(
            "method.R",
            "`tabyl.data.frame` <- function(data, ...) print(...)\n",
        )),
    );
    let incremental = project.check_incremental();

    let mut cold = Project::new();
    cold.add_file(
        "generic.R".to_string(),
        parse(
            "generic.R",
            "tabyl <- function(data, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    cold.add_file(
        "method.R".to_string(),
        parse(
            "method.R",
            "`tabyl.data.frame` <- function(data, ...) print(...)\n",
        ),
    );
    cold.add_file(
        "caller.R".to_string(),
        parse("caller.R", "data <- data.frame()\ntabyl(data, not_bound)\n"),
    );
    let cold = cold.check();

    assert_eq!(incremental, cold);
}

/// Macroscope 3741748512: removing a function must re-emit files that called
/// it even though the removed name is absent from the new function table.
#[test]
fn removed_function_matches_cold() {
    let mut project = Project::new();
    project.add_file(
        "definition.R".to_string(),
        parse("definition.R", "target <- function() 1L\n"),
    );
    project.add_file(
        "caller.R".to_string(),
        parse("caller.R", "target() + \"text\"\n"),
    );
    let before = project.check_incremental();
    assert!(
        before
            .iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .any(|diagnostic| diagnostic.code == "RY040"),
        "the function return type should produce the cached diagnostic: {before:?}",
    );

    project.update_file(
        "definition.R".to_string(),
        Arc::new(parse("definition.R", "target <- 1L\n")),
    );
    let incremental = project.check_incremental();

    let mut cold = Project::new();
    cold.add_file(
        "definition.R".to_string(),
        parse("definition.R", "target <- 1L\n"),
    );
    cold.add_file(
        "caller.R".to_string(),
        parse("caller.R", "target() + \"text\"\n"),
    );
    let cold = cold.check();

    assert_eq!(incremental, cold);
}

/// Issue #90: renaming a function must invalidate the old name with the
/// replaced pass-1 entry. The old name is absent from the new function
/// table, so only the retained name seeds the reverse call graph. Without
/// it, the fixpoint keeps the previous refined return type of every
/// function that reached the old name, and transitive callers keep
/// diagnostics derived from the stale type.
#[test]
fn renamed_function_matches_cold_for_transitive_callers() {
    let mut project = Project::new();
    project.add_file(
        "leaf.R".to_string(),
        parse("leaf.R", "helper <- function() \"s\"\n"),
    );
    project.add_file(
        "middle.R".to_string(),
        parse("middle.R", "mid <- function() helper()\n"),
    );
    project.add_file(
        "top.R".to_string(),
        parse("top.R", "result <- mid() + 1L\n"),
    );
    let before = project.check_incremental();
    let before_top = before
        .iter()
        .find(|(path, _)| path == "top.R")
        .expect("top.R checked");
    assert!(
        before_top
            .1
            .iter()
            .any(|diagnostic| diagnostic.code == "RY040"),
        "the character return should reach the transitive caller: {before_top:?}",
    );

    project.update_file(
        "leaf.R".to_string(),
        Arc::new(parse("leaf.R", "renamed <- function() \"s\"\n")),
    );
    let incremental = project.check_incremental();

    let mut cold = Project::new();
    cold.add_file(
        "leaf.R".to_string(),
        parse("leaf.R", "renamed <- function() \"s\"\n"),
    );
    cold.add_file(
        "middle.R".to_string(),
        parse("middle.R", "mid <- function() helper()\n"),
    );
    cold.add_file(
        "top.R".to_string(),
        parse("top.R", "result <- mid() + 1L\n"),
    );
    let cold = cold.check();

    assert_eq!(incremental, cold);
}

fn callback_project(sources: &[(&str, &str)]) -> Project {
    let mut project = Project::new();
    for &(path, source) in sources {
        project.add_file(path.into(), parse(path, source));
    }
    project
}

#[test]
fn incremental_callback_returns_match_cold_checks() {
    for callback_use in [
        "wrapper <- function() lapply(1, leaf)[[1]]",
        "wrapper <- function() { callback <- leaf; callback(1) }",
    ] {
        let mut sources = vec![
            ("leaf.R", "leaf <- function(x) 1"),
            ("wrapper.R", callback_use),
            ("use.R", "wrapper() + 1"),
            ("direct.R", "lapply(1, leaf)[[1]] + 1"),
        ];
        let mut project = callback_project(&sources);
        assert!(
            project
                .check_incremental()
                .iter()
                .all(|(_, d)| d.is_empty())
        );
        for source in ["leaf <- function(x) 'bad'", "leaf <- function(x) 1"] {
            sources[0].1 = source;
            project.update_file("leaf.R".into(), Arc::new(parse("leaf.R", source)));
            let incremental = project.check_incremental();
            let cold = callback_project(&sources).check();
            assert_eq!(incremental, cold, "{callback_use}: {source}");
            if source.contains("bad") && callback_use.contains("lapply") {
                for path in ["use.R", "direct.R"] {
                    assert!(incremental.iter().any(|(p, diagnostics)| {
                        p == path
                            && diagnostics
                                .iter()
                                .any(|diagnostic| diagnostic.code == "RY040")
                    }));
                }
            }
            assert_eq!(project.check_incremental(), cold);
        }
    }
}

#[test]
fn incremental_callback_replacement_drops_stale_reads() {
    let mut sources = vec![
        ("leaf.R", "leaf <- function(x) 1"),
        ("wrapper.R", "wrapper <- function() lapply(1, leaf)[[1]]"),
        ("use.R", "wrapper() + 1"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    sources[1].1 = "wrapper <- function() 1";
    project.update_file(
        "wrapper.R".into(),
        Arc::new(parse("wrapper.R", sources[1].1)),
    );
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
    sources[0].1 = "leaf <- function(x) 'bad'";
    project.update_file("leaf.R".into(), Arc::new(parse("leaf.R", sources[0].1)));
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
    assert_eq!(
        project.emit_count, 1,
        "replaced callback must not retain its old read"
    );
}

#[test]
fn incremental_callback_removal_and_readdition_match_cold() {
    let mut sources = vec![
        ("leaf.R", "leaf <- function(x) 1"),
        ("wrapper.R", "wrapper <- function() lapply(1, leaf)[[1]]"),
        ("use.R", "wrapper() + 1"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    // Keep the binding name while replacing its callable identity. This
    // cannot rely on pooled known-variable changes to invalidate readers.
    for source in ["leaf <- 1", "leaf <- function(x) 'bad'"] {
        sources[0].1 = source;
        project.update_file("leaf.R".into(), Arc::new(parse("leaf.R", source)));
        assert_eq!(
            project.check_incremental(),
            callback_project(&sources).check()
        );
    }
    project.remove_file("leaf.R");
    sources.remove(0);
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
    sources.push(("leaf.R", "leaf <- function(x) 'bad'"));
    project.update_file("leaf.R".into(), Arc::new(parse("leaf.R", sources[2].1)));
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
}

#[test]
fn full_invalidation_keeps_fresh_shadowed_signatures() {
    let operations = [
        Operation::RepeatedUpdate {
            file: 2,
            first: SourceModel::UnrelatedInteger,
            second: SourceModel::RequiredParameter,
        },
        Operation::RemoveThenReadd {
            file: 1,
            source: SourceModel::QuotingParameter,
        },
        Operation::Update {
            file: 1,
            source: SourceModel::ForwardingCaller,
        },
        Operation::Add {
            file: 0,
            source: SourceModel::DirectCaller,
        },
    ];
    let mut project = Project::new();
    let mut state = ProjectState::default();
    for operation in operations {
        apply_operation(&mut project, &mut state, operation);
        assert_eq!(project.check_incremental(), cold_check(&state));
    }
    assert!(
        project
            .check_incremental()
            .iter()
            .flat_map(|(_, d)| d)
            .any(|d| d.code == "RY010")
    );
}

#[test]
fn loaded_change_keeps_fresh_signatures() {
    let mut sources = vec![
        ("callee.R", "target <- function(value) substitute(value)"),
        ("use.R", "target(not_bound)"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    sources[0].1 = "library(stats)\ntarget <- function(value) value";
    project.update_file("callee.R".into(), Arc::new(parse("callee.R", sources[0].1)));
    let incremental = project.check_incremental();
    assert_eq!(incremental, callback_project(&sources).check());
    assert!(
        incremental
            .iter()
            .flat_map(|(_, d)| d)
            .any(|d| d.code == "RY010")
    );
}

#[test]
fn full_invalidation_does_not_seed_recursive_returns() {
    let mut sources = vec![
        ("callee.R", "target <- function() 'old'"),
        ("use.R", "target() + 1"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    sources[0].1 = "target <- function() target()\nadded <- function() 1";
    project.update_file("callee.R".into(), Arc::new(parse("callee.R", sources[0].1)));
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
}

#[test]
fn scoped_invalidation_does_not_seed_replaced_recursive_returns() {
    let mut sources = vec![
        ("callee.R", "target <- function() 'old'"),
        ("use.R", "target() + 1"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    sources[0].1 = "target <- function() target()";
    project.update_file("callee.R".into(), Arc::new(parse("callee.R", sources[0].1)));
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
}

#[test]
fn scoped_invalidation_does_not_seed_mutually_recursive_returns() {
    let mut sources = vec![
        (
            "callee.R",
            "target <- function() 'old'\nother <- function() 'old'",
        ),
        ("use.R", "target() + 1"),
    ];
    let mut project = callback_project(&sources);
    project.check_incremental();
    sources[0].1 = "target <- function() other()\nother <- function() target()";
    project.update_file("callee.R".into(), Arc::new(parse("callee.R", sources[0].1)));
    assert_eq!(
        project.check_incremental(),
        callback_project(&sources).check()
    );
}

#[test]
fn cross_file_function_beats_dataset_stub() {
    // #384: a project function defined in one file must win over the
    // base `datasets` stub when called bare from another file. R
    // resolves the call head through the namespace, never through the
    // attached dataset.
    let mut project = Project::new();
    project.add_file(
        "trees.R".to_string(),
        parse(
            "trees.R",
            "trees <- function(deg_free = NULL) {\n  structure(list(), class = \"param\")\n}\n",
        ),
    );
    project.add_file(
        "tree_grid.R".to_string(),
        parse(
            "tree_grid.R",
            "tree_grid <- function() {\n  trees(deg_free = 3)\n}\n",
        ),
    );
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().all(|d| d.code != "RY070"),
        "the package-own function must outrank the dataset stub at call heads: {all:?}"
    );
}

#[test]
fn cross_file_dataset_call_without_function_keeps_error() {
    // Control for the same shape: with no `WWWusage` function anywhere,
    // the bare dataset call stays a true no-function error.
    let mut project = Project::new();
    project.add_file("empty.R".to_string(), parse("empty.R", "# no-diag\n"));
    project.add_file("use.R".to_string(), parse("use.R", "WWWusage()\n"));
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().any(|d| d.code == "RY070"),
        "no function anywhere keeps the dataset call error: {all:?}"
    );
}

#[test]
fn cross_file_helper_application_stays_silent() {
    // Issue #479: the guard-helper registry is file-local, so a helper
    // defined in one file never arms a guard in another -- the
    // diagnostic could not point at the helper's own span without
    // misattributing a foreign byte range to the consuming file.
    let mut project = Project::new();
    project.add_file(
        "helpers.R".to_string(),
        parse(
            "helpers.R",
            "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\n",
        ),
    );
    project.add_file(
        "consumer.R".to_string(),
        parse(
            "consumer.R",
            "f <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n",
        ),
    );
    let all: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        all.iter().all(|d| d.code != "RY110"),
        "cross-file helper application must stay silent: {all:?}"
    );
}

/// A project method for a generic the scalar proof relies on blocks the
/// proof. Defining or removing it in another file must update RY130
/// identically in warm and cold checks.
#[test]
fn scalar_fact_follows_project_method_edits_warm_and_cold() {
    let consumer = "f <- function(x) { stopifnot(is.null(x) || length(x) == 1L); if (is.null(x) || x == 1L) TRUE else FALSE }\n";
    let consumer_warns = |diagnostics: &[(String, Vec<ry_checker::Diagnostic>)]| {
        diagnostics.iter().any(|(path, diagnostics)| {
            path == "consumer.R" && diagnostics.iter().any(|d| d.code == "RY130")
        })
    };
    let unrelated = "unrelated <- function(x) 1L\n";
    for (route, defined) in [
        ("S3 length", "length.foo <- function(x) 1L\n"),
        ("S4 length", "setMethod('length', 'foo', function(x) 1L)\n"),
        ("S3 comparison", "`==.foo` <- function(e1, e2) TRUE\n"),
    ] {
        for (before, after) in [(defined, unrelated), (unrelated, defined)] {
            let mut warm = callback_project(&[("helper.R", before), ("consumer.R", consumer)]);
            assert_eq!(
                consumer_warns(&warm.check_incremental()),
                before == defined,
                "{route}: {before}"
            );
            warm.update_file("helper.R".into(), Arc::new(parse("helper.R", after)));
            let edited = warm.check_incremental();
            let cold = callback_project(&[("helper.R", after), ("consumer.R", consumer)]).check();
            assert_eq!(edited, cold, "{route}: warm and cold checks differ");
            assert_eq!(
                consumer_warns(&edited),
                after == defined,
                "{route}: {after}"
            );
        }
    }
}

type Files<'a> = &'a [(&'a str, &'a str)];

enum Edit {
    Update(&'static str, &'static str),
    Remove(&'static str),
    Reorder(&'static [&'static str]),
}

/// Every check mode transition must agree with a fresh cold project after
/// removals, renames, shadowing flips, reorders, and bounded fixpoints.
/// Reference capture also forces every file through emission, so the
/// facts are compared in full.
#[test]
fn check_mode_transitions_match_fresh_projects() {
    const PAIR: Files<'static> = &[
        ("leaf.R", "leaf <- function() 1L"),
        ("caller.R", "caller <- function() leaf()\nx <- caller()"),
    ];
    const GONE: Files<'static> = &[
        ("gone.R", "f <- function() 1L"),
        ("keep.R", "g <- function() 2L"),
    ];
    let chain: String = (0..12)
        .map(|index| match index {
            11 => "f11 <- function() 1L\n".to_string(),
            _ => format!("f{index:02} <- function() f{:02}()\n", index + 1),
        })
        .collect();
    let reversed_chain: String = (2..=12)
        .map(|index| format!("a{index:02} <- function() a{:02}()\n", index - 1))
        .collect();
    let cases: &[(Files<'_>, &[Edit])] = &[
        (
            PAIR,
            &[
                Edit::Update("leaf.R", "leaf <- function() 2L"),
                Edit::Update("leaf.R", "leaf <- function() 'changed'"),
                Edit::Update("leaf.R", "renamed <- function() 2L"),
            ],
        ),
        (
            PAIR,
            &[Edit::Update(
                "leaf.R",
                "library(stats)\nleaf <- function() 1L",
            )],
        ),
        (
            &[
                ("leaf.R", "leaf <- function(x) x"),
                ("caller.R", "caller <- function() leaf(x = 1L)"),
            ],
            &[
                Edit::Update("leaf.R", "leaf <- function(y) y"),
                Edit::Update("leaf.R", "other <- function() 1L"),
            ],
        ),
        (GONE, &[Edit::Remove("gone.R")]),
        (GONE, &[Edit::Update("gone.R", "renamed <- function() 3L")]),
        (
            &[
                ("early.R", "f <- function() 1L"),
                ("late.R", "f <- function() 2L"),
                ("use.R", "x <- f() + 1L"),
            ],
            &[Edit::Remove("late.R")],
        ),
        (
            &[
                ("use.R", "x <- f() + 1L"),
                ("z.R", "f <- function() 1L"),
                ("a.R", "f <- function() 'str'"),
            ],
            &[Edit::Reorder(&["a.R", "use.R", "z.R"])],
        ),
        (
            &[("a.R", "f <- function() 1L"), ("b.R", "g <- function() 2L")],
            &[Edit::Reorder(&["b.R", "a.R"])],
        ),
        (
            &[
                ("leaves.R", "b <- function() 1L\nc <- function() 2L"),
                ("caller.R", "a <- function() b() + c()"),
            ],
            &[Edit::Update(
                "leaves.R",
                "b <- function() 'new'\nc <- function() 'value'",
            )],
        ),
        (
            &[("chain.R", chain.as_str())],
            &[Edit::Update("chain.R", "f11 <- function() 'x'")],
        ),
        (
            &[
                ("leaf.R", "a01 <- function() 1L"),
                ("chain.R", reversed_chain.as_str()),
                ("use.R", "z <- a12() + 1L"),
            ],
            &[
                Edit::Update("leaf.R", "a01 <- function() 'x'"),
                Edit::Update("leaf.R", "a01 <- function() a12()"),
            ],
        ),
        (
            &[
                ("rec.R", "f <- function(n) if (n == 0L) 1L else g(n - 1L)"),
                ("g.R", "g <- function(n) f(n)"),
                ("use.R", "x <- f(1L) + 1L\ny <- g(2L) + 1L"),
            ],
            &[
                Edit::Update(
                    "rec.R",
                    "f <- function(n) if (n == 0L) 'oops' else g(n - 1L)",
                ),
                Edit::Update("rec.R", "f <- function(n) g(n - 1L)"),
                Edit::Update("g.R", "g <- function(n) 2L"),
            ],
        ),
    ];

    fn checked(project: &mut Project, cold: bool, capture: bool) -> String {
        let diagnostics = if cold {
            project.check()
        } else {
            project.check_incremental()
        };
        if capture {
            format!("{diagnostics:?}\n{:?}", project.take_reference_facts())
        } else {
            format!("{diagnostics:?}")
        }
    }

    fn fresh(files: &[(String, String)], capture: bool) -> String {
        let mut project = Project::new();
        if capture {
            project.enable_reference_capture();
        }
        for (path, source) in files {
            project.add_file(path.clone(), parse(path, source));
        }
        checked(&mut project, true, capture)
    }

    for (index, (initial, edits)) in cases.iter().enumerate() {
        for initial_cold in [false, true] {
            for next_cold in [false, true] {
                for capture in [false, true] {
                    let context =
                        format!("case {index}, cold {initial_cold}/{next_cold}, capture {capture}");
                    let mut files: Vec<(String, String)> = initial
                        .iter()
                        .map(|(path, source)| (path.to_string(), source.to_string()))
                        .collect();
                    let mut project = Project::new();
                    if capture {
                        project.enable_reference_capture();
                    }
                    for (path, source) in &files {
                        project.add_file(path.clone(), parse(path, source));
                    }
                    assert_eq!(
                        checked(&mut project, initial_cold, capture),
                        fresh(&files, capture),
                        "{context}: initial"
                    );
                    for edit in *edits {
                        match edit {
                            Edit::Update(path, source) => {
                                project
                                    .update_file(path.to_string(), Arc::new(parse(path, source)));
                                files.iter_mut().find(|(p, _)| p == path).unwrap().1 =
                                    source.to_string();
                            }
                            Edit::Remove(path) => {
                                project.remove_file(path);
                                files.retain(|(p, _)| p != path);
                            }
                            Edit::Reorder(order) => {
                                let order: Vec<String> =
                                    order.iter().map(|path| path.to_string()).collect();
                                project.reorder_files(&order);
                                files.sort_by_key(|(p, _)| order.iter().position(|o| o == p));
                            }
                        }
                        assert_eq!(
                            checked(&mut project, next_cold, capture),
                            fresh(&files, capture),
                            "{context}: after edit"
                        );
                    }
                }
            }
        }
    }
}

/// #646: a `load()` anywhere in the project may install any global binding,
/// so call contracts switch off project-wide; removing it switches them back
/// on, and the warm check must agree with a cold one both ways.
#[test]
fn binding_installer_toggle_matches_cold() {
    let files = |loader: &str| {
        let mut project = Project::new();
        project.add_file("f.R".to_string(), parse("f.R", "f <- function(x) x + 1L\n"));
        project.add_file(
            "caller.R".to_string(),
            parse("caller.R", "g <- function() f('a')\n"),
        );
        project.add_file("loader.R".to_string(), parse("loader.R", loader));
        project
    };
    let contract_errors = |diagnostics: &[(String, Vec<ry_checker::Diagnostic>)]| {
        diagnostics
            .iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .filter(|diagnostic| diagnostic.code == "RY092")
            .count()
    };
    let mut warm = files("x <- 1L\n");
    assert_eq!(contract_errors(&warm.check_incremental()), 1);
    for loader in ["load('p.RData')\n", "x <- 1L\n"] {
        warm.update_file("loader.R".to_string(), Arc::new(parse("loader.R", loader)));
        let incremental = warm.check_incremental();
        assert_eq!(incremental, files(loader).check(), "{loader}");
        assert_eq!(
            contract_errors(&incremental),
            usize::from(!loader.starts_with("load")),
            "{loader}"
        );
    }
}

/// #696: a flat `else if` chain nests one level per arm in the syntax tree,
/// but it neither trips the nesting limit nor overflows a 2 MiB worker stack
/// in the walks that recurse once per arm: statement, value, and trailing
/// return positions, value chains nested in a braced `else`, a value chain
/// whose arms all diverge, deep conditions and a deep last arm, and a last
/// arm whose `then` nests deep in statement position, plain or diverging,
/// and a chain whose arms all rebind the same name.
#[test]
fn long_else_if_chain_is_checked_on_a_small_stack() {
    let chain = |indent: &str| {
        let mut chain = format!("if (what == \"a0\") {{\n{indent}  0L\n");
        for arm in 1..1000 {
            chain.push_str(&format!(
                "{indent}}} else if (what == \"a{arm}\") {{\n{indent}  {arm}L\n"
            ));
        }
        chain + &format!("{indent}}}\n")
    };
    let nested = |tail: String| format!("{}{{ z <- {tail}; z }}", "if (x) 0L else ".repeat(499));
    let later = "later <- function() undefined_thing + 1\n";
    let sources = [
        format!(
            "statement <- function(what) {{\n  {}  NULL\n}}\n\
             trailing <- function(what) {{\n  {}}}\n\
             value <- function(what) {{\n  x <- {}  x\n}}\n{later}",
            chain("  "),
            chain("  "),
            chain("  "),
        ),
        format!(
            "f <- function(x) {{ v <- {}; v }}\n{later}",
            nested(nested("0L".to_string()))
        ),
        format!(
            "f <- function(x) {{ v <- {}stop(\"last\"); v }}\n{later}",
            "if (x) stop(\"branch\") else ".repeat(999)
        ),
        format!(
            "f <- function(x) {{ {}{{ y <- {}x; y }} }}\n{later}",
            format!("if ({}x{}) 0L else ", "(".repeat(100), ")".repeat(100)).repeat(999),
            "-".repeat(100),
        ),
        format!(
            "f <- function(x) {{\n  {}if (x) {}0L{}\n}}\n{later}",
            "if (x) 0L else ".repeat(999),
            "{ if (x) ".repeat(57),
            " }".repeat(57),
        ),
        format!(
            "f <- function(x) {{\n  {}if (x) {}stop(\"t\") else stop(\"e\"){}\n}}\n{later}",
            "if (x) stop(\"b\") else ".repeat(999),
            "{ if (x) ".repeat(57),
            " } else stop(\"e\")".repeat(57),
        ),
        format!(
            "f <- function(x) {{\n  {}y <- 0L\n  y\n}}\n{later}",
            "if (x) y <- 1L else ".repeat(999),
        ),
    ];
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            for source in sources {
                let mut project = Project::new();
                project.add_file("chain.R".to_string(), parse("chain.R", &source));
                // Some sources nest deeper than R's 50-slot context stack,
                // which R rejects and ry reports as RY000 (#841). This test
                // is about the checker's own stack, so compare only the
                // semantic findings.
                let codes: Vec<_> = project
                    .check()
                    .into_iter()
                    .flat_map(|(_, diagnostics)| diagnostics)
                    .map(|diagnostic| diagnostic.code)
                    .filter(|code| *code != "RY000")
                    .collect();
                assert_eq!(codes, ["RY010"]);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// #887: argument and parameter lists do not count toward the nesting
/// limit, so calls and subsets nest about three times deeper than before.
/// The deepest forms the limit admits are still checked, in a debug build,
/// on a 1 MiB stack (the Windows main thread, #871).
#[test]
fn deepest_admitted_calls_and_subsets_are_checked_on_a_small_stack() {
    let nest =
        |open: &str, close: &str, n: usize| format!("{}1{}", open.repeat(n), close.repeat(n));
    let sources = [
        nest("f(", ")", 120),
        nest("f(a = ", ")", 120),
        nest("x[", "]", 120),
        nest("x[[", "]]", 120),
        nest("x$a$b(", ")", 120),
        nest("base::identity(", ")", 120),
        nest("list(a = ", ")", 120),
        nest("function(a = ", ") 1", 120),
        format!("g <- function(x) {{ y <- {}; y }}", nest("f(x, ", ")", 110)),
        format!("g <- function(x) {{ y <- {}; y }}", nest("(", ")", 110)),
    ];
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            for source in sources {
                // An RY010 here shows the whole file was checked.
                let source = format!("{source}\nlater <- function() undefined_later\n");
                let file = parse("deep.R", &source);
                assert!(file.parse_errors.is_empty(), "{source}");
                let mut project = Project::new();
                project.add_file("deep.R".to_string(), file);
                let codes: Vec<_> = project
                    .check()
                    .into_iter()
                    .flat_map(|(_, diagnostics)| diagnostics)
                    .map(|diagnostic| diagnostic.code)
                    .collect();
                // Past 49 brackets R rejects these too, which RY000 reports
                // without stopping the checker (#841); stack use is the point.
                assert!(codes.contains(&"RY010"), "{source}: {codes:?}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn on_load_block_assignments_are_package_bindings() {
    // rlang's `on_load()` and package-local copies of it evaluate their
    // argument in the namespace when `.onLoad()` runs (#691). An installed
    // package runs an `evalqOnLoad()` block in a child of its namespace,
    // and an `env` argument, a loop binder (possibly never bound), a nested
    // block, or another call proves nothing, so those reads stay unbound.
    let mut project = Project::new();
    project.add_file(
        "hooks.R".to_string(),
        parse(
            "hooks.R",
            "on_load({\n  IS_LOCAL_PKG <- exists(\".__DEVTOOLS__\")\n  `HOOK NAME` <- 1\n})\n\
             rlang::on_load(HAS_CLI <- TRUE)\n\
             on_load(expr = NAMED <- TRUE)\n\
             evalqOnLoad({\n  LOG <- new.env()\n})\n\
             on_load(ELSEWHERE <- 1, env = globalenv())\n\
             on_load({\n  for (LOOPED in seq_len(0)) NULL\n})\n\
             on_load(local({\n  NESTED <- 1\n}))\n\
             register({\n  REGISTERED <- 1\n})\n",
        ),
    );
    project.add_file(
        "use.R".to_string(),
        parse(
            "use.R",
            "is_local <- function() if (IS_LOCAL_PKG) \"local\" else \"installed\"\n\
             has_cli <- function() list(HAS_CLI, NAMED, `HOOK NAME`)\n\
             reads <- function() list(LOG, ELSEWHERE, LOOPED, NESTED, REGISTERED)\n",
        ),
    );
    let unbound: Vec<_> = project
        .check()
        .into_iter()
        .filter(|(path, _)| path == "use.R")
        .flat_map(|(_, diagnostics)| diagnostics)
        .filter(|diagnostic| diagnostic.code == "RY010")
        .map(|diagnostic| diagnostic.message)
        .collect();
    assert_eq!(
        unbound,
        ["LOG", "ELSEWHERE", "LOOPED", "NESTED", "REGISTERED"]
            .map(|name| format!("variable `{name}` is not bound in this scope")),
    );
}

#[test]
fn on_load_block_lazy_assignments_are_package_bindings() {
    // rlang's `name %<~% expr` in an `on_load()` block binds `name` in the
    // namespace to a promise (pkgload's lazy imports). A direct `if`/`else`
    // binds a name both arms bind; one arm, or a nested block, proves nothing.
    let unbound = unbound_beside_module(
        "on_load({\n  desc_desc %<~% desc::desc\n  rlang::`%<~%`(QUALIFIED, 1)\n\
           if (a) {\n    BOTH %<~% 1\n    THEN_ONLY <- 1\n  } else {\n    BOTH <- 2\n  }\n\
           if (a) CHAIN <- 1 else if (b) CHAIN <- 2 else CHAIN %<~% 3\n\
           if (a) NO_ELSE <- 1\n})\n\
         on_load(SINGLE %<~% 1)\n\
         on_load(local({\n  NESTED %<~% 1\n}))\n",
        "force_deps <- function() {\n\
           list(desc_desc, QUALIFIED, SINGLE, BOTH, CHAIN, THEN_ONLY, NO_ELSE, NESTED)\n}\n",
    );
    assert_eq!(
        unbound,
        ["THEN_ONLY", "NO_ELSE", "NESTED"]
            .map(|name| format!("variable `{name}` is not bound in this scope")),
    );
}

// RY010 messages for `use.R` after checking `module.R` beside it.
fn unbound_beside_module(module: &str, use_src: &str) -> Vec<String> {
    let mut project = Project::new();
    project.add_file("module.R".to_string(), parse("module.R", module));
    project.add_file("use.R".to_string(), parse("use.R", use_src));
    project
        .check()
        .into_iter()
        .filter(|(path, _)| path == "use.R")
        .flat_map(|(_, diagnostics)| diagnostics)
        .filter(|diagnostic| diagnostic.code == "RY010")
        .map(|diagnostic| diagnostic.message)
        .collect()
}

#[test]
fn rcpp_load_module_binds_its_objects_in_the_namespace() {
    // `Rcpp::loadModule(module, what)` assigns module objects into the
    // package namespace (#704). `what = TRUE` binds every object the C++
    // module declares, which ry cannot list; a literal `what` binds exactly
    // those names, under their `names()` where given.
    let unbound = |name: &str| format!("variable `{name}` is not bound in this scope");
    let reads = "new_raster <- function() SpatRaster$new()\n";
    // A function's own variable read before it is bound stays unbound.
    let read_early = "g <- function(v) {\n  head <- v[seq_len(n)]\n  n <- 2\n  head\n}\n";
    for module in [
        "loadModule(\"spat\", TRUE)\n",
        "Rcpp::loadModule(\"spat\", what = TRUE)\n",
        "f <- function(what) loadModule(\"spat\", what = what)\n",
        "loadModule(\"spat\", TRUE, env = topenv(parent.frame()))\n",
        "loadModule(\"spat\", TRUE, env = environment())\n",
        "f <- function() loadModule(\"spat\", TRUE, env = topenv())\n",
        ".onLoad <- function(libname, pkgname) {\n  loadModule(\"spat\", TRUE, env = asNamespace(pkgname))\n}\n",
        "loadModule(\"spat\", TRUE, env = base::getNamespace(\"rcpppkg\"))\n",
        "loadModule(\"spat\", TRUE, env = base::topenv(base::parent.frame()))\n",
    ] {
        assert_eq!(unbound_beside_module(module, reads), Vec::<String>::new());
        assert_eq!(unbound_beside_module(module, read_early), [unbound("n")]);
    }
    // Another function's own `SpatRaster` does not hide the module's.
    assert_eq!(
        unbound_beside_module(
            "loadModule(\"spat\", TRUE)\n",
            "g <- function() {\n  SpatRaster <- 1\n}\nnew_raster <- function() SpatRaster$new()\n",
        ),
        Vec::<String>::new(),
    );
    assert_eq!(
        unbound_beside_module(
            "loadModule(\"spat\", c(\"SpatRaster\", Vec = \"SpatVector\"))\n",
            "reads <- function() list(SpatRaster, Vec, SpatVector, SpatRastr)\n",
        ),
        ["SpatVector", "SpatRastr"].map(unbound),
    );
    assert_eq!(
        unbound_beside_module(
            "loadModule(\"spat\", \"SpatRaster\")\n",
            "reads <- function() list(SpatRaster, SpatVector)\n",
        ),
        [unbound("SpatVector")],
    );
    // Without `what`, only the module itself loads; another `env` gets the
    // objects instead of the namespace; without loadModule, nothing.
    for module in [
        "loadModule(\"spat\")\n",
        "loadModule(\"spat\", what = NULL)\n",
        "f <- function() loadModule(\"spat\", TRUE, env = environment())\n",
        "Rcpp::loadModule(\"spat\", TRUE, env = new.env())\n",
        "loadModule(\"spat\", c(\"SpatRaster\"), FALSE, other_env)\n",
        "x <- 1\n",
    ] {
        assert_eq!(
            unbound_beside_module(module, reads),
            [unbound("SpatRaster")]
        );
    }
}

#[test]
fn rcpp_load_module_true_binds_the_names_declared_in_src() {
    // With `what = TRUE`, the package's own `RCPP_MODULE(mod) { ... }`
    // lists exactly the objects Rcpp binds, so a typo still fires. A module
    // ry cannot find or read keeps every name open.
    let unbound = |name: &str| format!("variable `{name}` is not bound in this scope");
    let check = |load: &str, cpp: &str| -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("R")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("DESCRIPTION"),
            "Package: rcpppkg\nVersion: 0.0.0\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/mod.cpp"), cpp).unwrap();
        let mut project = Project::new();
        let files: Vec<_> = [
            ("zzz.R", load),
            ("use.R", "reads <- function() list(Foo, twice, Fooo)\n"),
        ]
        .into_iter()
        .map(|(name, src)| {
            let path = dir.path().join("R").join(name);
            parse(path.to_str().unwrap(), src)
        })
        .collect();
        let workspace = ry_workspace::resolve_workspace_context(
            dir.path(),
            &ry_config::Config::default(),
            files.iter().collect(),
            &Default::default(),
        )
        .unwrap();
        ry_checker::frontend::set_workspace_context(&mut project, workspace);
        for file in files {
            project.add_file(file.path.clone(), file);
        }
        project
            .check()
            .into_iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .filter(|diagnostic| diagnostic.code == "RY010")
            .map(|diagnostic| diagnostic.message)
            .collect()
    };
    // An `#ifdef` arm with balanced brackets still reads, quoted `(` aside.
    let module = "#include <Rcpp.h>\nusing namespace Rcpp;\n\
        // class_<Fooo>(\"Fooo\") stays a comment\n\
        RCPP_MODULE(mod) {\n  using namespace Rcpp;\n\
        class_<Foo>(\"Foo\")\n    .constructor<int>()\n    .method(\"size\", &Foo::size)\n\
        #ifdef EXTRA\n    .method(\"extra\", &Foo::extra, \"returns (x\")\n#endif\n  ;\n\
        Rcpp::function(\"twice\", &twice, \"doubles\");\n}\n";
    for load in [
        "loadModule(\"mod\", TRUE)\n",
        "Rcpp::loadModule(module = \"mod\", what = TRUE)\n",
    ] {
        assert_eq!(check(load, module), [unbound("Fooo")]);
    }
    // Another module or a computed module name keeps the marker.
    for load in [
        "loadModule(\"other\", TRUE)\n",
        "m <- \"mod\"\nloadModule(m, TRUE)\n",
    ] {
        assert_eq!(check(load, module), Vec::<String>::new(), "{load}");
    }
    // So does a body ry cannot read in full: a helper call may declare more,
    // an `#if` arm may close the module early, and a stray `#endif` or an
    // unterminated `#ifdef` leaves the conditional regions unknown.
    for body in [
        "class_<Foo>(\"Foo\");\n  expose_more();",
        "class_<Foo>(name);",
        "function(\"twice\", &twice), expose_more();",
        "function(\"Foo\", &foo), function(\"twice\", &twice);",
        "class_<Foo>(\"Fo\" \"o\");\n  function(\"twice\", &twice);",
        "class_<Foo>(\"Foo\");\n#if 0\n}\n#endif\n  function(\"twice\", &twice);",
        "class_<Foo>(\"Foo\");\n#endif\n  function(\"twice\", &twice);",
        "class_<Foo>(\"Foo\");\n#ifdef EXTRA\n  function(\"twice\", &twice);",
    ] {
        let cpp = format!("RCPP_MODULE(mod) {{\n  {body}\n}}\n");
        let load = "loadModule(\"mod\", TRUE)\n";
        assert_eq!(check(load, &cpp), Vec::<String>::new(), "{cpp}");
    }
}

#[test]
fn user_stub_captures_reach_collected_wrappers() {
    // A `--typeshed` stub's `captures_promise` formal must reach collection
    // (#776): a wrapper forwarding its formal there quotes it, so the
    // caller's name is not read. A stub that drops an embedded capture makes
    // the wrapper force its formal again. Swapping the stubs re-collects.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("capturepkg.json"),
        r#"{
            "schema_version": "1",
            "package": "capturepkg",
            "version": "test",
            "functions": {
                "label_of": {
                    "params": [{"name": "arg", "required": true}],
                    "eval": {"arg": "captures_promise"},
                    "return": {"mode": "character", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    // A user stub replaces its embedded package wholesale, so this `rlang`
    // drops the embedded `caller_arg()` capture.
    std::fs::write(
        dir.path().join("rlang.json"),
        r#"{
            "schema_version": "1",
            "package": "rlang",
            "version": "test",
            "functions": {
                "caller_arg": {
                    "params": [{"name": "arg", "required": true}],
                    "return": {"mode": "character", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap());
    let overridden = "library(rlang)\n\
                      qualified_rlang <- function(x) rlang::caller_arg(x)\n\
                      bare_rlang <- function(x) caller_arg(x)\n\
                      qualified_rlang(zz_rlang_qualified)\n\
                      bare_rlang(zz_rlang_bare)\n";
    let qualified = "label <- function(x) capturepkg::label_of(x)\n\
                     label(zz_wrapper)\n\
                     capturepkg::label_of(zz_direct)\n";
    // Attaching a package without a stub silences the whole file.
    let attached = "library(capturepkg)\n\
                    bare <- function(x) label_of(x)\n\
                    bare(zz_bare)\n\
                    plain <- function(x) x\n\
                    plain(zz_plain)\n";
    let mut project = Project::new();
    project.add_file("qualified.R".to_string(), parse("qualified.R", qualified));
    project.add_file("attached.R".to_string(), parse("attached.R", attached));
    project.add_file("rlang.R".to_string(), parse("rlang.R", overridden));
    let mut unbound = |stubs: &Arc<BTreeMap<String, Typeshed>>| -> Vec<(String, String)> {
        project.set_user_stubs(Arc::clone(stubs));
        project
            .check_incremental()
            .into_iter()
            .flat_map(|(path, diagnostics)| diagnostics.into_iter().map(move |d| (path.clone(), d)))
            .filter(|(_, diagnostic)| diagnostic.code == "RY010")
            .map(|(path, diagnostic)| (path, diagnostic.message))
            .collect()
    };
    let finding = |path: &str, name: &str| {
        (
            path.to_string(),
            format!("variable `{name}` is not bound in this scope"),
        )
    };
    // Without a capturepkg stub, `capturepkg::label_of()` is a callee ry
    // cannot see, so its direct argument may be quoted (#969). The project
    // wrapper `label()` still forces `zz_wrapper` at its own call.
    let embedded = vec![finding("qualified.R", "zz_wrapper")];
    let none = Arc::new(BTreeMap::new());
    assert_eq!(unbound(&none), embedded);
    assert_eq!(
        unbound(&stubs),
        vec![
            finding("attached.R", "zz_plain"),
            finding("rlang.R", "zz_rlang_qualified"),
            finding("rlang.R", "zz_rlang_bare"),
        ]
    );
    assert_eq!(unbound(&none), embedded);
}

#[test]
fn destructuring_operator_from_another_file_binds_pattern_names() {
    // rlang's `%<-%` lives in R/standalone-zeallot.R, which sorts after
    // R/cnd-abort.R where it is used (#706).
    let user = "f <- function() {\n  found <- NULL\n  c(found, other) %<-% list(TRUE, 2)\n  if (found) other\n}\n";
    let operator = "`%<-%` <- function(lhs, value) {\n  vars <- as.character(substitute(lhs)[-1])\n  for (i in seq_along(vars)) assign(vars[[i]], value[[i]], envir = parent.frame())\n}\n";
    let mut project = Project::new();
    project.add_file("R/cnd-abort.R".to_string(), parse("R/cnd-abort.R", user));
    project.add_file(
        "R/standalone-zeallot.R".to_string(),
        parse("R/standalone-zeallot.R", operator),
    );
    let user_codes = |diagnostics: Vec<(String, Vec<ry_checker::Diagnostic>)>| {
        diagnostics
            .into_iter()
            .filter(|(path, _)| path == "R/cnd-abort.R")
            .flat_map(|(_, diagnostics)| diagnostics)
            .map(|diagnostic| diagnostic.code)
            .collect::<Vec<_>>()
    };
    let before = user_codes(project.check_incremental());
    assert!(before.is_empty(), "{before:?}");

    project.update_file(
        "R/standalone-zeallot.R".to_string(),
        Arc::new(parse(
            "R/standalone-zeallot.R",
            "unrelated <- function() NULL\n",
        )),
    );
    let after = user_codes(project.check_incremental());
    assert!(after.contains(&"RY001"), "{after:?}");
}

/// #1011: once a project touches a degraded (major-version-drifted) stub,
/// incremental edits must also cross-check the audited twin incrementally
/// rather than falling back to a full workspace check on every edit.
#[test]
fn degraded_stub_incremental_audit_emits_only_affected_files() {
    let make_cold = |files: &[(&str, &str)]| {
        let mut cold = Project::new();
        cold.set_degraded_stubs(std::collections::BTreeSet::from(["dplyr".to_string()]));
        for (path, source) in files {
            cold.add_file((*path).to_string(), parse(path, source));
        }
        cold.check()
    };

    let mut sources = vec![
        ("drift.R", "x <- dplyr::n()\ny <- x + \"a\"\n"),
        ("a.R", "fa <- function() 1L + \"z\"\n"),
        ("b.R", "fb <- function() 2L\n"),
        ("leaf.R", "leaf <- function() 3L\nz <- leaf() + 1L\n"),
    ];

    let mut project = Project::new();
    project.set_degraded_stubs(std::collections::BTreeSet::from(["dplyr".to_string()]));
    for (path, source) in &sources {
        project.add_file((*path).to_string(), parse(path, source));
    }

    let first = project.check_incremental();
    assert_eq!(first, make_cold(&sources));
    // Degraded `dplyr::n()` returns `unknown`, so `x + "a"` stays silent.
    assert!(
        first
            .iter()
            .filter(|(p, _)| p == "drift.R")
            .all(|(_, diags)| diags.is_empty()),
        "degraded dplyr::n() should stay silent: {first:?}"
    );
    assert_eq!(project.emit_count, 4);
    // Only `a.R` produced a candidate diagnostic, so `audit_twin` emits only `a.R`.
    assert_eq!(project.audit_emit_count, 1);

    // Editing one unrelated leaf file must re-emit only that file in both the
    // degraded project and its audited twin.
    sources[3].1 = "leaf <- function() \"oops\"\nz <- leaf() + 1L\n";
    project.update_file(
        "leaf.R".to_string(),
        Arc::new(parse("leaf.R", sources[3].1)),
    );
    let second = project.check_incremental();
    assert_eq!(second, make_cold(&sources));
    assert!(
        second
            .iter()
            .filter(|(p, _)| p == "leaf.R")
            .flat_map(|(_, diags)| diags)
            .any(|d| d.code == "RY040"),
        "expected RY040 in edited leaf.R: {second:?}"
    );
    assert_eq!(project.emit_count, 1);
    assert_eq!(project.audit_emit_count, 1);

    // A no-op repeat incremental check re-emits nothing on either side while
    // keeping every cached finding intact.
    let noop = project.check_incremental();
    assert_eq!(noop, make_cold(&sources));
    assert_eq!(project.emit_count, 0);
    assert_eq!(project.audit_emit_count, 0);

    // Removing the last degraded call and triggering a full incremental re-emit
    // (e.g. via a loaded-package change) clears `degraded_use` and drops the
    // audit twin.
    sources[0].1 = "library(stats)\nx <- 1L\ny <- x + 1L\n";
    project.update_file(
        "drift.R".to_string(),
        Arc::new(parse("drift.R", sources[0].1)),
    );
    let third = project.check_incremental();
    assert_eq!(project.emit_count, 4);
    assert_eq!(project.audit_emit_count, 0);
    assert_eq!(third, make_cold(&sources));
}

/// #994: `typeshed-trust` degrades `base` and embedded package entries below
/// the provenance threshold, keeps `audit_twin` cost at zero on clean
/// workspaces, and bounds `audit_twin` emission to only files with findings.
#[test]
fn typeshed_trust_degrades_base_and_bounds_audit_twin() {
    // 1. Clean multi-file project touching `base::sub` (still `authored` in
    // `r-typeshed` 0.9.0): under `Audited`, `base::sub` degrades so
    // `sub("a", "b", "abc") + 1L` stays silent and `audit_twin` is never run
    // (0 audit emits).
    let mut project = Project::new();
    project.add_file(
        "a.R".to_string(),
        parse("a.R", "x <- base::sub(\"a\", \"b\", \"abc\") + 1L\n"),
    );
    project.add_file(
        "b.R".to_string(),
        parse("b.R", "y <- base::sub(\"a\", \"b\", \"abc\")\n"),
    );
    project.add_file(
        "c.R".to_string(),
        parse("c.R", "z <- base::sub(\"a\", \"b\", \"abc\")\n"),
    );
    let trusted = project.check();
    assert!(
        trusted
            .iter()
            .flat_map(|(_, d)| d)
            .any(|d| d.code == "RY040"),
        "expected RY040 when typeshed-trust is off: {trusted:?}"
    );

    project.set_typeshed_trust(Some(ry_typeshed::ProvenanceTier::Audited));
    let degraded = project.check();
    assert!(
        degraded.iter().all(|(_, d)| d.is_empty()),
        "authored base::sub should degrade under Audited trust: {degraded:?}"
    );
    assert_eq!(project.audit_emit_count, 0);

    // 2. Adding one file with an unrelated RY040 runs `audit_twin` only on that
    // single file (1 audit emit out of 4 files).
    project.add_file("bad.R".to_string(), parse("bad.R", "w <- 1L + \"z\"\n"));
    let with_finding = project.check();
    assert!(
        with_finding
            .iter()
            .filter(|(p, _)| p == "bad.R")
            .flat_map(|(_, d)| d)
            .any(|d| d.code == "RY040"),
        "{with_finding:?}"
    );
    assert_eq!(project.audit_emit_count, 1);

    // 3. Direct claim-specific degradation: `return: audited` keeps the return
    // type (`RY040` on `f() + "a"`) while degrading unaudited parameter types
    // (`f("bad")` stays quiet).
    let stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "claimpkg",
            "version": "0.1.0",
            "functions": {
                "ret_only": {
                    "params": [{"name": "x", "type": {"mode": "integer", "length": "1"}}],
                    "return": {"mode": "integer", "length": "1"},
                    "provenance": {"return": "audited"}
                },
                "authored_fn": {
                    "params": [{"name": "x", "type": {"mode": "integer", "length": "1"}}],
                    "return": {"mode": "integer", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let used = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let degraded_stub = stub
        .degraded_below_trust(ry_typeshed::ProvenanceTier::Audited, &used)
        .unwrap();
    let mut checker = ry_checker::Checker::new("claim.R");
    checker.set_user_stubs(Arc::new(std::collections::BTreeMap::from([(
        "claimpkg".to_string(),
        degraded_stub,
    )])));
    let src = parse(
        "claim.R",
        "a <- claimpkg::ret_only(\"not_int\") + \"bad\"\nb <- claimpkg::authored_fn(\"not_int\") + \"bad\"\n",
    );
    let diags = checker.check(&src);
    // `ret_only`: return type trusted -> RY040 fires; param type degraded -> no RY092.
    // `authored_fn`: both degraded -> neither RY040 nor RY092 fires.
    let codes: Vec<&str> = diags.iter().map(|d| d.code).collect();
    assert_eq!(codes, vec!["RY040"], "{diags:?}");

    // 4. Higher-order callback contract (RY080) is gated by parameter trust,
    // while return type is gated by return trust.
    let ho_stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "2",
            "package": "hopkg",
            "version": "0.1.0",
            "functions": {
                "map_int_ret_audited": {
                    "params": [".x", ".f"],
                    "return": {"mode": "integer", "length": "arg0"},
                    "provenance": {"return": "audited"},
                    "higher_order": {
                        "callback_param": ".f",
                        "callback_position": 1,
                        "callback_args": ["element_of_arg0"],
                        "callback_return_mode": "integer",
                        "result": {"kind": "vector_of", "mode": "integer", "length_arg": 0}
                    }
                }
            }
        }"#,
    )
    .unwrap();
    let ho_used = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let degraded_ho = ho_stub
        .degraded_below_trust(ry_typeshed::ProvenanceTier::Audited, &ho_used)
        .unwrap();
    let mut ho_checker = ry_checker::Checker::new("ho.R");
    ho_checker.set_user_stubs(Arc::new(std::collections::BTreeMap::from([(
        "hopkg".to_string(),
        degraded_ho,
    )])));
    let ho_src = parse(
        "ho.R",
        "r <- hopkg::map_int_ret_audited(1:3, function(x) \"bad\")\ny <- r + \"bad\"\n",
    );
    let ho_diags = ho_checker.check(&ho_src);
    // Callback return-mode contract is degraded (no RY080), while the audited
    // integer return type still triggers RY040 on `r + "bad"`.
    let ho_codes: Vec<&str> = ho_diags.iter().map(|d| d.code).collect();
    assert_eq!(ho_codes, vec!["RY040"], "{ho_diags:?}");
}
