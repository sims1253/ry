use super::*;

fn check(src: &str) -> Vec<Diagnostic> {
    let file = crate::tests::parse_file("vacuous.R", src);
    let mut checker = Checker::new("vacuous.R");
    checker.check(&file);
    checker.take_diagnostics()
}

fn fires(src: &str) -> bool {
    check(src).iter().any(|d| d.code == "RY110")
}

#[test]
fn fires_on_the_hms_shape_with_a_downstream_demand() {
    // The guard accepts `character()` vacuously and the demand
    // rejects it.
    assert!(fires(
        "f <- function(seconds) {\n  if (is.numeric(seconds) || all(is.na(seconds))) {\n    sqrt(seconds)\n  }\n}\n"
    ));
    // Operand order does not matter.
    assert!(fires(
        "f <- function(x) {\n  if (all(is.na(x)) || is.numeric(x)) sqrt(x)\n}\n"
    ));
    // Extra operands in the chain keep the vacuous `all`.
    assert!(fires(
        "f <- function(x) {\n  if (is.null(x) || is.numeric(x) || all(is.na(x))) sqrt(x)\n}\n"
    ));
    // Every stub-declared numeric demand has the same shape.
    assert!(fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  mean(x)\n}\n"
    ));
    // A proven-empty local makes the accept definite: the message
    // says the guard HAS accepted, not that it may.
    assert!(fires(
        "v <- character()\nif (is.numeric(v) || all(is.na(v))) sqrt(v)\n"
    ));
}

#[test]
fn fires_for_rejecting_if_and_stopifnot_continuations() {
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) stop(\"bad\")\n  sqrt(x)\n}\n"
    ));
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) {\n    stop(\"bad\")\n  }\n  round(x)\n}\n"
    ));
    assert!(fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  exp(x)\n}\n"
    ));
    // The else branch of a negated guard is the accepted path.
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) stop(\"bad\") else sqrt(x)\n}\n"
    ));
    // A demand nested inside the accepted branch fires too.
    assert!(fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  for (i in 1:3) {\n    out <- log(x)\n  }\n}\n"
    ));
}

#[test]
fn stays_silent_without_a_downstream_mode_demand() {
    // The downstream-demand gate: `all()` over empty is often
    // intentionally permissive, and no stub-declared consumer means
    // no observable failure. `paste` declares no parameter types.
    assert!(!fires(
        "f <- function(x) {\n  if (is.numeric(x) || all(is.na(x))) {\n    total <- paste(x, collapse = \",\")\n  }\n}\n"
    ));
    // A demand that accepts the vacuous modes is no failure.
    assert!(!fires(
        "f <- function(x) {\n  if (is.numeric(x) || all(is.na(x))) {\n    print(x)\n  }\n}\n"
    ));
}

#[test]
fn stays_silent_for_the_fixed_guard_and_adjacent_idioms() {
    // The fixed form: nonemptiness guards the `all()`, so the operand
    // is not a bare `all(is.na(x))`.
    assert!(!fires(
        "f <- function(x) {\n  if (is.numeric(x) || (length(x) > 0 && all(is.na(x)))) sqrt(x)\n}\n"
    ));
    // `&&` guards do not accept vacuously: a FALSE predicate already
    // rejects the value.
    assert!(!fires(
        "f <- function(x) {\n  if (is.numeric(x) && all(is.na(x))) sqrt(x)\n}\n"
    ));
    // A bare `all(is.na(x))` guard is the skip-logic idiom; the
    // predicate operand is what marks a validation guard.
    assert!(!fires("f <- function(x) if (all(is.na(x))) sqrt(x)\n"));
    // Proven-nonempty values cannot hit the vacuous path.
    assert!(!fires(
        "v <- c(1, 2)\nif (is.numeric(v) || all(is.na(v))) sqrt(v)\n"
    ));
    // A binding whose recorded mode satisfies the predicate admits
    // nothing vacuously: its empty value is covered too.
    assert!(!fires(
        "f <- function(x) {\n  x <- as.numeric(x)\n  if (is.numeric(x) || all(is.na(x))) sqrt(x)\n}\n"
    ));
    // A recorded character binding is precisely the admitted shape:
    // `character(0)` fails `is.numeric` and passes `all(is.na())`
    // vacuously, so a rejecting demand is a true positive (below);
    // a demand that accepts character stays quiet.
    assert!(!fires(
        "f <- function(x) {\n  x <- paste0(x)\n  if (is.numeric(x) || all(is.na(x))) print(x)\n}\n"
    ));
    // Rebinding between guard and demand replaces the guarded value.
    assert!(!fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  x <- 1\n  sqrt(x)\n}\n"
    ));
    // A shadowed `all` is not the base aggregate.
    assert!(!fires(
        "all <- function(x) TRUE\nf <- function(x) {\n  if (is.numeric(x) || all(is.na(x))) sqrt(x)\n}\n"
    ));
    // A non-diverging rejection block leaves the accepted path
    // unproven.
    assert!(!fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) x <- NULL\n  sqrt(x)\n}\n"
    ));
}

