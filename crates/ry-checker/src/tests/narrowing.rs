use super::*;

#[test]
fn null_default_parameter_access_is_unknown_but_assigned_null_is_preserved() {
    let (_, default_scope) =
        check_with_scope("f <- function(x = NULL) { value <- x$field; value }\nout <- f()\n");
    assert_eq!(
        default_scope.get("out").map(|ty| ty.mode),
        Some(Mode::Opaque),
        "access through a default-null parameter must be unknown"
    );

    let (_, assigned_scope) = check_with_scope("x <- NULL\nvalue <- x$field\n");
    assert_eq!(
        assigned_scope.get("value").map(|ty| ty.mode),
        Some(Mode::Null),
        "directly assigned NULL must retain its existing access result"
    );
}

#[test]
fn null_default_parameter_double_bracket_access_is_unknown() {
    let (_, scope) = check_with_scope(
        "f <- function(x = NULL) { value <- x[[\"field\"]]; value }\nout <- f()\n",
    );
    assert_eq!(scope.get("out").map(|ty| ty.mode), Some(Mode::Opaque));
}

#[test]
fn project_standalone_checks_do_not_reject_incompatible_parameter_defaults() {
    let mut project = Project::new();
    project.add_file(
        "R/check.R".to_string(),
        parse_file(
            "R/check.R",
            "check_string <- function(x, what = NULL, ..., allow_null = FALSE, allow_na = FALSE, arg = caller_arg(x), call = caller_env()) invisible(NULL)\n",
        ),
    );
    project.add_file(
        "R/bind.R".to_string(),
        parse_file(
            "R/bind.R",
            "bind <- function(.id = NULL) { check_string(.id) }\n",
        ),
    );
    let diagnostics: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY092"),
        "project checking must retain parameter-default provenance: {diagnostics:?}"
    );
}

#[test]
fn standalone_check_string_does_not_narrow_name_collision() {
    let (diagnostics, scope) = check_with_scope(
        "check_string <- function(x) nchar(x) > 0\n\
         choice <- c(\"foo\", \"bar\")\n\
         guard_result <- check_string(choice)\n\
         if (choice == \"foo\") 1 else 2\n",
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY002"),
        "a same-named ordinary user function must not narrow: {diagnostics:?}"
    );
    assert_ne!(
        scope.get("guard_result").map(|ty| ty.mode),
        Some(Mode::Null),
        "a rejected name collision must use the user function's return type"
    );
}

#[test]
fn standalone_check_string_named_subject_and_control_use_formal_matching() {
    let (_, scope) = check_with_scope(
        "choice <- unknown_string_or_null()\n\
         check_string(allow_null = TRUE, x = choice)\n\
         field <- choice$field\n",
    );
    let choice = scope.get("choice").expect("choice should stay bound");
    assert_eq!(choice.mode, Mode::Union, "{choice:?}");
    let members = choice
        .members
        .as_ref()
        .expect("allow_null should produce a populated union");
    assert!(
        members
            .iter()
            .any(|member| member.mode == Mode::Character && member.length == Length::One),
        "the scalar character member must be preserved: {choice:?}"
    );
    assert!(
        members.iter().any(|member| member.mode == Mode::Null),
        "the weakened guard must retain NULL: {choice:?}"
    );
}

#[test]
fn typeshed_predicate_uses_exact_callee_provenance_and_formal_binding() {
    let diagnostics = check("x <- NULL\nif (rlang::is_null(x = x)) stop(\"missing\")\nx()\n");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY070"),
        "a qualified predicate must narrow its named subject: {diagnostics:?}"
    );

    let diagnostics = check(
        "run <- function(action = NULL) {\n\
           if (!rlang::is_null(action)) action()\n\
         }\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY070"),
        "a negated schema predicate must narrow its true branch: {diagnostics:?}"
    );

    let diagnostics = check_with("x <- NULL\nif (is_null(x)) stop(\"missing\")\nx()\n", |c| {
        c.set_loaded(HashSet::from(["rlang".to_string()]))
    });
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY070"),
        "an attached package predicate must not count the same origin twice: {:?}",
        diagnostics
    );

    let diagnostics = check("x <- NULL\nif (is_null(x)) stop(\"missing\")\nx()\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY070"),
        "an unattached package predicate must not establish bare-call provenance: {:?}",
        diagnostics
    );

    for source in [
        "x <- NULL\nif (base::is_null(x)) stop(\"missing\")\nx()\n",
        "x <- NULL\nif (unrelated::is_null(x)) stop(\"missing\")\nx()\n",
        "is_null <- function(x) TRUE\nx <- NULL\nif (is_null(x)) stop(\"missing\")\nx()\n",
        "is_null <- TRUE\nx <- NULL\nif (is_null(x)) stop(\"missing\")\nx()\n",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY070"),
            "unproven predicate provenance must stay silent: {diagnostics:?}"
        );
    }
}

