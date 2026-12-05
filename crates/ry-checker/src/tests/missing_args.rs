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
