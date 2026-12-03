//! Scalar facts from `stopifnot()` and loop-carried vector paths (RY032,
//! and the opt-in parameter guess RY130).

use super::*;

/// Oracle fixtures owned by this feature. Each one's `# oracle:` header pins
/// the scalar-length warning: `must-warn RY032` or `must-warn RY130`
/// requires that code, `must-pass` forbids both.
fn scalar_flow_fixture(name: &str) -> bool {
    let prefixes = [
        "assertion_",
        "branch_subject_",
        "loop_mirrored_",
        "loop_vector_",
        "masked_parenthesis_",
        "masked_short_circuit_",
        "modelbased_option_",
        "stopifnot_",
    ];
    name.ends_with(".R") && prefixes.iter().any(|prefix| name.starts_with(prefix))
}

/// RY032 (a proven vector) or RY130 (a parameter of unknown length): the
/// scalar facts under test suppress both.
fn is_scalar_length(code: &str) -> bool {
    matches!(code, "RY032" | "RY130")
}

fn warns_scalar_length(source: &str) -> bool {
    check(source).iter().any(|d| is_scalar_length(d.code))
}

/// A function body that asserts `x` is scalar, runs `between`, then reads
/// `x` in a later `||`.
fn asserted_then(between: &str) -> String {
    format!(
        "f <- function(x = 1L) {{ stopifnot(x > 0 && TRUE); {between}; if (is.null(x) || x == 1L) TRUE else FALSE }}"
    )
}