#[test]
fn helper_returned_guards_fire_through_call_sites() {
    // The guard lives in the helper, the demand in the caller. The
    // diagnostic points at the helper's `all()`.
    let diagnostics = check(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nto_seconds <- function(seconds) {\n  if (!is_numeric_or_na(seconds)) stop(\"bad\")\n  sqrt(seconds)\n}\n",
    );
    let hits: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY110").collect();
    assert_eq!(hits.len(), 1, "diagnostics: {diagnostics:?}");
    assert!(
        hits[0].message.contains("fails `is.numeric`"),
        "message must name the helper's predicate: {}",
        hits[0].message
    );
    // Positive helper-call conditions arm the then branch.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (is_numeric_or_na(v)) sqrt(v)\n}\n"
    ));
    // stopifnot over a helper call guards the continuation.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  stopifnot(is_numeric_or_na(v))\n  mean(v)\n}\n"
    ));
    // A call before the helper's definition still arms.
    assert!(fires(
        "f <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\nis_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\n"
    ));
    // An explicit `return(chain)` body registers the same way.
    // (The parser wraps a bare `return(x)` call in statement
    // position into `Stmt::Return`; the chain sits in its value.)
    assert!(fires(
        "is_numeric_or_na <- function(x) {\n  return(is.numeric(x) || all(is.na(x)))\n}\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // A proven-empty actual makes the accept definite.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nv <- character()\nif (is_numeric_or_na(v)) sqrt(v)\n"
    ));
}

#[test]
fn helper_guards_fire_through_map_lgl_indirection() {
    // `check_args` applies the helper with `map_lgl`, rejects unless
    // every element passed, and the continuation demands the values.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\ncheck_args <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  sqrt(args)\n}\n"
    ));
    // The positive `all(valid)` form arms the then branch.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\ncheck_args <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (all(valid)) sqrt(args)\n}\n"
    ));
}

