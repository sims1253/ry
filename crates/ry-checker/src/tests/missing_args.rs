use super::*;

#[test]
fn missing_actuals_still_occupy_their_formals() {
    let file = parse_file("test.R", "f(, second=2L, 3L)");
    let [Stmt::Expr(Expr::Call { args, .. })] = file.stmts.as_slice() else {
        panic!("{:?}", file.stmts)
    };
    let matched = crate::infer::match_arguments(&["first", "second", "third"], args);
    assert_eq!(matched.param_for_arg, vec![Some(0), Some(1), Some(2)]);
    assert!(matches!(args[0].value, Expr::Missing(_)));
}

#[test]
fn missing_values_cannot_prove_constructor_payloads_or_closed_records() {
    let (_, scope) =
        check_with_scope("x <- structure(.Data=, class='widget'); y <- list(a=, b=1L)");
    assert_eq!(scope.get("x").unwrap().mode, Mode::Opaque);
    assert!(!scope.get("x").unwrap().class.contains("widget"));
    assert!(!scope.get("y").unwrap().columns.as_ref().unwrap().complete);
}

#[test]
fn preserved_empty_row_index_still_selects_the_column() {
    let (_, scope) = check_with_scope(
        "d <- data.frame(value=1L, other='x'); x <- d[, 'value']; y <- d[, 'other']",
    );
    assert_eq!(scope.get("x").unwrap().mode, Mode::Integer);
    assert_eq!(scope.get("y").unwrap().mode, Mode::Character);
}

#[test]
fn omitted_actual_does_not_turn_invalid_arity_into_a_forcing_contract() {
    // R rejects the extra actual before identity can force x. Dropping the
    // omitted first slot incorrectly made this look like identity(x).
    let diagnostics = check("f <- function(x=x) base::identity(, x)");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY098"),
        "{diagnostics:?}"
    );
}

#[test]
fn omitted_payload_cannot_borrow_the_next_actuals_type() {
    let (_, scope) = check_with_scope("out <- base::identity(, 1L)");
    assert_eq!(scope.get("out").unwrap().mode, Mode::Opaque);
    let diagnostics = check("Filter()");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY091"),
        "{diagnostics:?}"
    );
}

#[test]
fn required_missing_actuals_are_unfilled_but_optional_defaults_remain_valid() {
    for source in ["Filter()", "Filter(, x=1L)", "Filter(f=, x=1L)"] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
    let diagnostics = check("round(1.25, digits=)");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY091"),
        "{diagnostics:?}"
    );
}

#[test]
fn duplicate_payload_names_cannot_lend_constructor_facts() {
    let (_, scope) = check_with_scope("out <- structure(.Data=, .Data=1L, class='widget')");
    assert_eq!(scope.get("out").unwrap().mode, Mode::Opaque);
    assert!(!scope.get("out").unwrap().class.contains("widget"));
}

#[test]
fn omitted_initializer_actual_cannot_prove_an_s4_instance() {
    let (_, scope) = check_with_scope(
        "methods::setClass('Widget', slots=c(value='integer')); out <- methods::new('Widget', value=)",
    );
    assert_eq!(scope.get("out").unwrap().mode, Mode::Opaque);
    assert!(!scope.get("out").unwrap().class.contains("Widget"));
}