#[test]
fn scalar_flow_fixtures_match_their_oracle_tags() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/oracle");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("read oracle fixtures")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| scalar_flow_fixture(name))
        .collect();
    names.sort();
    assert!(names.len() > 30, "fixture discovery broke: {names:?}");
    let failures: Vec<_> = names
        .iter()
        .filter_map(|name| {
            let source = std::fs::read_to_string(dir.join(name)).expect("read fixture");
            let expected = match source.lines().next() {
                Some("# oracle: must-warn RY032") => Some("RY032"),
                Some("# oracle: must-warn RY130") => Some("RY130"),
                Some("# oracle: must-pass") => None,
                other => return Some(format!("{name}: unexpected tag {other:?}")),
            };
            // A must-warn fixture with several `is.null(x) || x == 1L`
            // consumers needs its code on each of them, not just one; a
            // must-pass fixture gets neither code.
            let diagnostics = check(&source);
            let lines: Vec<_> = diagnostics
                .iter()
                .filter(|d| match expected {
                    Some(code) => d.code == code,
                    None => is_scalar_length(d.code),
                })
                .map(|d| d.span.line)
                .collect();
            let consumers: Vec<_> = source
                .lines()
                .enumerate()
                .filter(|(_, line)| line.contains("is.null(x) || x == 1L"))
                .map(|(index, _)| index)
                .collect();
            let satisfied = if expected.is_none() {
                lines.is_empty()
            } else if consumers.is_empty() {
                !lines.is_empty()
            } else {
                consumers.iter().all(|line| lines.contains(line))
            };
            (!satisfied).then(|| format!("{name}: expected {expected:?}, got lines {lines:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn stopifnot_scalar_guard_carries_to_a_later_short_circuit() {
    for source in [
        "prepend <- function(x, values, before = NULL) { n <- length(x); stopifnot(is.null(before) || (before > 0 && before <= n)); if (is.null(before) || before == 1) c(values, x) else c(x, values) }",
        "f <- function(x) { stopifnot(is.null(x) || length(x) == 1L); if (is.null(x) || x == 1L) TRUE else FALSE }",
        "f <- function(x) { stopifnot(is.null(x) || (x > 0 && x <= 3)); if (is.null(x) || x == 1L) TRUE else FALSE }",
        "f <- function(x) { n <- 3L; stopifnot(is.null(x) || (x > 0 && x <= n)); if (is.null(x) || x == 1L) TRUE else FALSE }",
        "f <- function(x = NULL) { stopifnot(is.null(x) || (x > 0 && x <= 3L)); if (is.null(x) || x == 1L) TRUE else FALSE }; f()",
        "f <- function(x) { stopifnot(x > 0 && TRUE); if (is.null(x) || x == 1L) TRUE else FALSE }; f(1L)",
    ] {
        assert!(!warns_scalar_length(source), "{source}");
    }
    for source in [
        // stopifnot accepts a vector of TRUE values.
        "f <- function(x) { stopifnot(is.null(x) || x > 0); if (is.null(x) || x == 1L) TRUE else FALSE }",
        // A local stopifnot proves nothing.
        "stopifnot <- function(...) TRUE; f <- function(x) { stopifnot(is.null(x) || length(x) == 1L); if (is.null(x) || x == 1L) TRUE else FALSE }",
        // An S3 length or comparison method may lie about the length.
        "length.foo <- function(x) 1L; f <- function(x) { stopifnot(is.null(x) || length(x) == 1L); if (is.null(x) || x == 1L) TRUE else FALSE }",
        "`>.foo` <- function(e1, e2) TRUE; f <- function(x) { stopifnot(is.null(x) || (x > 0 && x <= 3)); if (is.null(x) || x == 1L) TRUE else FALSE }",
        // A later assertion argument replaces the checked value.
        "f <- function(x) { stopifnot(is.null(x) || length(x) == 1L, { x <- c(1L, 2L); TRUE }); if (is.null(x) || x == 1L) TRUE else FALSE }",
        // The assertion RHS may run arbitrary code.
        "f <- function(x, mutate) { stopifnot(is.null(x) || (x > 0 && mutate())); if (is.null(x) || x == 1L) TRUE else FALSE }",
        // Another formal's default may rebind x when forced.
        "f <- function(x, n = { x <- c(1L, 2L); 3L }) { stopifnot(is.null(x) || (x > 0 && x <= n)); if (is.null(x) || x == 1L) TRUE else FALSE }; f(1L)",
        // The subject's own default may rebind it when forced.
        "f <- function(x = { x <- c(1L, 2L); 1L }) { stopifnot(length(x) == 1L); if (is.null(x) || x == 1L) TRUE else FALSE }; f()",
    ] {
        assert!(warns_scalar_length(source), "{source}");
    }
}

#[test]
fn pinned_purrr_prepend_keeps_its_scalar_fact() {
    let source = "prepend <- function(x, values, before = NULL) {\n  lifecycle::deprecate_warn(\"1.0.0\", \"prepend()\", I(\"append(after = 0)\"))\n\n  n <- length(x)\n  stopifnot(is.null(before) || (before > 0 && before <= n))\n\n  if (is.null(before) || before == 1) {\n    c(values, x)\n  } else {\n    c(x[1:(before - 1)], values, x[before:n])\n  }\n}\n";
    assert!(!warns_scalar_length(source));
}

#[test]
fn scalar_fact_needs_a_known_search_path_and_predicate_arguments() {
    let body = "f <- function(x = NULL) { stopifnot(is.null(x) || (x > 0 && x <= 2L)); if (is.null(x) || x == 1L) TRUE else FALSE }; f()";
    assert!(!warns_scalar_length(body));
    for ambient in ["library(stats)", "attach(list())"] {
        assert!(
            warns_scalar_length(&format!("{ambient}\n{body}")),
            "{ambient}"
        );
    }
    let guard = "is.null(x) || length(x) == 1L";
    let consumer = "if (is.null(x) || x == 1L) TRUE else FALSE";
    assert!(warns_scalar_length(&format!(
        "f <- function(x) {{ stopifnot(local = {guard}); {consumer} }}"
    )));
    assert!(!warns_scalar_length(&format!(
        "f <- function(x) {{ stopifnot(named_condition = {guard}); {consumer} }}"
    )));
    assert!(warns_scalar_length(
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { stopifnot(local = length(x) == 1L); if (x == 1L && TRUE) i; x <- 1L } }"
    ));
}

#[test]
fn partial_stub_keeps_scalar_proof_until_unlisted_call_runs() {
    // A partial stub (`withr` is marked `"partial": true`) keeps unlisted
    // exports open for RY010 without claiming unknown binding effects (#945).
    let prepend = "library(withr)\n\
        prepend <- function(x, values, before = NULL) {\n\
          n <- length(x)\n\
          stopifnot(is.null(before) || (before > 0 && before <= n))\n\
          if (is.null(before) || before == 1) c(values, x) else c(x, values)\n\
        }\n";
    assert!(!warns_scalar_length(prepend));

    // Calling an unlisted export from that partial stub before the assertion
    // still marks effects unknown and drops the proof.
    let with_unlisted_call = "library(withr)\n\
        prepend <- function(x, values, before = NULL) {\n\
          n <- length(x)\n\
          some_unlisted_withr_helper()\n\
          stopifnot(is.null(before) || (before > 0 && before <= n))\n\
          if (is.null(before) || before == 1) c(values, x) else c(x, values)\n\
        }\n";
    assert!(warns_scalar_length(with_unlisted_call));

    // A workspace-level partial-stub import sentinel behaves the same way,
    // while keeping unlisted names free of RY010.
    let diags = check_with(
        "prepend <- function(x, values, before = NULL) {\n\
           n <- length(x)\n\
           stopifnot(is.null(before) || (before > 0 && before <= n))\n\
           if (is.null(before) || before == 1) c(values, x) else c(x, values)\n\
         }\n\
         val <- unlisted_partial_export\n",
        |c| {
            c.set_external_bindings(HashSet::from([
                ry_core::PARTIAL_STUB_BINDINGS_OPEN.to_string()
            ]));
        },
    );
    assert!(
        diags
            .iter()
            .all(|d| !is_scalar_length(d.code) && d.code != "RY010"),
        "unexpected diagnostics under partial stub sentinel: {diags:?}"
    );
}

#[test]
fn only_safe_base_calls_keep_the_scalar_fact() {
    for between in [
        "length(x)",
        "is.na(x)",
        "identical(x, 1L)",
        "g <- function() assign('x', c(1L, 2L), envir = parent.frame())",
        // A literal message runs no project code without a
        // conditionMessage method.
        "message('checked')",
        "message('checked', appendLF = FALSE)",
        // A project helper with literal actuals whose body reads only
        // literals and formals (#647).
        "g <- function() NULL; g()",
        "g <- function(a) a; g(1L)",
        "(function() NULL)()",
        // Its `<<-` targets drop only their own facts.
        "g <- function() y <<- 1L; g()",
    ] {
        assert!(!warns_scalar_length(&asserted_then(between)), "{between}");
    }
    // Every other call may install a binding, even when it is harmless.
    for between in [
        "assign('x', c(1L, 2L))",
        "message(x)",
        // Deliberately misspelled: R matches formals after `...` exactly,
        // so `appendL` is payload, not the `appendLF` control.
        "message('checked', appendL = FALSE)",
        "print(x)",
        "as.character(x)",
        "do.call(identity, list(1L))",
        "(base::identity(base::identity))(1L)",
        "g <- function(a) NULL; g(x)",
        "g <- function() get('y'); g()",
        "tryCatch(1L, error = function(e) NULL)",
        "local(NULL)",
        "length <- function(x) 1L; length(x)",
        "x[2L] <- 2L",
    ] {
        assert!(warns_scalar_length(&asserted_then(between)), "{between}");
    }
    let helper = "helper <- function(...) NULL\n";
    assert!(!warns_scalar_length(&format!(
        "{helper}{}",
        asserted_then("helper()")
    )));
    assert!(warns_scalar_length(
        "f <- function(g, x = 1L) { stopifnot(x > 0 && TRUE); g(); if (is.null(x) || x == 1L) TRUE else FALSE }"
    ));
    // A call before the assertion that may replace bindings keeps it from
    // proving anything. Audited base calls (a literal `message`), inert
    // project helpers, base `I()`, and a call into another package's
    // namespace leave it free to prove the fact.
    let guard = "stopifnot(x > 0 && TRUE); if (is.null(x) || x == 1L) TRUE else FALSE }";
    for before in [
        "helper(x)",
        "own::helper()",
        "pkg::run(function() NULL)",
        // Every package sharing the base stub database counts as base.
        "graphics::plot.new()",
        "grDevices::dev.off()",
    ] {
        let source = format!("{helper}f <- function(x = 1L) {{ {before}; {guard}");
        assert!(warns_scalar_length(&source), "{before}");
    }
    for before in [
        "I('a')",
        "lifecycle::deprecate_warn('1.0.0', 'f()', I('g()'))",
        "message('start')",
        "base::message('start')",
        "helper()",
    ] {
        let source = format!("{helper}f <- function(x = 1L) {{ {before}; {guard}");
        assert!(!warns_scalar_length(&source), "{before}");
    }
    // After the assertion, even those calls end the fact.
    assert!(warns_scalar_length(&asserted_then("pkg::run()")));
    assert!(warns_scalar_length(&asserted_then("I(x)")));
    // An unsafe call inside an `&&` operand reaches the continuation.
    assert!(warns_scalar_length(
        "f <- function(g, x = 1L) { stopifnot(x > 0 && TRUE); if (TRUE && g()) NULL; if (is.null(x) || x == 1L) TRUE else FALSE }"
    ));
    // A non-literal default on any formal blocks the fact.
    assert!(warns_scalar_length(
        "f <- function(x = 1L, n = 2L + 1L) { stopifnot(x > 0 && TRUE); if (is.null(x) || x == 1L) TRUE else FALSE }"
    ));
}

#[test]
fn cross_file_helpers_drop_the_scalar_fact() {
    let mut project = Project::new();
    project.add_file(
        "helper.R".into(),
        parse_file("helper.R", "install <- function(env) invisible(NULL)\n"),
    );
    project.add_file(
        "consumer.R".into(),
        parse_file(
            "consumer.R",
            "f <- function(x = 1L) { stopifnot(x > 0 && TRUE); install(environment()); if (is.null(x) || x == 1L) TRUE else FALSE }\n",
        ),
    );
    let warned = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .any(|d| is_scalar_length(d.code));
    assert!(warned, "a project helper may install a caller binding");
}

#[test]
fn warm_helper_body_edit_matches_cold_scalar_facts() {
    let consumer = "f <- function(x = 1L) { stopifnot(x > 0 && TRUE); noop(); if (is.null(x) || x == 1L) TRUE else FALSE }\n";
    let warned = |diagnostics: Vec<(String, Vec<Diagnostic>)>| {
        diagnostics
            .into_iter()
            .flat_map(|(_, diagnostics)| diagnostics)
            .any(|d| is_scalar_length(d.code))
    };
    let mut project = Project::new();
    project.add_file(
        "helper.R".into(),
        parse_file("helper.R", "noop <- function() NULL\n"),
    );
    project.add_file("consumer.R".into(), parse_file("consumer.R", consumer));
    assert!(!warned(project.check_incremental()));
    for (body, expected) in [
        (
            "noop <- function() assign('x', 1:2, envir = parent.frame())\n",
            true,
        ),
        ("noop <- function() NULL\n", false),
    ] {
        project.update_file("helper.R".into(), Arc::new(parse_file("helper.R", body)));
        let warm_warned = warned(project.check_incremental());
        let mut cold = Project::new();
        cold.add_file("helper.R".into(), parse_file("helper.R", body));
        cold.add_file("consumer.R".into(), parse_file("consumer.R", consumer));
        assert_eq!(warm_warned, expected, "{body}");
        assert_eq!(warned(cold.check()), expected, "{body}");
    }
}

#[test]
fn s4_length_methods_gate_only_scalar_facts() {
    // testthat's own tests define an S4 `length` method; that must not turn
    // its `length(x) == 1 && is.na(x)` guard into a new RY032.
    let s4 = "setMethod(\"length\", \"Thing\", function(x) 5L)\n";
    let guard = format!("{s4}is_na <- function(x) length(x) == 1 && is.na(x)\n");
    assert!(!warns_scalar_length(&guard));
    assert!(warns_scalar_length(&format!(
        "{s4}{}\n",
        asserted_then("NULL")
    )));
}

#[test]
fn stopifnot_narrows_every_argument_not_rebound_later() {
    let (_, scope) = check_with_scope(
        "x <- if (runif(1) > 0.5) 1L else c(\"a\", \"b\")\n\
         stopifnot(is.character(x), length(x) > 0)\n",
    );
    assert_eq!(scope.get("x").map(|ty| ty.mode), Some(Mode::Character));
    let (_, scope) = check_with_scope(
        "x <- if (runif(1) > 0.5) 1L else c(\"a\", \"b\")\n\
         stopifnot(is.character(x), { x <- 1L; TRUE })\n",
    );
    assert_eq!(scope.get("x").map(|ty| ty.mode), Some(Mode::Integer));
}

#[test]
fn superassignment_keeps_its_main_binding_behaviour() {
    let diagnostics = check("f <- function() { flag <<- TRUE; if (flag) 1 }\n");
    assert!(
        diagnostics.iter().all(|d| d.code != "RY010"),
        "{diagnostics:?}"
    );
    let codes: Vec<_> = check("x <<- c(1L, 2L)\nx && TRUE\n")
        .iter()
        .map(|d| d.code)
        .filter(|code| is_scalar_length(code))
        .collect();
    assert_eq!(
        codes,
        ["RY032"],
        "a proven vector is RY032, not the RY130 guess"
    );
}

#[test]
fn loop_vector_path_survives_aliases_and_joins() {
    for source in [
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) x <- 1L; if (x == 1L && TRUE) x }",
        "f <- function(xs, flag) { x <- c(1L, 2L); for (i in xs) { if (flag) x <- 1L; if (x == 1L && TRUE) i } }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { y <- x; if (y == 1L && TRUE) i; x <- 1L } }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { y <- x; z <- y; if (z == 1L && TRUE) i; x <- 1L } }",
        "`(` <- function(x) TRUE; f <- function(xs) { x <- c(1L, 2L); for (i in xs) { if ((length(x) == 1L)) { if (x == 1L && TRUE) i }; x <- 1L } }",
        "`(` <- function(x) TRUE; f <- function(xs) { x <- c(1L, 2L); for (i in xs) { stopifnot((length(x) == 1L)); if (x == 1L && TRUE) i; x <- 1L } }",
    ] {
        assert!(warns_scalar_length(source), "{source}");
    }
    for source in [
        "f <- function(xs) { original <- 1L; alias <- original; for (i in xs) { if (alias == 1L && TRUE) i; alias <- 1L } }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { x <- 1L; if (x == 1L && TRUE) i } }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { if (length(x) == 1L) { if (x == 1L && TRUE) i }; x <- 1L } }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { if ((length(x) == 1L)) { if (x == 1L && TRUE) i }; x <- 1L } }",
        "f <- function(xs, flag) { x <- c(1L, 2L); for (i in xs) { if (flag) x <- 1L else x <- 1L; if (x == 1L && TRUE) i } }",
        "f <- function() { x <- c(1L, 2L); for (i in 1L) x <- 1L; if (x == 1L && TRUE) x }",
        "f <- function(xs) { x <- c(1L, 2L); for (i in xs) { stopifnot(length(x) == 1L); if (x == 1L && TRUE) i; x <- 1L } }",
        "`||` <- function(x, y) TRUE; f <- function(xs) { x <- c(1L, 2L); for (i in xs) { y <- x; if (y == 1L || FALSE) i; x <- 1L } }",
        "`-` <- function(y) 1L; f <- function() { x <- c(1L, 2L); for (i in integer()) x <- 1L; x < -1L && TRUE }",
        "f <- function() { x <- structure(c(1L, 2L), class = 'foo'); for (i in integer()) x <- 1L; x < -1L && TRUE }",
    ] {
        assert!(!warns_scalar_length(source), "{source}");
    }
}

