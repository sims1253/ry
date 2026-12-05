use super::*;

#[test]
fn qualified_calls_do_not_borrow_project_returns_or_quoting() {
    for source in [
        "identity <- function(x) 'project'; result <- base::identity(1L); result + 1L",
        "identity <- function(x) 'project'; result <- base:::identity(1L); result + 1L",
    ] {
        let (diagnostics, scope) = check_with_scope(source);
        assert_eq!(
            scope.get("result").unwrap().mode,
            Mode::Integer,
            "{source}: {diagnostics:?}"
        );
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{diagnostics:?}"
        );
    }
    let diagnostics = check("identity <- function(x) substitute(x); base::identity(not_bound)");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY010"),
        "{diagnostics:?}"
    );
}

#[test]
fn qualified_calls_keep_stub_checks_and_real_operand_errors() {
    let diagnostics = check("substr <- function(x) x; base::substr('abc')");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY091"),
        "{diagnostics:?}"
    );
    let diagnostics = check("identity <- function(x) 1L; base::identity('text') + 1L");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY040"),
        "{diagnostics:?}"
    );
}

#[test]
fn a_qualified_call_without_a_stub_stays_unknown() {
    let (diagnostics, scope) = check_with_scope(
        "helper <- function(x) 'project'; result <- not_a_stubbed_package::helper(1L); result + 1L",
    );
    assert_eq!(scope.get("result").unwrap().mode, Mode::Opaque);
    assert!(
        diagnostics.iter().all(|d| d.code != "RY040"),
        "{diagnostics:?}"
    );
}

#[test]
fn qualified_predicates_do_not_resolve_to_project_expectation_factories() {
    // testthat's old-style expectation factories return functions, while
    // rlang's same-spelled predicates return logical values.
    let diagnostics = check(
        "is_null <- function() function(x) x\nis_false <- function() function(x) x\ncheck <- function(x, allow_null) { if (allow_null && rlang::is_null(x)) TRUE else FALSE }\nif (rlang::is_false(FALSE)) 1L\ncheck(NULL, TRUE)",
    );
    assert!(
        diagnostics
            .iter()
            .all(|d| !matches!(d.code, "RY031" | "RY001")),
        "{diagnostics:?}"
    );
}

#[test]
fn arguments_cannot_replace_the_current_call_head() {
    let (diagnostics, scope) = check_with_scope(
        "f <- function(x) { x; 'selected' }; result <- f({ f <- function(x, y) { x; y; 1L }; 1L }); result + 1L; later <- f(1L, 2L)",
    );
    assert_eq!(
        scope.get("result").unwrap().mode,
        Mode::Character,
        "{diagnostics:?}"
    );
    assert_eq!(
        scope.get("later").unwrap().mode,
        Mode::Integer,
        "{diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "RY040"),
        "{diagnostics:?}"
    );
}

#[test]
fn argument_rebinding_does_not_erase_the_selected_functions_required_formals() {
    let diagnostics =
        check("f <- function(x, y) { x; y; 1L }; f({ f <- function(x) { x; 1L }; 1L })");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY091"),
        "{diagnostics:?}"
    );
}

// R's function-mode call-head lookup (#381/#384): a bare symbol in call
// position searches every frame for a *function* binding and skips
// non-function values. A symbol-head RY070 may therefore fire only when
// no function of that name is reachable anywhere and the outward search
// path is closed. Value reads and value-expression heads (qualified
// `pkg::dataset()`, literal heads) keep their separate, unchanged
// errors.

#[test]
fn outer_function_behind_function_local_value() {
    // R: `f <- function() "outer"; g <- function(){ f <- 5; f() }; g()`
    // returns "outer" -- the local value never masks the outward
    // function at a call head.
    let diagnostics = check("f <- function() \"outer\"\ng <- function() { f <- 5; f() }\ng()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "function-mode lookup must skip the local non-function: {diagnostics:?}"
    );
}

#[test]
fn sequential_top_level_rebind_over_callable_keeps_error() {
    // Top-level source order is real: at the earlier call site the
    // binding is still the integer, so R errors. The whole-project
    // callable inventory must not hide a same-scope sequential error.
    let diagnostics = check("x <- 1L\nx()\nx <- S7::new_class(\"x\")\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "a top-level sequential value binding is the binding at call time: {diagnostics:?}"
    );
}

#[test]
fn uncertain_search_path_stays_silent() {
    // `library()` of a package with no stub opens the search path: a
    // function named `h` could be attached there, so absence is not
    // proof and RY070 must not fire.
    let diagnostics = check("h <- 5\nlibrary(notastubbedpkg)\nh()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "an open search path hides functions; silence is required: {diagnostics:?}"
    );
}