#[test]
fn helper_guards_stay_silent_without_validation() {
    // A discarded helper result validates nothing: the continuation
    // is not the accepted path.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  is_numeric_or_na(v)\n  sqrt(v)\n}\n"
    ));
    // A qualified helper call never resolves to the flat-registered
    // local: qualification bypasses locals by design.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!other::is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!base::is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // `walk` returns its input, not the verdicts: `all()` over its
    // result tests the data, so no provenance is minted.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(args) {\n  valid <- walk(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  sqrt(args)\n}\n"
    ));
    // Map verdicts never cross function boundaries, in either
    // definition order: the consumer's `all(valid)` proves nothing
    // about its own `args`.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  print(args)\n}\ng <- function(valid, args) {\n  if (!all(valid)) stop(\"bad\")\n  sqrt(args)\n}\n"
    ));
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\ng <- function(valid, args) {\n  if (!all(valid)) stop(\"bad\")\n  sqrt(args)\n}\nf <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  print(args)\n}\n"
    ));
    // A nested closure's verdicts never leak into the enclosing
    // function: `valid` is not even bound in `f`, so its `all()`
    // cannot validate `f`'s `args` (the RY010 on `valid` is a
    // separate, honest diagnostic).
    let nested_leak = check(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(args) {\n  g <- function(args) {\n    valid <- lapply(args, is_numeric_or_na)\n    if (!all(valid)) stop(\"bad\")\n    print(args)\n  }\n  if (!all(valid)) stop(\"bad\")\n  sqrt(args)\n}\n",
    );
    assert!(
        nested_leak.iter().all(|d| d.code != "RY110"),
        "nested verdicts leaked into the parent: {nested_leak:?}"
    );
    // A nested closure still inherits the enclosing verdicts: the
    // `all(valid)` inside `g` reads the same binding `f` validated.
    assert!(fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  g <- function() sqrt(args)\n  g()\n}\n"
    ));
    // No downstream mode demand: the gate stays as strict as the
    // inline rule's.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  paste(v, collapse = \",\")\n}\n"
    ));
    // A demand that accepts the vacuous modes is no failure.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  print(v)\n}\n"
    ));
    // The fixed helper form registers nothing: its `all()` is
    // guarded by nonemptiness.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || (length(x) > 0 && all(is.na(x)))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // A multi-formal function is not a guard-helper, even when its
    // body is the chain over the first formal.
    assert!(!fires(
        "helper <- function(x, strict) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!helper(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // A shadowed helper name at the call site never reaches the
    // registered definition.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  is_numeric_or_na <- function(x) TRUE\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // A shadowed `all` inside the helper body disqualifies it, like
    // the inline rule's shadowed-`all` silence.
    assert!(!fires(
        "all <- function(x) TRUE\nis_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // Rebinding the actual between guard and demand replaces the
    // guarded value.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) stop(\"bad\")\n  v <- 1\n  sqrt(v)\n}\n"
    ));
    // Rebinding the mapped collection voids the `all(valid)`
    // verdicts.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\ncheck_args <- function(args) {\n  valid <- lapply(args, is_numeric_or_na)\n  if (!all(valid)) stop(\"bad\")\n  args <- 1\n  sqrt(args)\n}\n"
    ));
    // Extra call arguments do not bind the helper's single formal.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v, TRUE)) stop(\"bad\")\n  sqrt(v)\n}\n"
    ));
    // A non-diverging rejection block leaves the accepted path
    // unproven, exactly like the inline rule.
    assert!(!fires(
        "is_numeric_or_na <- function(x) is.numeric(x) || all(is.na(x))\nf <- function(v) {\n  if (!is_numeric_or_na(v)) v <- NULL\n  sqrt(v)\n}\n"
    ));
}

#[test]
fn a_demand_before_the_rebind_still_fires() {
    // The rebind invalidates the guard only for later demands; the
    // source-ordered walk checks the earlier demand first.
    assert!(fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  a <- sqrt(x)\n  x <- 1\n  b <- log(x)\n}\n"
    ));
}

#[test]
fn fires_once_at_the_guard_not_per_demand() {
    // Two demands on the accepted path still report the single
    // guard site.
    let diagnostics = check(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  a <- sqrt(x)\n  b <- round(x)\n}\n",
    );
    assert_eq!(
        diagnostics.iter().filter(|d| d.code == "RY110").count(),
        1,
        "diagnostics: {diagnostics:?}"
    );
}

#[test]
fn demands_on_the_rejected_path_stay_silent() {
    // `sqrt(x)` inside the rejecting branch runs only when the guard
    // is FALSE; the accepted else demand is what fires.
    let diagnostics = check(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) {\n    sqrt(x)\n  } else {\n    round(x)\n  }\n}\n",
    );
    let sites: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == "RY110")
        .map(|d| d.span.start)
        .collect();
    assert_eq!(sites.len(), 1, "diagnostics: {diagnostics:?}");
}

#[test]
fn rejecting_return_guards_fire_in_every_syntactic_form() {
    // `return(...)` diverges exactly like `stop()`; unbraced, braced,
    // and bare `return()` all make the continuation the accepted
    // path. Runtime-true: a vacuously accepted `character()` makes
    // the guard TRUE, skips the return, and errors at `sqrt`.
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) return(NULL)\n  sqrt(x)\n}\n"
    ));
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) {\n    return(NULL)\n  }\n  sqrt(x)\n}\n"
    ));
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) return()\n  sqrt(x)\n}\n"
    ));
    // A return buried in a nested statement of the rejection block
    // still diverges the block.
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) {\n    if (verbose) return(NULL)\n    return(NA)\n  }\n  sqrt(x)\n}\nverbose <- TRUE\n"
    ));
    // `invisible()` returns a value and does not exit: the
    // continuation is not provably the accepted path.
    assert!(!fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) invisible(NULL)\n  sqrt(x)\n}\n"
    ));
}