#[test]
fn deferred_and_child_scopes_hold_no_stale_scalar_facts() {
    let mut scope = Scope::default();
    scope.insert("x", RType::scalar(Mode::Integer));
    scope.mark_scalar_asserted("x");
    scope.mark_loop_vector("x");
    let child = scope.independent_execution_scope();
    assert!(child.scalar_asserted_bindings.is_empty() && child.loop_vector_bindings.is_empty());
    // Exit code neither keeps nor proves a fact while the body is unwalked.
    assert!(warns_scalar_length(
        "f <- function(x) { on.exit({ stopifnot(length(x) == 1L); if (is.null(x) || x == 1L) TRUE }); x[2L] <- 2L }"
    ));
    // A reachable child scope that lost a fact loses it for the parent.
    for between in [
        "if (TRUE && pkg::run()) NULL",
        "y <- if (x > 0) pkg::run() else NULL",
    ] {
        assert!(warns_scalar_length(&asserted_then(between)), "{between}");
    }
}

#[test]
fn pre_assertion_exemption_needs_exported_calls_with_plain_values() {
    let guard = "stopifnot(x > 0 && TRUE); if (is.null(x) || x == 1L) TRUE else FALSE }";
    for (formals, before) in [
        ("g, x = 1L", "pkg::run(g)"),
        ("x = 1L", "pkg:::run()"),
        ("x = 1L", "h <- function() NULL; pkg::run(h)"),
    ] {
        let source = format!("f <- function({formals}) {{ {before}; {guard}");
        assert!(warns_scalar_length(&source), "{before}");
    }
    let source = format!("f <- function(x = 1L) {{ n <- 1L; pkg::run(n); {guard}");
    assert!(!warns_scalar_length(&source));
}