#[test]
fn standalone_dataset_call_keeps_error() {
    // `trees()` with no function anywhere: R errors
    // `could not find function "trees"` -- the attached dataset is
    // invisible at call heads. The true no-function case stays an error.
    let diagnostics = check("trees()\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "a bare dataset name with no function anywhere is a real call error: {diagnostics:?}"
    );
}

#[test]
fn local_value_with_no_function_keeps_error() {
    let diagnostics = check("h <- 5\nh()\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "no function `h` exists anywhere; R errors could not find function: {diagnostics:?}"
    );
}

#[test]
fn qualified_dataset_call_keeps_error() {
    // `::` is value lookup: `datasets::trees()` reaches the data frame
    // and R errors `attempt to apply non-function`.
    let diagnostics = check("datasets::trees()\n");
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == "RY070" && d.message.contains("datasets::trees")),
        "qualified dataset calls keep their value-head error: {diagnostics:?}"
    );
}

#[test]
fn qualified_function_call_resolves() {
    let diagnostics = check("m <- stats::median(c(1, 2))\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "a qualified function call must resolve its signature: {diagnostics:?}"
    );
}

#[test]
fn local_function_masks_dataset_name() {
    let diagnostics = check("trees <- function() 1L\ntrees()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "a lexical function wins over the same-named dataset stub: {diagnostics:?}"
    );
}

#[test]
fn literal_value_head_keeps_error() {
    let diagnostics = check("a <- 42()\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "literal value heads keep their not-callable error: {diagnostics:?}"
    );
}

#[test]
fn paren_value_head_without_outward_function_keeps_error() {
    // The parser lowers `(x)` to `x`, so this takes the symbol path; R
    // errors `attempt to apply non-function`. With no outward function
    // the symbol path reaches the same error, so the diagnostic holds.
    let diagnostics = check("x <- 5\n(x)()\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "paren-wrapped value heads keep the error while none is masked: {diagnostics:?}"
    );
}

#[test]
fn paren_value_head_with_outward_function_is_a_known_fn() {
    // Boundary: R errors `attempt to apply non-function` here because
    // `(x)` is a value head, but the parser lowers the parens away, so
    // the call takes the symbol path and the outward function wins. This
    // documents the pre-existing false negative; it must not regress
    // into an RY070 either.
    let diagnostics = check("x <- function() \"fn\"\ng <- function() { x <- 5; (x)() }\ng()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "paren-wrapped heads follow the symbol path today: {diagnostics:?}"
    );
}

#[test]
fn same_frame_sequential_callable_rebind_keeps_error() {
    // A constructor bound and then overwritten inside the SAME function
    // frame: at the call the binding is the value, so R errors. Nested
    // assignments never enter the project callable inventory, so this
    // path is unaffected by the retained carveout.
    let diagnostics =
        check("g <- function() { Gen <- S7::new_class(\"Gen\"); Gen <- 5; Gen() }\ng()\n");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "same-frame sequential rebinding leaves a value bound at the call: {diagnostics:?}"
    );
}

#[test]
fn top_level_overwrite_before_frame_call_keeps_error() {
    // The last top-level assignment wins in the callable inventory, so
    // an overwritten generator no longer counts as call-head evidence.
    let diagnostics = check(
        "Gen <- S7::new_class(\"Gen\")\nGen <- 5\ng <- function() { Gen <- 5; Gen() }\ng()\n",
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "an overwritten top-level generator is not outward evidence: {diagnostics:?}"
    );
}