#[test]
fn qualified_base_return_diverges_like_the_bare_form() {
    // The shared view matches the callee's bare name, so an
    // explicit `base::return(...)` qualification rejects exactly
    // like the bare keyword (the same qualification `UseMethod`
    // already enjoys in `expr_diverges`).
    assert!(fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) base::return(NULL)\n  sqrt(x)\n}\n"
    ));
}

#[test]
fn a_helpers_return_exits_the_helper_not_the_caller() {
    // `return` inside a collected helper returns a value to its
    // caller, and the caller's block continues past the call, so
    // the rejection arm below does not diverge and the continuation
    // stays unproven -- the helper-body recursion is return-blind
    // whatever view the outer query runs.
    assert!(!fires(
        "bail <- function(x) return(NULL)\nf <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) bail(x)\n  sqrt(x)\n}\n"
    ));
}

#[test]
fn closure_parameters_do_not_consume_enclosing_guards() {
    // A nested function literal's identically named parameter is a
    // different binding: the demand inside operates on the closure's
    // own `x`, never the guarded value.
    assert!(!fires(
        "f <- function(x) {\n  if (!(is.numeric(x) || all(is.na(x)))) stop(\"bad\")\n  helper <- function(x) sqrt(x)\n  helper(2)\n}\n"
    ));
    // vapply over a vacuously accepted empty input returns
    // numeric(0) without ever invoking the lambda -- no failure
    // path exists at all.
    assert!(!fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  out <- vapply(x, function(x) sqrt(x), numeric(1))\n}\n"
    ));
    // A lambda WITHOUT a shadowing formal captures the guarded
    // binding; its demand is the same runtime defect. (A projected
    // use such as `sqrt(x[i])` stays silent per the bare-identifier
    // demand shape.)
    assert!(fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  later <- function() sqrt(x)\n  out <- later()\n}\n"
    ));
}

#[test]
fn loop_rebinds_and_complex_rebinds_drop_guards() {
    // The loop variable rebinds `x` for the body and holds the final
    // iterated value afterwards; the guarded input never reaches the
    // demand.
    assert!(!fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  for (x in c(\"a\", \"b\")) total <- x\n  sqrt(x)\n}\n"
    ));
    // A subassign can coerce the whole vector's mode, so the root
    // name's guards drop like a plain rebind's.
    assert!(!fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  x[1] <- \"a\"\n  sqrt(x)\n}\n"
    ));
    // `assign("x", v)` rebinds the named local exactly as `x <- v`.
    assert!(!fires(
        "f <- function(x) {\n  stopifnot(is.numeric(x) || all(is.na(x)))\n  assign(\"x\", 1)\n  sqrt(x)\n}\n"
    ));
}

#[test]
fn predicates_must_target_the_guarded_variable() {
    // A predicate over another variable neither covers nor names
    // this guard; there is no predicate over `x` here at all.
    assert!(!fires(
        "f <- function(x, y) {\n  if (is.character(y) || all(is.na(x))) sqrt(x)\n}\n"
    ));
    // With a genuine predicate over `x` in the chain, the foreign
    // predicate is ignored: the diagnostic names `is.numeric` and
    // the suggested rewrite touches `x`'s operand only.
    let diagnostics = check(
        "f <- function(x, y) {\n  if (is.character(y) || is.numeric(x) || all(is.na(x))) sqrt(x)\n}\n",
    );
    let messages: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.code == "RY110")
        .map(|d| d.message.clone())
        .collect();
    assert_eq!(messages.len(), 1, "diagnostics: {diagnostics:?}");
    assert!(
        messages[0].contains("fails `is.numeric`"),
        "message must name the predicate over x: {}",
        messages[0]
    );
    assert!(
        !messages[0].contains("is.character"),
        "message must not name the predicate over y: {}",
        messages[0]
    );
}