#[test]
fn standalone_check_number_whole_narrows_to_scalar_numeric_union() {
    let (diagnostics, scope) = check_with_scope(
        "n <- unknown_number()\n\
         check_number_whole(n)\n\
         if (n > 1) 1 else 2\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| !matches!(diagnostic.code, "RY002" | "RY033")),
        "the numeric guard must make the condition scalar numeric: {diagnostics:?}"
    );
    let n = scope.get("n").expect("n should stay bound");
    assert_eq!(n.mode, Mode::Union, "{n:?}");
    let members = n
        .members
        .as_ref()
        .expect("numeric target should be a union");
    assert!(
        [Mode::Integer, Mode::Double].into_iter().all(|mode| members
            .iter()
            .any(|member| member.mode == mode && member.length == Length::One)),
        "the target must be scalar integer-or-double: {n:?}"
    );
}

#[test]
fn stopifnot_installs_positive_predicate_narrowing() {
    let (diagnostics, scope) = check_with_scope(
        "x <- if (runif(1) > 0.5) 1L else c(\"a\", \"b\")\n\
         stopifnot(is.character(x))\n\
         width <- nchar(x)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY092"),
        "character-only use after stopifnot must be accepted: {diagnostics:?}"
    );
    assert_eq!(scope.get("x").map(|ty| ty.mode), Some(Mode::Character));
}

#[test]
fn assert_that_installs_positive_predicate_narrowing() {
    let (diagnostics, scope) = check_with_scope(
        "x <- if (runif(1) > 0.5) \"a\" else 1L\n\
         assert_that(is.numeric(x))\n\
         value <- x + 1\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY040"),
        "numeric use after assert_that must be accepted: {diagnostics:?}"
    );
    let x = scope.get("x").expect("x should stay bound");
    assert_eq!(x.mode, Mode::Union, "{x:?}");
    let members = x
        .members
        .as_ref()
        .expect("numeric target should be a union");
    assert!(
        [Mode::Integer, Mode::Double]
            .into_iter()
            .all(|mode| members.iter().any(|member| member.mode == mode)),
        "assert_that must retain the full numeric target: {x:?}"
    );
}

#[test]
fn namespaced_assert_that_narrows_predicates_but_not_msg() {
    let (_, scope) = check_with_scope(
        "x <- if (runif(1) > 0.5) \"a\" else 1L\n\
         y <- if (runif(1) > 0.5) \"b\" else 2L\n\
         assertthat::assert_that(is.numeric(x), msg = is.character(y))\n",
    );
    let x = scope.get("x").expect("x should stay bound");
    let x_members = x
        .members
        .as_ref()
        .expect("numeric target should be a union");
    assert!(
        x_members
            .iter()
            .all(|member| matches!(member.mode, Mode::Integer | Mode::Double)),
        "the predicate argument must narrow x: {x:?}"
    );
    let y = scope.get("y").expect("y should stay bound");
    let y_members = y.members.as_ref().expect("y should remain a union");
    assert!(
        y_members.iter().any(|member| member.mode == Mode::Integer),
        "the msg expression must not narrow y: {y:?}"
    );
}

#[test]
fn if_branch_binding_in_single_branch_is_unknown_but_visible() {
    // No `else`: `v` is possibly missing. We don't model "definitely
    // unbound"; the name is inserted as unknown so the use is silent.
    let (diags, top) = check_with_scope("if (TRUE) { v <- 1 }\nv\n");
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "single-branch binding must be visible (as unknown) after the `if`, got {:?}",
        diags
    );
    let t = top.get("v").expect("v should be bound at top level");
    assert!(
        matches!(t.mode, Mode::Opaque),
        "single-branch binding should degrade to unknown (opaque), got {:?}",
        t
    );
}