#[test]
fn constructor_in_outer_function_frame_remains_callable() {
    let diagnostics = check(
        "outer <- function() { Gen <- S7::new_class(\"Gen\"); inner <- function() { Gen <- 5; Gen() }; inner() }\nouter()\n",
    );
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn unknown_outward_binding_can_supply_a_function() {
    let diagnostics = check("Gen <- get(\"x\")\ng <- function() { Gen <- 5; Gen() }\ng()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn outward_parameter_and_multiple_frames_keep_function_uncertainty() {
    for source in [
        "outer <- function(f = 1L) { inner <- function() { f <- 2L; f() }; inner() }",
        "outer <- function() { f <- get(\"callback\"); middle <- function() { f <- 1L; inner <- function() { f <- 2L; f() }; inner() }; middle() }",
        "f <- if (getOption(\"choice\")) function() 1L else 2L; inner <- function() { f <- 3L; f() }",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn known_non_function_outward_frames_keep_the_call_error() {
    let diagnostics = check(
        "outer <- function() { f <- 1L; inner <- function() { f <- 2L; f() }; inner() }; outer()",
    );
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn open_search_path_overrides_callable_carveout() {
    // Uncertainty is decided before the callable-inventory carveout: an
    // open search path can hide a function of the name, so no RY070 may
    // fire even where the carveout would otherwise claim a proven error.
    let diagnostics = check("x <- 1L\nlibrary(notastubbedpkg)\nx()\nx <- S7::new_class(\"x\")\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "uncertainty must silence the call-head error before the carveout: {diagnostics:?}"
    );
}

#[test]
fn unknown_data_mask_stays_silent() {
    // Inside an unenumerable data mask a function binding of the name
    // could exist in the mask, so the value alone is not proof.
    let diagnostics = check("h <- 5\nd <- get(\"df\")\nwith(d, h())\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "an unknown data mask can hold a function binding: {diagnostics:?}"
    );
}

#[test]
fn open_search_path_silences_bare_dataset_head() {
    // First-site counterpart of `uncertain_search_path_stays_silent`:
    // the bare typeshed-value stage (#384's site) must honor `Uncertain`
    // too, not just the lexical-value stage. With the search path open,
    // a function named `trees` could be attached, so the dataset stub
    // alone is not proof of a call error.
    let diagnostics = check("library(notastubbedpkg)\ntrees()\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "the bare dataset-value stage must stay silent under uncertainty: {diagnostics:?}"
    );
}

#[test]
fn future_top_level_function_does_not_hide_an_earlier_failed_call() {
    for source in [
        "x <- 1L; x(); x <- function() 2L",
        "x <- function() 2L; x <- 1L; x()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn outward_base_functions_and_deferred_bodies_keep_function_lookup() {
    for source in [
        "mean <- 1L; mean(c(1, 2)); mean <- function(x) x",
        "g <- function() { x <- 1L; x() }; x <- function() 2L; g()",
        "x <- 1L; library(notastubbedpkg); x(); x <- function() 2L",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn deferred_function_lookup_keeps_return_type_information() {
    let diagnostics =
        check("x <- function() 2L; g <- function() { x <- 1L; x() }; result <- g(); result$field");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY061"),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn eager_callbacks_use_current_outward_bindings() {
    for source in [
        "x <- function() 2L; lapply(1:3, function(i) { x <- 1L; x() })",
        "Gen <- S7::new_class('Gen'); lapply(1:3, function(i) { Gen <- 1L; Gen() })",
        "x <- get('callback'); lapply(1:3, function(i) { x <- 1L; x() })",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
    let diagnostics = check("lapply(1:3, function(i) { x <- 1L; x() }); x <- function() 2L");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn local_foreach_and_data_masks_keep_outward_callables() {
    for source in [
        "x <- function() 1L; local({ x <- 1L; x() })",
        "x <- function() 1L; base::local(expr = { x <- 1L; x() })",
        "x <- function() 1L; foreach(i = 1:3) %dopar% { x <- 1L; x() }",
        "x <- function() 1L; with(data.frame(x = 1L), x())",
        "x <- function() 1L; local({ x <- 1L; x() }, envir = new.env())",
        "library(foreach); x <- function() 1L; local({ x <- 1L; x() })",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
    for source in [
        "x <- function() 1L; foreach(i = 1:3) %do% { x <- 1L; x() }",
        "local({ missing_callable_xyz <- 1L; missing_callable_xyz() })",
        "foreach(i = 1:3) %do% { missing_callable_xyz <- 1L; missing_callable_xyz() }",
        "x <- function() 1L; local({ x <- 1L; x() }, envir = environment())",
        "local <- function(expr) expr; x <- function() 1L; local({ x <- 1L; x() })",
        "x <- function() 1L; evalq({ x <- 1L; x() })",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY070"),
            "{source}: {diagnostics:?}"
        );
    }
    let diagnostics = check("x <- list(field = 1L); local({ x <- 1L }); x$field");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY061"),
        "{diagnostics:?}"
    );
}

#[test]
fn uncertain_local_calls_preserve_argument_diagnostics() {
    // foreach's stub is partial, so attaching it leaves `missing_xyz`
    // open (#926); the argument diagnostic still reports.
    for (source, codes) in [
        (
            "local <- 1L; local({ missing_xyz; list(\"field\" <- 1L) })",
            &["RY010", "RY102"][..],
        ),
        (
            "library(foreach); local({ missing_xyz; list(\"field\" <- 1L) })",
            &["RY102"][..],
        ),
    ] {
        let diagnostics = check(source);
        if !codes.contains(&"RY010") {
            assert!(
                diagnostics.iter().all(|d| d.code != "RY010"),
                "{source}: {diagnostics:?}"
            );
        }
        for &code in codes {
            assert!(
                diagnostics.iter().any(|d| d.code == code),
                "{source}: {diagnostics:?}"
            );
        }
    }
}

#[test]
fn uncertain_local_calls_join_possible_caller_writes() {
    for source in [
        "library(dplyr); x <- function() 1L; local({ x <- 1L }); x()",
        "local <- 1L; x <- function() 1L; local({ x <- 1L }); x()",
        "f <- function(local) { x <- 1L; local({ x <- list(field = 1L) }); x$field }",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics
                .iter()
                .all(|d| d.code != "RY070" && d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
    let diagnostics =
        check("local <- function(expr) expr; x <- function() 1L; local({ x <- 1L }); x()");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn local_nonlocal_writes_invalidate_caller_facts() {
    let diagnostics = check("x <- 1L; local({ x <<- list(field = 1L) }); x$field");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY061"),
        "{diagnostics:?}"
    );
    let diagnostics = check("x <- 1L; local({ x <- list(field = 1L) }); x$field");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY061"),
        "{diagnostics:?}"
    );
}

#[test]
fn qualified_spellings_give_no_project_default_or_callback_evidence() {
    // Each foreign-qualified spelling names base's function in R, so it is
    // no evidence about the same-spelled project definition.
    for source in [
        "identity <- function(x) 'project'; r <- sapply(1:3, base::identity); r + 1L",
        "date <- function(offset = 'none') offset + 1L; date(1L); base::date()",
        "identity <- function(x = 0L) x + 1L; wrapper <- function(value = 'text') base::identity(value); wrapper()",
        // Neither side of the forward selects a project definition.
        "outer <- function() { inner <- function(x = 0L) x + 1L; inner(1L) }\n\
         wrapper <- function(value = 'text') base::identity(value); wrapper()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
    for source in [
        "identity <- function(x) 'project'; r <- sapply(1:3, identity); r + 1L",
        "date <- function(offset = 'none') offset + 1L; date(1L); date()",
        "identity <- function(x = 0L) x + 1L; wrapper <- function(value = 'text') identity(value); wrapper()",
        "outer <- function(v = 'a') { inner <- function(x = 0L) x + 1L; inner(v) }; outer()",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn backquoted_call_heads_see_plain_project_bindings() {
    // `` `length`(x) `` reaches the head check as "`length`"; a plain
    // `length <- function()` binds "length" (#933).
    let file = parse_file("test.R", "length <- function(x) 'a'\n");
    let mut checker = Checker::new("test.R");
    checker.collect_file_fns(&file);
    let scope = Scope::default();
    for spelling in ["length", "`length`"] {
        assert_eq!(
            checker.call_head_binding(spelling, spelling, &scope),
            crate::resolve::CallHeadBinding::Local,
            "{spelling}"
        );
    }
    assert_eq!(
        checker.call_head_binding("base::length", "length", &scope),
        crate::resolve::CallHeadBinding::Unmasked
    );
}

#[test]
fn arithmetic_locals_report_at_medium_and_namespace_ops_methods_silence_them() {
    let source = "f <- function(mu, sig) { v <- mu * (1 + sig); v(mu) }\n";
    let mut checker = Checker::new("test.R");
    let diagnostics = checker.check(&parse_file("test.R", source)).to_vec();
    let ry070: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY070").collect();
    assert_eq!(ry070.len(), 1, "{diagnostics:?}");
    // Arithmetic evidence is capped at medium confidence.
    assert_eq!(ry070[0].confidence, ry_core::diagnostic::Confidence::Medium);

    // The package's NAMESPACE may register an `Ops` method under another
    // function name (`S3method(Ops, tag, ops_impl)`); it reaches the
    // checker as an external method and may return a closure (#972).
    let mut checker = Checker::new("test.R");
    checker.set_external_s3_methods(HashSet::from([("Ops".to_string(), "tag".to_string())]));
    let diagnostics = checker.check(&parse_file("test.R", source)).to_vec();
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "{diagnostics:?}"
    );

    // So may an `Ops` method imported from another package.
    let mut checker = Checker::new("test.R");
    checker.set_imported_from([("Ops.tag".to_owned(), "pkg".to_owned())].into());
    let diagnostics = checker.check(&parse_file("test.R", source)).to_vec();
    assert!(
        diagnostics.iter().all(|d| d.code != "RY070"),
        "{diagnostics:?}"
    );
}

#[test]
fn arithmetic_non_function_survives_joins_and_unary_ops() {
    // Loop-carried arithmetic local (#1004).
    let looped =
        check("f <- function(mu, xs) {\n  v <- mu * 2\n  for (x in xs) v <- v + x\n  v(mu)\n}\n");
    assert!(
        looped.iter().any(|d| d.code == "RY070"),
        "loop-carried arithmetic local should emit RY070: {looped:?}"
    );

    // Unary `-` and `+` on an unknown operand (#1004).
    for op in ["-", "+"] {
        let source = format!("g <- function(mu) {{ v <- {op}mu; v(mu) }}\n");
        let diags = check(&source);
        let ry070: Vec<_> = diags.iter().filter(|d| d.code == "RY070").collect();
        assert_eq!(
            ry070.len(),
            1,
            "unary `{op}` arithmetic local should emit RY070: {diags:?}"
        );
        assert_eq!(ry070[0].confidence, ry_core::diagnostic::Confidence::Medium);
    }

    // Negative controls: mixed branch, rebound unary operator, project Ops method.
    for (label, source) in [
        (
            "mixed unknown branch",
            "f <- function(mu, p, g) {\n  if (p) v <- -mu else v <- g\n  v(mu)\n}\n",
        ),
        (
            "rebound unary minus",
            "`-` <- function(x) identity\ng <- function(mu) { v <- -mu; v(mu) }\n",
        ),
        (
            "project Ops method",
            "Ops.tag <- function(e1, e2) function(x) 42\ng <- function(mu) { v <- -mu; v(mu) }\n",
        ),
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY070"),
            "{label} must stay silent: {diags:?}"
        );
    }
}

#[test]
fn unforced_argument_proof_rejects_shadowed_and_early_callees() {
    // Issue #962: each case forces `"oops" + 1L` in R because the callee or a
    // called stub is shadowed or not yet bound when the wrapper runs. Use
    // `get(..., envir = parent.frame())` rather than `evalq()` so the project
    // does not trigger `may_install_bindings`.
    for source in [
        "f <- function(y, list) list()\nf(\"oops\" + 1L, list = function() get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `base::list`) `base::list`()\nf(\"oops\" + 1L, function() get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `:::`) base:::list()\nf(\"oops\" + 1L, function(a, b) function() get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `+`) 1L + 1L\nf(\"oops\" + 1L, function(a, b) get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `[<-`) {\n  x <- 1L\n  x[1L] <- 2L\n  x\n}\nf(\"oops\" + 1L, function(...) get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `{`) { 1L }\nf(\"oops\" + 1L, function(...) get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, `::`) base::list\nf(\"oops\" + 1L, function(a, b) get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, list) lapply(1L, list)\nf(\"oops\" + 1L, function(...) get(\"y\", envir = parent.frame(2L)))\n",
        "outer <- function(list) {\n  f <- function(y) list()\n  f(\"oops\" + 1L)\n}\nouter(function() get(\"y\", envir = parent.frame()))\n",
        "f <- function(y, cb) lapply(base::list(cb), function(list, x = list()) x)\nf(\"oops\" + 1L, function() get(\"y\", envir = parent.frame()))\n",
        "invoke <- function() sum(\"oops\" + 1L)\ninvoke()\nsum <- function(x) 1L\n",
        "lapply(1L, function(i) sum(\"oops\" + 1L))\nsum <- function(x) 1L\n",
        "sum <- function(x) 1L\ninvoke <- function(`sum`) sum(\"oops\" + 1L)\ninvoke(base::sum)\n",
        "paste <- function(x) 1L\ninvoke <- function(`pa\\x73te`, z = paste(\"oops\" + 1L)) z\ninvoke(base::paste)\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "expected RY040 for:\n{source}\ngot: {diagnostics:?}"
        );
    }

    // Controls: deferred call after pure definitions, call-free callee beside
    // an unused installer, and a sibling caller's formal that does not enclose
    // the callee's definition all stay silent on the unforced actual.
    for source in [
        "deferred <- function() later(\"oops\" + 1L)\nlater <- function(x) NULL\n",
        "f <- function(y) NULL\nunused <- function() source\nf(\"oops\" + 1L)\n",
        "outer <- function() {\n  f <- function(y) list()\n  g <- function(list) f(\"oops\" + 1L)\n  g(function() 1L)\n}\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.is_empty(),
            "expected no diagnostics for:\n{source}\ngot: {diagnostics:?}"
        );
    }
}