#[test]
fn stopifnot_controls_and_comparison_methods() {
    let consumer = "if (is.null(x) || x == 1L) TRUE else FALSE }";
    // A trailing `local` control leaves the last predicate in charge.
    assert!(!warns_scalar_length(&format!(
        "f <- function(x) {{ stopifnot(is.null(x) || length(x) == 1L, local = TRUE); {consumer}"
    )));
    // `exprs` evaluates quoted code, so it proves nothing.
    assert!(warns_scalar_length(&format!(
        "f <- function(x) {{ stopifnot(exprs = {{ is.null(x) || length(x) == 1L }}); {consumer}"
    )));
    // A project comparison method may make the loop operand scalar.
    assert!(!warns_scalar_length(
        "`==.foo` <- function(e1, e2) TRUE\nf <- function(xs) { x <- c(1L, 2L); for (i in xs) x <- 1L; if (x == 1L && TRUE) x }"
    ));
}

/// The #625 boundaries in docs/scalar-guards.md: the returned purrr guard
/// and tibble's aliased, loop-reassigned `.rows` stay quiet, and the
/// modelbased option replacement keeps the parameter-guard warning
/// (`modelbased_option_scalar_guard.R` is its R oracle).
#[test]
fn issue_625_boundaries_stay_as_documented() {
    // purrr R/superseded-simplify.R: the RHS runs only for length <= 1,
    // so it is never a vector; an empty `type` yields NA (#354).
    let is_mold = "is_mold <- function(type) {\n  modes <- c(\"numeric\", \"logical\", \"integer\", \"double\", \"complex\", \"character\", \"raw\")\n  length(type) > 1 || (!type %in% modes)\n}\nas_vector <- function(.x, .type) if (is_mold(.type)) 1 else 2\n";
    assert!(!warns_scalar_length(is_mold), "{is_mold}");
    // tibble R/tibble.R: unknown length alone stays quiet, through an
    // alias and loop reassignment or on the bare parameter.
    for source in [
        "f <- function(xs, .rows = NULL) {\n  first_size <- .rows\n  for (j in seq_along(xs)) {\n    current_size <- length(xs[[j]])\n    if (is.null(first_size)) {\n      first_size <- current_size\n    } else if (first_size == 1L && current_size != 1L) {\n      first_size <- current_size\n    }\n  }\n}\n",
        "f <- function(.rows = NULL, current_size = 2L) {\n  if (is.null(.rows)) NULL else if (.rows == 1L && current_size != 1L) TRUE\n}\n",
    ] {
        assert!(!warns_scalar_length(source), "{source}");
    }
    // modelbased R/utils.R: a scalar default proves nothing about callers,
    // with or without an option that may replace it.
    for source in [
        "f <- function(n = 5L) {\n  if (is.null(n) || is.na(n)) FALSE else TRUE\n}\n",
        "f <- function(n = 5L) {\n  if (!is.null(getOption(\"o\"))) {\n    n <- getOption(\"o\")\n  }\n  if (is.null(n) || is.na(n)) FALSE else TRUE\n}\n",
    ] {
        assert!(warns_scalar_length(source), "{source}");
    }
}

/// A `length(x) > 1L` or `length(x) >= 2L` guard proves the right operand has
/// two or more elements, so that operand is a proven vector: default RY032,
/// not the opt-in parameter guess (#973).
#[test]
fn length_lower_bound_guard_is_a_proven_vector() {
    for source in [
        "f <- function(x) if (length(x) > 1L && x %in% 1L) TRUE else FALSE",
        "f <- function(x) if (length(x) >= 2L && x == 1L) TRUE else FALSE",
    ] {
        let codes: Vec<_> = check(source)
            .iter()
            .map(|d| d.code)
            .filter(|code| is_scalar_length(code))
            .collect();
        assert_eq!(codes, ["RY032"], "{source}");
    }
}