#[test]
fn if_branch_join_type_is_union_when_branches_disagree() {
    // `s` bound to integer in one branch and character in the other:
    // the merged type is the join of integer and character, a union.
    let (diags, top) = check_with_scope("if (TRUE) { s <- 1L } else { s <- \"x\" }\ns\n");
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "both-branch binding must not fire RY010, got {:?}",
        diags
    );
    let t = top.get("s").expect("s should be bound at top level");
    assert!(
        matches!(t.mode, Mode::Union),
        "disagreeing branches should join to a union, got {:?}",
        t
    );
}

#[test]
fn if_branch_reassignment_over_existing_type_stays_visible() {
    // `s <- 1L` then reassigned to `"x"` inside a single branch (no
    // else). `s` is definitely bound on every path (it exists in the
    // parent), so the merged type is the union of the branch's
    // character and the parent's integer -- NOT opaque. That keeps the
    // use after the `if` RY010-free while preserving the precise type.
    let (diags, top) = check_with_scope("s <- 1L\nif (TRUE) { s <- \"x\" }\ns\n");
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "reassigned branch binding must not fire RY010, got {:?}",
        diags
    );
    let t = top.get("s").expect("s should be bound at top level");
    assert!(
        matches!(t.mode, Mode::Union),
        "parent-defined single-branch reassignment should be a union of parent and branch types, got {:?}",
        t
    );
}

#[test]
fn if_branch_both_branches_over_existing_type_replace_parent() {
    // `s <- 1L` (parent Integer) then reassigned in BOTH branches to
    // character. Neither path can retain the parent's integer type.
    let (diags, top) =
        check_with_scope("s <- 1L\nif (TRUE) { s <- \"a\" } else { s <- \"b\" }\ns\n");
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "both-branch reassignment must not fire RY010, got {:?}",
        diags
    );
    let t = top.get("s").expect("s should be bound at top level");
    assert!(
        matches!(t.mode, Mode::Character),
        "both-branch reassignment replaces the prior parent type, got {:?}",
        t
    );
}

#[test]
fn branch_narrowing_without_reassignment_keeps_parent_members() {
    let (_, scope) = check_with_scope(
        "x <- if (TRUE) 1L else 'text'\nif (is.character(x)) { nchar(x) } else { x + 1L }\n",
    );
    let members = scope.get("x").unwrap().members.as_ref().unwrap();
    assert!(members.iter().any(|ty| ty.mode == Mode::Integer));
    assert!(members.iter().any(|ty| ty.mode == Mode::Character));
}

#[test]
fn single_branch_function_install_keeps_the_null_member() {
    let (_, scope) = check_with_scope("g <- NULL\nif (flag) g <- function(x) x\n");
    let ty = scope.get("g").unwrap();
    let members = ty.members.as_ref().expect("g should be a union");
    assert!(members.iter().any(|ty| ty.mode == Mode::Null));
    assert!(members.iter().any(|ty| ty.mode == Mode::Function));
}

#[test]
fn zero_iteration_loop_retains_the_prebranch_nonfunction_path() {
    // Loop inference may make the binding opaque. It must never claim
    // every path installs a function when the loop can run zero times.
    let (_, scope) = check_with_scope(
        "g <- NULL\nif (TRUE) { for (i in integer(0)) g <- function(x) x } else g <- function(x) x\n",
    );
    let ty = scope.get("g").unwrap();
    assert!(
        ty.mode == Mode::Opaque
            || ty
                .members
                .as_ref()
                .is_some_and(|members| members.iter().any(|ty| ty.mode == Mode::Null))
    );
}

#[test]
fn compound_guard_refinements_cover_each_parameter_and_stay_in_the_branch() {
    let source = "f <- function(x = 'x', y = 'y') { if (is.character(x) || is.character(y)) 1L else { x$field; y$field }; x$field }; f()";
    let diagnostics = check(source);
    let dollars: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY061").collect();
    assert_eq!(dollars.len(), 1, "{diagnostics:?}");
    assert_eq!(
        &source[dollars[0].span.start..dollars[0].span.end],
        "x$field"
    );
    assert_eq!(dollars[0].span.start, source.rfind("x$field").unwrap());
}

#[test]
fn compound_guard_oracle_has_no_atomic_access_errors() {
    let diagnostics = check(include_str!(
        "../../testdata/oracle/compound_default_guards.R"
    ));
    assert!(
        diagnostics.iter().all(|d| d.code != "RY061"),
        "{diagnostics:?}"
    );
}