#[test]
fn printf_arity_counts_supplied_values_without_shifting_format_references() {
    for source in [
        "sprintf('%d %d', , 1L)",
        "sprintf('%d %d', 1L, )",
        "gettextf('%d %d', , 1L)",
    ] {
        let diagnostics = check(source);
        let diagnostic = diagnostics
            .iter()
            .find(|d| d.code == "RY094")
            .unwrap_or_else(|| panic!("{source}: {diagnostics:?}"));
        assert!(
            diagnostic.message.contains("but 1 provided"),
            "{diagnostic:?}"
        );
    }
    // Positional references and star widths have never been part of the
    // count-only contract. One ordinary conversion still has one supplied
    // value despite an extra empty slot; diagnosing that slot is separate.
    for source in [
        "sprintf('%2$d', , 1L)",
        "sprintf('%1$d', , 1L)",
        "sprintf('%*d', , 1L)",
        "sprintf('%d', 1L, )",
        "sprintf('%d %d', 1L, 2L)",
    ] {
        let diagnostics = check(source);
        assert!(
            !diagnostics.iter().any(|d| d.code == "RY094"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn forwarded_dots_can_supply_required_arguments() {
    for source in [
        "f <- function(...) base::attr(..., exact = TRUE)",
        "f <- function(...) gsub(..., ignore.case = TRUE)",
        "f <- function(x, ...) gsub(x = x, ...)",
        "target <- function(x, y) x + y; f <- function(...) target(...)",
        "target <- function(x, y) x + y; f <- function(...) target(tag = ...)",
        "target <- function(x, y) x + y; f <- function(...) target(`...`)",
        "target <- function(xyz, y) xyz + y; f <- function(...) target(xyz = ..., x = 1L)",
        "target <- function(alpha, alpine) alpha + alpine; f <- function(...) target(al = 1L, ...)",
        "target <- function(alpha, alpine) alpha + alpine; f <- function(...) target(`al` = 1L, ...)",
        "target <- function(alpha, alpine) alpha + alpine; f <- function(...) target('al' = 1L, ...)",
        "target <- function(x, y) x + y; f <- function(...) target(..., ...)",
        "target <- function(x, y = 2L) x + y; f <- function(...) target(, ...); f(x = 1L)",
        "target <- function(x = 1L, y) x + y; f <- function(...) target(..., ); f(y = 2L)",
        "target <- function(x, ...) x; f <- function(...) target(..., ); f(1L)",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics
                .iter()
                .all(|d| d.code != "RY091" && d.code != "RY090"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn forwarding_retains_explicit_named_holes_and_other_argument_checks() {
    for source in [
        "target <- function(x, y) x + y; f <- function(...) target(x = , ...)",
        "f <- function(...) gsub(replacement = , ...)",
        "target <- function(x, y) x + y; f <- function(...) target(x = ..., x = )",
        "target <- function(x, y) x + y; f <- function(...) target(`x` = , ...)",
        "target <- function(x, y) x + y; f <- function(...) target('x' = , ...)",
        "target <- function(x, y) x + y; f <- function(...) target((...))",
        "target <- function(x, y) x + y; f <- function(...) target((`...`))",
        "gsub('a')",
        "f <- function(...) gsub(list(...))",
        "f <- function(...) gsub(quote(...))",
        "gsub('...')",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
    let diagnostics =
        check("target <- function(x, y) x + y; f <- function(...) target(typo = 1L, ...)");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY090"),
        "{diagnostics:?}"
    );
}

#[test]
fn compound_missing_guard_suppresses_false_positive_ry091() {
    for source in [
        // KernSmooth::locpoly-style reproduction (#1030)
        "f <- function(x, range.x, binned = FALSE) { if (missing(range.x) && !binned) { range.x <- range(x) }; range.x }; f(1:10)",
        // Reversed conjunct order
        "f <- function(x, range.x, binned = FALSE) { if (!binned && missing(range.x)) { range.x <- range(x) }; range.x }; f(1:10)",
        // Nested && chains and parenthesized subexpressions
        "f <- function(x, range.x, a = TRUE, binned = FALSE) { if (a && (missing(range.x) && !binned)) { range.x <- range(x) }; range.x }; f(1:10)",
        "f <- function(x, range.x, a = TRUE, binned = FALSE) { if ((a && missing(range.x)) && !binned) { range.x <- range(x) }; range.x }; f(1:10)",
        // Early return in the then branch
        "f <- function(x, range.x, binned = FALSE) { if (missing(range.x) && !binned) { return(0) }; range.x }; f(1:10)",
        // Preceding compound missing guard that does not bind
        "f <- function(x, range.x, binned = FALSE) { if (missing(range.x) && binned) stop('need range.x'); if (missing(range.x) && !binned) { range.x <- range(x) }; range.x }; f(1:10)",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn compound_missing_guard_negative_controls_still_emit_ry091() {
    for source in [
        // Guard does not initialize or exit
        "f <- function(x, range.x, binned = FALSE) { if (missing(range.x) && !binned) { message('missing') }; range.x }; f(1:10)",
        // Negated missing() in conjunction cannot take the then branch when omitted
        "f <- function(x, range.x, binned = FALSE) { if (!missing(range.x) && !binned) { range.x <- range(x) }; range.x }; f(1:10)",
        "f <- function(x, range.x, binned = FALSE) { if (!binned && !missing(range.x)) { range.x <- range(x) }; range.x }; f(1:10)",
        // Negated missing() guarding an early return cannot exit when omitted
        "f <- function(x, range.x, binned = FALSE) { if (!missing(range.x) && !binned) { return(0) }; range.x }; f(1:10)",
        "f <- function(x, range.x) { if (!missing(range.x)) { return(0) }; range.x }; f(1:10)",
        // Sibling conjunct forces the omitted formal
        "f <- function(x, range.x) { if (missing(range.x) && is.null(range.x)) { range.x <- range(x) }; range.x }; f(1:10)",
        "f <- function(x, range.x) { if (is.null(range.x) && missing(range.x)) { range.x <- range(x) }; range.x }; f(1:10)",
        "f <- function(x, range.x) { if (missing(range.x) && range.x) { return(0) }; range.x }; f(1:10)",
        "f <- function(x, range.x, flag = TRUE) { if ((missing(range.x) && flag) && range.x) { return(0) }; range.x }; f(1:10)",
        // Literal FALSE conjunct makes the then branch unreachable
        "f <- function(x, range.x) { if (missing(range.x) && FALSE) { range.x <- range(x) }; range.x }; f(1:10)",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn masked_return_does_not_force_formal_or_emit_ry091() {
    for source in [
        // Issue #1007 reproduction: top-level project binding masks `return`
        "return <- function(value) 1L; f <- function(x) { return(x); 2L }; f()",
        // Project binding installed after `f`
        "f <- function(x) { return(x); 2L }; return <- function(value) 1L; f()",
        // Backquoted project binding and call head
        "`return` <- function(value) 1L; f <- function(x) { `return`(x); 2L }; f()",
        // Non-literal top-level alias masks `return`
        "noop <- function(value) 1L; return <- noop; f <- function(x) { return(x); 2L }; f()",
        // Parameter named `return` masks bare `return`
        "f <- function(x, return) { return(x); 2L }; f(return = function(value) 1L)",
        // Local binding inside the function body masks bare `return`
        "f <- function(x) { return <- function(value) 1L; return(x); 2L }; f()",
        // Conditional local binding may mask bare `return`
        "f <- function(x, flag = TRUE) { if (flag) return <- function(value) 1L; return(x); 2L }; f()",
        // Late-bound project `return` with early-return guard must not claim fall-through
        "f <- function(x) { if (missing(x)) return(0L); x + 1L }; f(); return <- function(value) 1L",
        // Superassigned `return` may mask bare `return`
        "install <- function() return <<- function(value) 1L; f <- function(x) { return(x); 2L }; install(); f()",
        // Forced default installing a local `return` binding masks bare `return`
        "f <- function(x, prep = (return <- function(value) 1L)) { force(prep); return(x); 2L }; f()",
        // Top-level `for` binder masks bare `return`
        "for (return in list(function(value) 1L)) {}; f <- function(x) { return(x); 2L }; f()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn masked_return_across_project_files_and_namespace_imports() {
    // Cross-file masking in a multi-file Project: file A defines `f`, file B binds `return`.
    let mut project = Project::new();
    project.add_file(
        "a.R".into(),
        parse_file("a.R", "f <- function(x) { return(x); 2L }"),
    );
    project.add_file(
        "b.R".into(),
        parse_file("b.R", "return <- function(value) 1L\nf()"),
    );
    let diagnostics = project.check();
    assert!(
        diagnostics
            .iter()
            .flat_map(|(_, diags)| diags)
            .all(|d| d.code != "RY091"),
        "cross-file masked return: {diagnostics:?}"
    );

    // Removing the masking binding incrementally restores RY091.
    project.update_file("b.R".into(), Arc::new(parse_file("b.R", "f()")));
    let diagnostics = project.check_incremental();
    assert!(
        diagnostics
            .iter()
            .flat_map(|(_, diags)| diags)
            .any(|d| d.code == "RY091"),
        "expected RY091 after unmasking return: {diagnostics:?}"
    );

    // NAMESPACE `importFrom(otherpkg, return)` masks bare `return`.
    let mut imported = Checker::new("pkg.R");
    imported.set_imported_from(HashMap::from([("return".into(), "otherpkg".into())]));
    let file = parse_file("pkg.R", "f <- function(x) { return(x); 2L }; f()");
    let diagnostics = imported.check(&file);
    assert!(
        diagnostics.iter().all(|d| d.code != "RY091"),
        "importFrom(otherpkg, return): {diagnostics:?}"
    );

    // NAMESPACE `importFrom(base, return)` does NOT mask `return`.
    let mut base_imported = Checker::new("base_pkg.R");
    base_imported.set_imported_from(HashMap::from([("return".into(), "base".into())]));
    let diagnostics = base_imported.check(&file);
    assert!(
        diagnostics.iter().any(|d| d.code == "RY091"),
        "importFrom(base, return) should still emit RY091: {diagnostics:?}"
    );

    // Package file with `importFrom(otherpkg, return)` keeps `f()` unforced
    // even when called from an outside file (e.g. a test file).
    let mut pkg = Project::new();
    pkg.add_file(
        "R/a.R".into(),
        parse_file("R/a.R", "f <- function(x) { return(x); 2L }"),
    );
    pkg.add_file(
        "tests/testthat/test-a.R".into(),
        parse_file("tests/testthat/test-a.R", "f()"),
    );
    pkg.set_package_facts(HashMap::from([(
        "R/a.R".into(),
        ry_workspace::PackageFacts {
            source_package: Some("mypkg".into()),
            ..Default::default()
        },
    )]));
    pkg.set_imported_from(HashMap::from([(
        "R/a.R".into(),
        HashMap::from([("return".into(), "otherpkg".into())]),
    )]));
    let diagnostics = pkg.check();
    assert!(
        diagnostics
            .iter()
            .flat_map(|(_, diags)| diags)
            .all(|d| d.code != "RY091"),
        "cross-file call to package fn with importFrom(otherpkg, return): {diagnostics:?}"
    );

    // Cross-file `base::return(x)` and direct `x` still emit RY091 even when
    // another file binds `return`.
    let mut base_proj = Project::new();
    base_proj.add_file(
        "a.R".into(),
        parse_file(
            "a.R",
            "f <- function(x) { base::return(x); 2L }\ng <- function(x) x",
        ),
    );
    base_proj.add_file(
        "b.R".into(),
        parse_file("b.R", "return <- function(value) 1L\nf()\ng()"),
    );
    let diagnostics = base_proj.check();
    let ry091_count = diagnostics
        .iter()
        .flat_map(|(_, diags)| diags)
        .filter(|d| d.code == "RY091")
        .count();
    assert_eq!(
        ry091_count, 2,
        "cross-file base::return(x) and direct x must still emit RY091: {diagnostics:?}"
    );

    // Conversely, a `return` binding in a test file does not suppress RY091
    // inside the package's own `R/` namespace or when the test calls a
    // package-defined function or R6 initializer.
    let mut pkg_ns = Project::new();
    pkg_ns.add_file(
        "R/a.R".into(),
        parse_file(
            "R/a.R",
            "f <- function(x) { return(x); 2L }\n\
             Box <- R6::R6Class('Box', public = list(initialize = function(x) { return(x); 2L }))",
        ),
    );
    pkg_ns.add_file("R/b.R".into(), parse_file("R/b.R", "g <- function() f()"));
    pkg_ns.add_file(
        "tests/testthat/test-a.R".into(),
        parse_file(
            "tests/testthat/test-a.R",
            "return <- function(value) 1L\nf()\nBox$new()",
        ),
    );
    let pkg_facts = ry_workspace::PackageFacts {
        source_package: Some("mypkg".into()),
        ..Default::default()
    };
    pkg_ns.set_package_facts(HashMap::from([
        ("R/a.R".into(), pkg_facts.clone()),
        ("R/b.R".into(), pkg_facts),
    ]));
    let diagnostics = pkg_ns.check();
    let r_b_diags = diagnostics
        .iter()
        .find(|(path, _)| path == "R/b.R")
        .map(|(_, diags)| diags.as_slice())
        .unwrap_or(&[]);
    assert!(
        r_b_diags.iter().any(|d| d.code == "RY091"),
        "test-file return binding should not suppress RY091 in R/b.R: {diagnostics:?}"
    );
    let test_diags = diagnostics
        .iter()
        .find(|(path, _)| path == "tests/testthat/test-a.R")
        .map(|(_, diags)| diags.as_slice())
        .unwrap_or(&[]);
    assert_eq!(
        test_diags.iter().filter(|d| d.code == "RY091").count(),
        2,
        "test-file return binding must not suppress RY091 on package f() or Box$new(): {diagnostics:?}"
    );
}

#[test]
fn box_use_attached_return_masks_internal_and_exported_calls() {
    let dir = tempfile::tempdir().unwrap();
    let helper_path = dir.path().join("helper.R");
    let top_mod_path = dir.path().join("top_mod.R");
    let body_mod_path = dir.path().join("body_mod.R");
    let unmasked_path = dir.path().join("unmasked.R");
    let caller_path = dir.path().join("caller.R");
    let helper_src = "#' @export\nret <- function(value) 1L\n";
    let top_mod_src =
        "box::use(./helper[return = ret])\n#' @export\nf <- function(x) { return(x); 2L }\n";
    let body_mod_src =
        "#' @export\ng <- function(x) { box::use(./helper[return = ret]); return(x); 2L }\n";
    let unmasked_src = "h <- function(x) { return(x); 2L }\n";
    let caller_src = "\
box::use(./top_mod)
box::use(./body_mod)
box::use(./helper[return = ret])
top_mod$f()
body_mod$g()
h()
";
    std::fs::write(&helper_path, helper_src).unwrap();
    std::fs::write(&top_mod_path, top_mod_src).unwrap();
    std::fs::write(&body_mod_path, body_mod_src).unwrap();
    std::fs::write(&unmasked_path, unmasked_src).unwrap();
    std::fs::write(&caller_path, caller_src).unwrap();

    // Internal calls inside each module stay silent.
    let internal_body =
        "g <- function(x) { box::use(./helper[return = ret]); return(x); 2L }\ng()\n";
    let internal_diags = check(internal_body);
    assert!(
        internal_diags.iter().all(|d| d.code != "RY091"),
        "in-body box::use should suppress RY091: {internal_diags:?}"
    );

    // Exported calls stay silent while caller's own `box::use` does NOT mask
    // separately defined unmasked `h()`.
    let mut project = Project::new();
    for (path, src) in [
        (&helper_path, helper_src),
        (&top_mod_path, top_mod_src),
        (&body_mod_path, body_mod_src),
        (&unmasked_path, unmasked_src),
        (&caller_path, caller_src),
    ] {
        let mut file = parse_file(&path.display().to_string(), src);
        file.native_path = Some(path.clone());
        project.add_file(path.display().to_string(), file);
    }
    let diagnostics = project.check();
    let ry091: Vec<_> = diagnostics
        .iter()
        .flat_map(|(_, diags)| diags)
        .filter(|d| d.code == "RY091")
        .collect();
    assert_eq!(
        ry091.len(),
        1,
        "only unmasked h() should emit RY091, not top_mod$f() or body_mod$g(): {diagnostics:?}"
    );
    assert!(
        ry091[0].message.contains("`h`"),
        "expected RY091 on `h`, got: {ry091:?}"
    );
}

#[test]
fn redefined_function_preserves_agreed_ry090_and_ry091_per_formal() {
    // Unmasked: both RY090 and RY091 still fire.
    let diagnostics = check("f <- function(x) return(x); f <- function(x) x; f(bogus = 1L)");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY090"),
        "expected RY090: {diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "RY091"),
        "expected RY091: {diagnostics:?}"
    );

    // Masked `return`: cross-file redefined `f` still reports `x` (which both
    // definitions force directly) without falsely reporting `y` (which only
    // one definition forces without `return`).
    let mut project = Project::new();
    project.add_file(
        "a.R".into(),
        parse_file("a.R", "f <- function(x, y) { x; return(y) }"),
    );
    project.add_file(
        "b.R".into(),
        parse_file("b.R", "f <- function(x, y) { x; y }"),
    );
    project.add_file(
        "c.R".into(),
        parse_file("c.R", "return <- function(value) 1L\nf()"),
    );
    let diagnostics = project.check();
    let ry091: Vec<_> = diagnostics
        .iter()
        .flat_map(|(_, diags)| diags)
        .filter(|d| d.code == "RY091")
        .collect();
    assert_eq!(
        ry091.len(),
        1,
        "expected RY091 only for agreed formal `x`: {diagnostics:?}"
    );
    assert!(
        ry091[0].message.contains("`x`"),
        "expected RY091 for `x`, got: {ry091:?}"
    );
}

#[test]
fn unmasked_and_base_qualified_return_still_emit_ry091() {
    for source in [
        // Unmasked `return(x)` forces `x`
        "f <- function(x) { return(x); 2L }; f()",
        // Unmasked backquoted `return`(x) forces `x`
        "f <- function(x) { `return`(x); 2L }; f()",
        // `base::return(x)` forces `x` even when bare `return` is masked at project level
        "return <- function(value) 1L; f <- function(x) { base::return(x); 2L }; f()",
        // `base:::return(x)` forces `x` even when bare `return` is masked locally
        "f <- function(x) { return <- function(value) 1L; base:::return(x); 2L }; f()",
        // Missing formal named `return` is itself forced by calling `return(1L)`
        "f <- function(return) { return(1L); 2L }; f()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY091"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn interprocedural_strict_base_calls_and_use_method_emit_ry091() {
    for (source, expected_formal) in [
        ("g <- function(sd) base::length(sd); g()", "`sd`"),
        ("g <- function(sd) length(sd); g()", "`sd`"),
        ("g <- function(sd) toupper(sd); g()", "`sd`"),
        ("g <- function(sd) base::toupper(x = sd); g()", "`sd`"),
        ("g <- function(sd) is.null(sd); g()", "`sd`"),
        ("g <- function(a, b) UseMethod(\"foo\", b); g(1L)", "`b`"),
        // googledrive witness: forwarding a missing formal into an S3 generic
        // forces its promise during `UseMethod()` dispatch even when a default
        // method exists.
        (
            "as_shared_drive <- function(x) UseMethod(\"as_shared_drive\")\n\
             as_shared_drive.default <- function(x) x\n\
             shared_drive_get <- function(name = NULL, shared_drive) as_shared_drive(shared_drive)\n\
             shared_drive_get()",
            "`shared_drive`",
        ),
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == "RY091" && d.message.contains(expected_formal)),
            "{source}: expected RY091 for {expected_formal}, got {diagnostics:?}"
        );
    }

    for source in [
        // Direct call with missing first formal dispatches as class `"NULL"`, not an error.
        "as_shared_drive <- function(x) UseMethod(\"as_shared_drive\")\n\
         as_shared_drive.default <- function(x) 1L\n\
         as_shared_drive()",
        // Project-level shadow of `toupper` prevents base-builtin assumption.
        "toupper <- function(x) 1L; g <- function(sd) toupper(sd); g()",
        // Local body shadow of `length`.
        "g <- function(sd) { length <- function(x) 1L; length(sd) }; g()",
        // Formal shadow of `length`.
        "g <- function(sd, length) length(sd); g(length = function(x) 1L)",
        // Rebound `::` prevents qualified `base::length` assumption.
        "`::` <- function(a, b) function(...) 1L; g <- function(sd) base::length(sd); g()",
        // Formal or local shadow of `::` / `:::` inside caller prevents qualified assumption.
        "g <- function(x, `::` = function(a, b) function(...) 1L) base::length(x); g()",
        "g <- function(x, `:::` = function(a, b) function(...) 1L) base:::length(x); g()",
        // Formal shadow of `::` / `:::` inside a `base::UseMethod` generic suppresses shortcut.
        "g <- function(x, `::` = function(a, b) function(...) 1L) base::UseMethod(\"g\")\nf <- function(x) g(x)\nf()",
        "g <- function(x, `:::` = function(a, b) function(...) 1L) base:::UseMethod(\"g\")\nf <- function(x) g(x)\nf()",
        // Guarded with `missing(sd)` stays silent.
        "g <- function(sd) if (missing(sd)) 0L else length(sd); g()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY091"),
            "{source}: expected no RY091, got {diagnostics:?}"
        );
    }
}

#[test]
fn interprocedural_transitive_wrapper_propagation_emits_ry091() {
    // purrr-style witness: missing `user_env` forwarded through helper into
    // strict base check.
    let purrr_witness = "\
vctrs_vec_compat <- function(x, user_env) {
  if (!is.environment(user_env)) stop('bad')
  x
}
vctrs_list_compat <- function(x, user_env) vctrs_vec_compat(x, user_env = user_env)
vctrs_list_compat(list(1L))
";
    let diags = check(purrr_witness);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY091" && d.message.contains("`user_env`")),
        "expected RY091 for `user_env`: {diags:?}"
    );

    // Multi-hop wrapper chain (`a -> b -> c -> toupper(x)`).
    let chain = "\
c_fn <- function(z) toupper(z)
b_fn <- function(y) c_fn(y)
a_fn <- function(x) b_fn(x)
a_fn()
";
    let diags = check(chain);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY091" && d.message.contains("`x`")),
        "expected RY091 for `x`: {diags:?}"
    );

    // Calling the same wrapper in both branches of an `if`/`else` still forces
    // `x` on every path (active recursion stack, not permanent visited set).
    let both_branches = "\
h <- function(x) toupper(x)
f <- function(x, flag) if (flag) h(x) else h(x)
f(flag = TRUE)
";
    let diags = check(both_branches);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY091" && d.message.contains("`x`")),
        "expected RY091 for `x` across both branches: {diags:?}"
    );

    // Forwarding an omitted formal into a defaulted callee formal still forces
    // the caller's missing promise in R when the callee does not guard missingness.
    let defaulted_callee = "\
bar <- function(x = 1L) x + 1L
outer <- function(sd) bar(sd)
outer()
";
    let diags = check(defaulted_callee);
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY091" && d.message.contains("`sd`")),
        "expected RY091 for `sd`: {diags:?}"
    );

    // Cross-file wrapper call across project files.
    let mut project = Project::new();
    project.add_file(
        "R/utils.R".into(),
        parse_file(
            "R/utils.R",
            "vctrs_vec_compat <- function(x, user_env) { if (!is.environment(user_env)) stop('bad'); x }\n\
             vctrs_list_compat <- function(x, user_env) vctrs_vec_compat(x, user_env = user_env)\n",
        ),
    );
    project.add_file(
        "R/pmap.R".into(),
        parse_file("R/pmap.R", "vctrs_list_compat(list(1L))\n"),
    );
    let diagnostics = project.check();
    assert!(
        diagnostics
            .iter()
            .flat_map(|(_, ds)| ds)
            .any(|d| d.code == "RY091" && d.message.contains("`user_env`")),
        "expected cross-file RY091 for `user_env`: {diagnostics:?}"
    );

    // Negative controls: missing-guarded callee, recursive cycle, and cross-file
    // namespace import masking `length`.
    for source in [
        "bar <- function(x = 1L) if (missing(x)) 1L else x\nouter <- function(sd) bar(sd)\nouter()",
        "rec <- function(x) rec(x)\nrec()",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY091"),
            "{source}: expected no RY091, got {diags:?}"
        );
    }

    let mut masked_pkg = Project::new();
    masked_pkg.add_file(
        "R/a.R".into(),
        parse_file("R/a.R", "f <- function(x) length(x)\n"),
    );
    masked_pkg.add_file(
        "tests/testthat/test-a.R".into(),
        parse_file("tests/testthat/test-a.R", "f()\n"),
    );
    masked_pkg.set_package_facts(HashMap::from([(
        "R/a.R".into(),
        ry_workspace::PackageFacts {
            source_package: Some("mypkg".into()),
            ..Default::default()
        },
    )]));
    masked_pkg.set_imported_from(HashMap::from([(
        "R/a.R".into(),
        HashMap::from([("length".into(), "otherpkg".into())]),
    )]));
    let masked_diags = masked_pkg.check();
    assert!(
        masked_diags
            .iter()
            .flat_map(|(_, ds)| ds)
            .all(|d| d.code != "RY091"),
        "importFrom(otherpkg, length) should suppress RY091: {masked_diags:?}"
    );
}

#[test]
fn single_branch_base_function_shadow_emits_ry010() {
    // duckplyr `rel_try()` witness: `message` is only assigned when `!dplyr_mode`;
    // on the skipped branch it resolves to `base::message` in value position.
    let rel_try = "\
rel_try <- function(dplyr_mode) {
  if (!dplyr_mode) {
    message <- 'fallback'
  }
  message
}
";
    let diags = check(rel_try);
    let ry010: Vec<_> = diags.iter().filter(|d| d.code == "RY010").collect();
    assert_eq!(
        ry010.len(),
        1,
        "expected one RY010 for branch-only `message`: {diags:?}"
    );
    assert!(
        ry010[0].message.contains("base function `message()`"),
        "unexpected RY010 message: {ry010:?}"
    );

    // Same when only the `else` arm assigns the local variable, and subsequent
    // reads do not emit duplicates.
    let else_only = "\
f <- function(flag) {
  if (flag) {
    x <- 1L
  } else {
    message <- 'fallback'
  }
  a <- message
  b <- message
  list(a, b)
}
";
    let diags = check(else_only);
    let ry010: Vec<_> = diags.iter().filter(|d| d.code == "RY010").collect();
    assert_eq!(
        ry010.len(),
        1,
        "expected single RY010 for else-only `message`: {diags:?}"
    );

    // Negative controls: correlated guard, pre-assigned parent, both branches,
    // diverging else, literal TRUE, function-valued assignment, call-head use,
    // and non-base local names.
    for source in [
        "f <- function(flag) { if (flag) { message <- 'hi' }; if (flag) { nchar(message) } }",
        "f <- function(flag) { message <- NULL; if (flag) { message <- 'hi' }; message }",
        "f <- function(flag) { if (flag) { message <- 'a' } else { message <- 'b' }; message }",
        "f <- function(flag) { if (flag) { message <- 'a' } else { stop('err') }; message }",
        "f <- function() { if (TRUE) { message <- 'a' }; message }",
        "f <- function(flag) { if (flag) { message <- function(...) NULL }; message }",
        "f <- function(flag) { if (flag) { message <- 'a' }; message('hi') }",
        "f <- function(flag) { if (flag) { my_local_xyz <- 'a' }; my_local_xyz }",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY010"),
            "{source}: expected no RY010, got {diags:?}"
        );
    }
}
