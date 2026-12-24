//! Multi-file project tests. Verifies that functions and S3 methods
//! defined in one file are visible when checking another file in the
//! same project.

use ry_checker::Project;
use ry_core::RParser;
use ry_typeshed::{Typeshed, load_package};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

fn parse(path: &str, src: &str) -> ry_core::SourceFile {
    let mut p = RParser::new().unwrap();
    p.parse(path, src).unwrap()
}

fn callback_project(sources: &[(&str, &str)]) -> Project {
    let mut project = Project::new();
    for &(path, source) in sources {
        project.add_file(path.into(), parse(path, source));
    }
    project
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