#[test]
fn length_lower_bound_guard_reaches_condition_rules() {
    // Issue #649 founding case: the guard proves length >= 2, so the
    // inner condition is a proven length error in R.
    let source = "f <- function(x) {\n  if (is.logical(x) && length(x) > 1L) {\n    if (x) 1L else 0L\n  }\n}";
    let diagnostics = check(source);
    let hits: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY001").collect();
    assert_eq!(hits.len(), 1, "{diagnostics:?}");
    assert_eq!(&source[hits[0].span.start..hits[0].span.end], "x");

    // Every spelling of the same bound: >=, mirrored, negated,
    // early-exit continuation, loop conditions, switch selectors.
    for source in [
        "f <- function(x) { if (length(x) >= 2L) { if (x) 1L } }",
        "f <- function(x) { if (1L < length(x)) { if (x) 1L } }",
        "f <- function(x) { if (!(length(x) < 2L)) { if (x) 1L } }",
        "f <- function(x) { if (length(x) <= 1L) stop('short'); if (x) 1L }",
        "f <- function(x) { if (!(length(x) > 1L)) stop('short'); if (x) 1L }",
        "f <- function(x, ready) { if (ready && length(x) > 1L && TRUE) { if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L) { while (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L) switch(x, a = 1L) }",
    ] {
        let diagnostics = check(source);
        assert_eq!(
            diagnostics.iter().filter(|d| d.code == "RY001").count(),
            1,
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn length_lower_bound_guard_controls_stay_silent() {
    for source in [
        // > 0 proves nonempty, not above one.
        "f <- function(x) { if (length(x) > 0L) { if (x) 1L } }",
        // The element, not the vector, is the condition.
        "f <- function(x) { if (length(x) > 1L) { if (x[[1]]) 1L } }",
        // Rebinding inside the branch replaces the narrowed type.
        "f <- function(x) { if (length(x) > 1L) { x <- TRUE; if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L) { x <- x[1]; if (x) 1L } }",
        // The bound is about another binding.
        "f <- function(x, y) { if (length(y) > 1L) { if (x) 1L } }",
        // A computed or fractional bound proves nothing here.
        "f <- function(x, k) { if (length(x) > k) { if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1.5) { if (x) 1L } }",
        // A rebound `length` is not base length.
        "length <- function(x) 5L\nf <- function(x) { if (length(x) > 1L) { if (x) 1L } }",
        "f <- function(x, length = function(y) 5L) { if (length(x) > 1L) { if (x) 1L } }",
        // `c()` controls matched after `...` are not elements, so
        // they add neither an exact element nor a lower bound.
        "a <- c(1L, use.names = FALSE)\nif (a) 1L",
        "a <- c(1L, recursive = FALSE)\nif (a) 1L",
        "f <- function(x) { if (length(x) > 0L) { y <- c(x, use.names = FALSE); if (y) 1L } }",
        // A `recursive` that may be TRUE can flatten an opaque `x` that
        // is a list (`list(1, NULL)` becomes length 1), and `length.out`
        // fixes the length whatever `x`'s bound.
        "f <- function(x, r) { if (length(x) > 1L) { y <- c(x, recursive = r); switch(y, a = 1L) } }",
        "f <- function(x) { if (length(x) > 1L) { y <- rep(x, times = 3, length.out = 1); if (y) 1L } }",
        // The scalar guard's screens (docs/scalar-guards.md) apply: a
        // `length` method or classed value may not report the storage
        // length, a project comparison may not compare, and a later
        // conjunct may rebind the subject.
        "length.foo <- function(x) 2L\nf <- function(x) { if (length(x) > 1L) { if (x) 1L } }",
        "f <- function() { x <- structure(TRUE, class = 'foo'); if (length(x) > 1L) { if (x) 1L } }",
        "`>` <- function(e1, e2) TRUE\nf <- function(x) { if (length(x) > 1L) { if (x) 1L } }",
        "f <- function(x, y) { if (length(x) > 1L && { x <- y; TRUE }) { if (x) 1L } }",
        // An argument that may be empty empties these results.
        "f <- function(x, y) { if (length(x) > 1L) { z <- file.path(x, y); if (c(z, 'TRUE')) 1L } }",
        "f <- function(x, y) { if (length(x) > 1L) { z <- paste0(x, y, recycle0 = TRUE); if (c(z, 'TRUE')) 1L } }",
        "f <- function(x, y) { if (length(x) > 1L) { z <- sprintf('%s-%s', x, y); if (c(z, 'TRUE')) 1L } }",
        "f <- function(x) { if (length(x) > 1L && { length(x) <- 1L; TRUE }) { if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L && { base::assign('x', TRUE); TRUE }) { if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L && { assign(value = TRUE, x = 'x'); TRUE }) { if (x) 1L } }",
        "f <- function(x) { if (length(x) > 1L) { y <- x == c(integer()); if (c(y, TRUE)) 1L } }",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY001"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn recursive_c_that_may_flatten_a_list_claims_no_list_mode() {
    // `c(list(1, "x"), recursive = TRUE)` is the character vector
    // c("1", "x"), not a list.
    let (_, scope) = check_with_scope("y <- c(list(1, 'x'), recursive = TRUE)\n");
    let y = scope.get("y").expect("y should be bound");
    assert_ne!(y.mode, Mode::List, "{y:?}");
    assert_eq!(y.length, Length::Unknown, "{y:?}");
}

#[test]
fn length_lower_bound_propagates_through_construction_and_joins() {
    // Choosing between length-2 and length-3 vectors keeps "at least
    // 2" through the join and the negation; a logical `if` condition
    // with a proven length above one is RY002.
    let diagnostics = check(
        "f <- function(flag) { x <- if (flag) c(TRUE, FALSE) else c(TRUE, FALSE, TRUE); if (!x) 1L }",
    );
    assert_eq!(
        diagnostics.iter().filter(|d| d.code == "RY002").count(),
        1,
        "{diagnostics:?}"
    );

    // c() sums lower bounds; rep() scales them.
    for source in [
        "f <- function(x) { if (length(x) > 1L) { y <- c(x, TRUE); if (y) 1L } }",
        "f <- function(x) { if (length(x) > 1L) { y <- rep(x, 2); if (y) 1L } }",
    ] {
        let diagnostics = check(source);
        assert_eq!(
            diagnostics.iter().filter(|d| d.code == "RY001").count(),
            1,
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn length_lower_bound_survives_return_disjunction_and_opaque_join() {
    // Issue #838: a `return()` exit, a false `||` before an early exit,
    // and a join with an opaque bounded value all keep "at least 2".
    for source in [
        "f <- function(x) { if (length(x) <= 1L) return(NULL); if (x) 1L }",
        "f <- function(x) { if (!(length(x) > 1L)) return(invisible()); while (x) break }",
        "f <- function(x, y) { if (length(x) <= 1L || is.null(y)) stop('short'); if (x) 1L }",
        "f <- function(x, y) { if (is.null(y) || length(x) <= 1L) stop('short'); if (x) 1L }",
        // A scalar-length disjunct about another value keeps the bound.
        "f <- function(x, y) { if (length(x) <= 1L || length(y) != 1L) stop('bad'); if (x) 1L }",
        "f <- function(x, y, z) { if (length(x) <= 1L || length(y) != 1L || is.null(z)) stop('bad'); if (x) 1L }",
        "f <- function(x, flag) { if (length(x) > 1L) { y <- if (flag) x else c(TRUE, FALSE); if (y) 1L } }",
        "f <- function(x, flag) { if (length(x) > 1L) { y <- if (flag) c('a', 'b', 'c') else x; switch(y, a = 1L) } }",
    ] {
        let diagnostics = check(source);
        assert_eq!(
            diagnostics.iter().filter(|d| d.code == "RY001").count(),
            1,
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn length_lower_bound_exit_controls_stay_silent() {
    for source in [
        // The exit runs when the vector is long, or the arm continues.
        "f <- function(x) { if (length(x) > 1L) return(NULL); if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L) x <- TRUE; if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L) return(NULL) else x <- x[1]; if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L) lapply(1, function(i) return(i)); if (x) 1L }",
        // A project `return` is an ordinary call that continues.
        "f <- function(x) { return <- function(v) v; if (length(x) <= 1L) return(NULL); if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L) { return <- function(v) v; return(NULL) }; if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L) { `return` <- function(v) v; return(NULL) }; if (x) 1L }",
        // A defaulted parameter keeps its omitted-call type.
        "f <- function(x = NULL) { if (length(x) <= 1L) return(NULL); if (x) 1L }",
        // The bound is used up, rebound, or about another value.
        "f <- function(x) { if (length(x) <= 1L) return(NULL); if (x[[1]]) 1L }",
        "f <- function(x) { if (length(x) <= 1L) return(NULL); x <- x[1]; if (x) 1L }",
        "f <- function(x, k) { if (length(x) <= k) return(NULL); if (x) 1L }",
        // A false `&&` proves neither side; a true `||` proves nothing.
        "f <- function(x, y) { if (length(x) <= 1L && is.null(y)) stop('short'); if (x) 1L }",
        "f <- function(x, y) { if (length(x) > 1L || is.null(y)) stop('long'); if (x) 1L }",
        "f <- function(x) { if (length(x) <= 1L || { x <- TRUE; FALSE }) stop('short'); if (x) 1L }",
        // The scalar-length disjunct is about `x` itself.
        "f <- function(x, y) { if (length(y) <= 1L || length(x) != 1L) stop('bad'); if (x) 1L }",
        // A join with a scalar, an unbounded, or an unguarded value.
        "f <- function(x, flag) { if (length(x) > 1L) { y <- if (flag) x else TRUE; if (y) 1L } }",
        "f <- function(x, z, flag) { if (length(x) > 1L) { y <- if (flag) x else z; if (y) 1L } }",
        "f <- function(x, flag) { y <- if (flag) x else c(TRUE, FALSE); if (y) 1L }",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY001"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn unseen_guard_exit_nested_if_pipes_and_string_heads_silence_ry001() {
    // Issue #1000 items 0, 1 (reversed guard), 3 (parity), 4 (pipes & string heads).
    let sources = [
        // Trailing nested `if` ending in unseen error helper (item 0).
        "row_count <- function(data, count = NULL, verbose = TRUE) {\n\
           if (is.null(count)) {\n\
             if (verbose) insight::format_error(\"`count` must not be NULL.\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Trailing nested `if`/`else` with unseen helper in inner `else` arm.
        "row_count <- function(data, count = NULL, verbose = TRUE) {\n\
           if (is.null(count)) {\n\
             if (verbose) message(\"null\") else insight::format_error(\"bad\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Reversed guard where the `else` arm carries NULL and ends in an unseen call.
        "row_count <- function(data, count = NULL) {\n\
           if (!is.null(count)) { count } else { insight::format_error(\"bad\") }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Magrittr and native pipes ending in an unseen call (item 4).
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" %>% insight::format_error() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" |> insight::format_error() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" %>% insight::format_error }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // String call head for an unseen function (item 4).
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"unseen_error\"(\"bad\") }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Sibling inner arm binding or self-assignment target must not mask the call head.
        "row_count <- function(data, count = NULL, flag = TRUE) {\n\
           if (is.null(count)) {\n\
             if (flag) helper() else helper <- function() message(\"ok\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { helper <- helper() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Inner guard refines NULL out of the outer arm's final view, but entry + call site carried NULL.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count) || is.null(data)) {\n\
             if (is.null(count)) insight::format_error(\"bad\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Inner guard over the same `x` as its enclosing guard still refines `x` inside the outer arm.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             if (is.null(count)) insight::format_error(\"bad\")\n\
             if (is.na(count)) 1 else 2\n\
           }\n\
         }\n\
         row_count(iris)",
        // Nested `{ ... }` blocks ending in an unseen call (#1014).
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { { insight::format_error(\"bad\") } }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Error-callback parameter whose body is unknown (#1014).
        "row_count <- function(data, count = NULL, on_err) {\n\
           if (is.null(count)) on_err(\"bad\")\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Error-callback parameter shadowing a seen stub name (#1014).
        "row_count <- function(data, count = NULL, message) {\n\
           if (is.null(count)) message(\"bad\")\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
    ];
    for source in sources {
        let file = parse_file("test.R", source);
        for journal_branches in [true, false] {
            let mut checker = Checker::new("test.R");
            checker.journal_branches = journal_branches;
            let diagnostics = checker.check(&file);
            assert!(
                diagnostics.iter().all(|d| d.code != "RY001"),
                "journal={journal_branches} {source}: {diagnostics:?}"
            );
        }
    }
}

#[test]
fn unseen_guard_exit_negative_controls_still_report_ry001() {
    // Issue #1000 items 1 (per-arm gating), 2 (backtick heads), 4 (seen pipes/strings),
    // 5 (arm-local helpers), and 3 (journal vs cloned-scope parity).
    let sources = [
        // Item 1a: `else` arm is non-NULL; NULL arm continues -> RY001 must fire.
        "f <- function(z) z\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { f(count) } else { y <- 1; insight::format_error(\"bad\") }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Item 1b: `then` arm is non-NULL (`!is.null`); NULL path continues -> RY001 must fire.
        "row_count <- function(data, count = NULL) {\n\
           if (!is.null(count)) { y <- 1; insight::format_error(\"bad\") }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Item 2: backticked project helper and backticked typeshed call are seen.
        "helper <- function() message(\"null\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { `helper`() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { `message`(\"null\") }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Item 4: string call head and pipe to a seen helper still report RY001.
        "helper <- function() message(\"null\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"helper\"() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"null\" %>% message() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Item 5: arm-local helper (direct and inside nested `if`) is visible, not unseen.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             helper <- function() message(\"null\")\n\
             helper()\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Overwritten callback parameter is a known local function, not unseen (#1014).
        "row_count <- function(data, count = NULL, on_err) {\n\
           on_err <- function(msg) message(msg)\n\
           if (is.null(count)) on_err(\"bad\")\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Trailing empty block after an unseen call is not a tail unseen exit (#1014).
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { { insight::format_error(\"bad\") }; {} }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL, verbose = TRUE) {\n\
           if (is.null(count)) {\n\
             if (verbose) {\n\
               helper <- function() message(\"null\")\n\
               helper()\n\
             }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Inner non-NULL or dead (`if (FALSE)`) guard does not exit the outer NULL path.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             if (!is.null(count)) insight::format_error(\"bad\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             if (FALSE) insight::format_error(\"bad\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Expression-position inner non-NULL / dead `if`.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             y <- if (!is.null(count)) insight::format_error(\"bad\")\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Stopping sibling leaves the NULL arm as the sole reaching continuation.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) external::log(\"missing\") else stop(\"bad\")\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) external::log(\"missing\") else \"bad\" |> stop()\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) external::log(\"missing\") else \"stop\"(\"bad\")\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Backtick-defined stopping sibling resolves via `Callee` + `select_in`.
        "`reject` <- function(...) stop(\"bad\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) external::log(\"missing\") else \"bad\" |> reject()\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Non-NULL inner arm introducing a fresh NULL does not propagate out to the outer guard.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             if (!is.null(count)) { count <- NULL; external::log(\"reset\") }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Quoted pipe LHS and leading-dot magrittr functional sequence do not diverge.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) stop(\"bad\") |> quote()\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) . %>% stop()\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Arm-local helper shadowing a stopping project helper does not diverge on a pipe.
        "reject <- function(...) stop(\"bad\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             reject <- function(...) message(\"still null\")\n\
             \"missing\" |> reject()\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Nested arm shadowing a stopping project helper with a stopping sibling still reaches NULL.
        "reject <- function(...) stop(\"bad\")\n\
         row_count <- function(data, count = NULL, flag = TRUE) {\n\
           if (is.null(count)) {\n\
             if (flag) {\n\
               reject <- function(...) message(\"still null\")\n\
               \"missing\" |> reject()\n\
             } else {\n\
               stop(\"bad\")\n\
             }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Unseen call after `stop()` in an inner arm is unreachable and does not exit the outer NULL path.
        "row_count <- function(data, count = NULL, flag = TRUE) {\n\
           if (is.null(count)) {\n\
             if (flag) { stop(\"bad\"); insight::format_error(\"unreachable\") }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        "row_count <- function(data, count = NULL, flag = TRUE) {\n\
           if (is.null(count)) {\n\
             if (flag) { value <- stop(\"bad\"); insight::format_error(\"unreachable\") }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Arm-local helper shadowed and later overwritten with a non-function still does not diverge.
        "reject <- function(...) stop(\"bad\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) {\n\
             reject <- function(...) message(\"still null\")\n\
             \"missing\" |> reject()\n\
             reject <- 1L\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Later write to `stop` does not retroactively mask an earlier unshadowed `stop()`.
        "row_count <- function(data, count = NULL, flag = TRUE) {\n\
           if (is.null(count)) {\n\
             if (flag) { value <- stop(\"bad\"); stop <- 1L; insight::format_error(\"unreachable\") }\n\
           }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Project helper that locally shadows `stop` does not diverge.
        "reject <- function(...) { stop <- message; stop(\"still null\") }\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" |> reject() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Later assignment in a collected helper does not mask an earlier `stop()`, so sibling diverges.
        "reject <- function(...) { stop(\"bad\"); stop <- message }\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) external::log(\"missing\") else \"bad\" |> reject()\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Project-defined `stop()` shadows `base::stop` and does not inherit its `no_return` stub.
        "stop <- function(...) message(\"not an error\")\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" |> stop() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Collected helper with an early `return()` before `stop()` may return to its caller.
        "reject <- function(...) {\n\
           if (getOption(\"allow_missing\", TRUE)) return(NULL)\n\
           stop(\"missing\")\n\
         }\n\
         row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { \"bad\" |> reject() }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
        // Pipe placeholder extraction after an unseen LHS call is not a tail unseen exit.
        "row_count <- function(data, count = NULL) {\n\
           if (is.null(count)) { external::rows() |> _$col }\n\
           if (is.na(count)) 1 else 2\n\
         }\n\
         row_count(iris)",
    ];
    for source in sources {
        let file = parse_file("test.R", source);
        for journal_branches in [true, false] {
            let mut checker = Checker::new("test.R");
            checker.journal_branches = journal_branches;
            let diagnostics = checker.check(&file);
            assert!(
                diagnostics.iter().any(|d| d.code == "RY001"),
                "expected RY001 (journal={journal_branches}) for:\n{source}\ngot: {diagnostics:?}"
            );
        }
    }
}

#[test]
fn unseen_guard_exit_qualified_project_helper_is_seen() {
    // Issue #1000 item 2: `mypkg::helper()` resolves to a project function in `mypkg`,
    // so it is NOT misclassified as an unseen exit helper.
    let source = "\
helper <- function() message(\"null\")
row_count <- function(data, count = NULL) {
  if (is.null(count)) { mypkg::helper() }
  if (is.na(count)) 1 else 2
}
row_count(iris)
";
    let file = parse_file("R/row_count.R", source);
    for journal_branches in [true, false] {
        let mut checker = Checker::new("R/row_count.R");
        checker.set_package_facts(ry_workspace::PackageFacts {
            source_package: Some("mypkg".to_string()),
            ..Default::default()
        });
        checker.journal_branches = journal_branches;
        let diagnostics = checker.check(&file);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY001"),
            "expected RY001 (journal={journal_branches}), got: {diagnostics:?}"
        );
    }
}

#[test]
fn unseen_guard_exit_preserves_union_guard_and_complement_types() {
    // Issue #1000 item 6: unseen-exit refinement preserves union-guard facts
    // and non-NULL complement types instead of clobbering to `RType::unknown()`.
    let rebind_before_unseen = "\
x <- NULL
if (is.null(x)) {
  x <- 1L
  unseen_logger(\"assigned default\")
}
";
    let union_complement = "\
flag <- sample(c(TRUE, FALSE), 1)
x <- if (flag) 1.0 else NULL
if (is.null(x)) {
  insight::format_error(\"must not be NULL\")
}
";
    let non_null_arm_introduces_null = "\
flag <- sample(c(TRUE, FALSE), 1)
x <- if (flag) 1.0 else NULL
if (is.null(x)) {
  x <- 1L
} else {
  x <- NULL
  external::log(\"reset\")
}
";
    for (source, expected_mode) in [
        (rebind_before_unseen, Mode::Integer),
        (union_complement, Mode::Double),
        (non_null_arm_introduces_null, Mode::Union),
    ] {
        let file = parse_file("test.R", source);
        for journal_branches in [true, false] {
            let mut checker = Checker::new("test.R");
            checker.journal_branches = journal_branches;
            let (_diags, scope) = checker.check_with_scope(&file);
            assert_eq!(
                scope.get("x").map(|ty| ty.mode),
                Some(expected_mode),
                "journal={journal_branches} {source}: scope x = {:?}",
                scope.get("x")
            );
        }
    }
    // Concrete non-NULL mode narrowing survives an unseen exit on a NULL-defaulted formal.
    let concrete_mode = "\
f <- function(x = NULL) {
  if (!is.character(x)) insight::format_error(\"bad\")
  sqrt(x)
}
f()
";
    let file = parse_file("test.R", concrete_mode);
    for journal_branches in [true, false] {
        let mut checker = Checker::new("test.R");
        checker.journal_branches = journal_branches;
        let diagnostics = checker.check(&file);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY092"),
            "expected RY092 (journal={journal_branches}), got: {diagnostics:?}"
        );
    }
}
