use super::*;

#[test]
fn confidence_defaults_follow_rule_precision_and_info_severity() {
    assert_eq!(
        crate::diagnostics::default_confidence_for("RY096"),
        Confidence::High
    );
    assert_eq!(
        crate::diagnostics::default_confidence_for("RY010"),
        Confidence::Medium
    );
    assert_eq!(
        crate::diagnostics::default_confidence_for("RY097"),
        Confidence::Low
    );
    let info = Diagnostic::new(
        Severity::Info,
        Span::new(0, 1, 0, 0),
        "test.R",
        "RY010",
        "info",
    );
    assert_eq!(info.confidence, Confidence::Low);
}

#[test]
fn ambient_function_used_as_value_resolves_silently() {
    // Higher-order and value uses of ambient base functions are legitimate
    // R idioms and must not fire RY010 (`lapply(exprs, all.vars)` was a
    // documented FP cluster). The typo class is caught downstream when the
    // function type flows into comparisons (see the RY030 test below).
    for src in [
        "lapply(letters, enc2utf8)\n",
        "x <- col\n",
        "if (identical(oldClass, \"zoo\")) x <- 1L\n",
    ] {
        let diagnostics = check(src);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "RY010"),
            "ambient function value use must not fire RY010: {diagnostics:?}"
        );
    }
}

#[test]
fn ambient_function_in_comparison_still_diagnosed() {
    let diagnostics = check("if (oldClass > 3) x <- 1L\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY030" || diagnostic.code == "RY033"),
        "function value in comparison must stay diagnosed: {diagnostics:?}"
    );
}

#[test]
fn unknown_custom_infix_quotes_its_operands() {
    let diagnostics = check(
        "fib(n) %::% numeric : numeric\n\
         fib(0) %as% 1\n\
         hof_map_zip_with(func = .(k, v1, v2) %->% (CONCAT(k, \"_\", v1, \"_\", v2)))\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "unknown infix DSL operands must be quoted: {diagnostics:?}"
    );
}

#[test]
fn known_custom_infix_evaluates_its_operands() {
    let diagnostics = check(
        "`%myop%` <- function(a, b) c(a, b)\n\
         f <- function() { a %myop% b }\n",
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.code == "RY010" && diagnostic.message.contains("`b`") }),
        "known custom infix operands must remain evaluated: {diagnostics:?}"
    );
}

#[test]
fn user_quoting_functions_discard_all_diagnostics_for_quoted_parameters() {
    let diagnostics = check(
        "`%as%` <- function(lhs, rhs) match.call()\n\
         fib(n) %::% numeric : numeric\n\
         fib(0) %as% 1\n\
         myfn <- function(x) deparse(substitute(x))\n\
         myfn(A +-+ B)\n\
         myfn(D - E - F)\n\
         myfn(unbound_name)\n\
         myfn(1 + \"a\")\n\
         myfn2 <- function(x) x + 1\n\
         myfn2(still_unbound)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY040"
                && !["n", "numeric", "A", "B", "D", "E", "F", "unbound_name"]
                    .iter()
                    .any(|name| diagnostic.message.contains(&format!("`{name}`")))
        }),
        "quoted user-function arguments must emit no diagnostics: {diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`still_unbound`")
        }),
        "normally evaluated user-function arguments must retain RY010: {diagnostics:?}"
    );
}

#[test]
fn normal_arguments_still_emit_type_diagnostics() {
    let diagnostics = check("plain <- function(x) x\nplain(1 + \"a\")\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY040"),
        "normally evaluated arguments must retain type diagnostics: {diagnostics:?}"
    );
}

#[test]
fn ry100_supersedes_condition_type_diagnostic() {
    let diagnostics = check("if (abs(x > 1)) NULL\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY100")
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| !matches!(diagnostic.code, "RY001" | "RY003")),
        "RY100 must be the only condition diagnostic: {diagnostics:?}"
    );
}

#[test]
fn formula_data_mask_arguments_use_the_named_data_source() {
    let lm = check("d <- data.frame()\nlm(y ~ x, data = d, weights = w, subset = grp == \"a\")\n");
    assert!(
        lm.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "lm formula, weights, and subset must be quiet under data: {lm:?}"
    );

    let survival = check(
        "tdata <- data.frame()\nsurvival::survfit(survival::Surv(t1, t2, s) ~ 1, id = id, weights = wt, data = tdata)\n",
    );
    assert!(
        survival.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "survival formula extras must use its named data argument: {survival:?}"
    );
}

#[test]
fn formula_data_mask_arguments_remain_normal_without_data() {
    let diagnostics = check("lm(y ~ x, weights = w)\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.code == "RY010" && diagnostic.message.contains("`w`") }),
        "without data, formula extras must be checked in the caller scope: {diagnostics:?}"
    );
}

#[test]
fn match_call_quotes_every_user_function_argument() {
    let diagnostics = check(
        "all_quoted <- function(x, y) { call <- match.call(); NULL }\n\
         all_quoted(first_unbound, second_unbound)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "match.call() must quote every formal: {diagnostics:?}"
    );
}

#[test]
fn bquote_dot_marks_its_parameter_as_quoting() {
    let diagnostics = check(
        "quoted <- function(x) bquote(list(.(x)))\n\
         quoted(unbound_name)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "bquote(.(x)) must quote x: {diagnostics:?}"
    );
}

/// An unquote inside a braced body still quotes: the walker must recurse
/// through `Expr::Block` statements, not treat the block as opaque.
#[test]
fn bquote_dot_in_a_braced_body_still_quotes() {
    let diagnostics = check(
        "quoted <- function(x) bquote({ 1 == .(x) })\n\
         quoted(unbound_name)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "bquote({{ .(x) }}) must quote x: {diagnostics:?}"
    );
}

#[test]
fn rlang_capture_functions_mark_formals_as_quoting() {
    let diagnostics = check(
        "f <- function(x) rlang::enexpr(x)\n\
         f(unbound)\n\
         h <- function(...) rlang::enquos(...)\n\
         h(unbound1, unbound2)\n\
         q <- function(...) rlang::quos(...)\n\
         q(unbound3, unbound4)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "rlang capture helpers must quote their captured promises: {diagnostics:?}"
    );
}

#[test]
fn rlang_defusing_helpers_suppress_ry010_through_stub_metadata() {
    // enexpr, ensym, enquo, enquos, ensyms, and quos are promise-capture
    // stubs. A resolved signature evaluates their arguments in
    // captures_promise mode. No hardcoded fallback entry is involved.
    let loaded = check(
        "library(rlang)\n\
         enexpr(unbound_one)\n\
         ensym(unbound_two)\n\
         enquo(unbound_three)\n\
         enquos(unbound_four, unbound_five)\n\
         ensyms(unbound_six, unbound_seven)\n\
         quos(named = unbound_eight)\n",
    );
    assert!(
        loaded.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "loaded rlang metadata must capture defused arguments: {loaded:?}"
    );

    let qualified = check(
        "rlang::enexpr(unbound_one)\n\
         rlang::ensym(unbound_two)\n\
         rlang::enquo(unbound_three)\n\
         rlang::enquos(unbound_four, unbound_five)\n\
         rlang::ensyms(unbound_six, unbound_seven)\n\
         rlang::quos(named = unbound_eight)\n",
    );
    assert!(
        qualified
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "a qualified call resolves the stub without library(): {qualified:?}"
    );
}

#[test]
fn unloaded_rlang_helpers_may_quote_their_arguments() {
    // Without library(rlang) and without a package qualifier, no stub
    // resolves a defusing helper. Package metadata requires the package,
    // so ry does not borrow rlang's; but a callee ry cannot see may quote
    // its argument, so an unbound name there is not reported (#969).
    let diagnostics = check("enquo(unbound_name)\n");
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`unbound_name`")
        }),
        "an unseen callee's argument may be quoted: {diagnostics:?}"
    );
}

#[test]
fn all_vars_goes_through_dplyr_data_mask_metadata() {
    // dplyr's stub declares all_vars' `expr` parameter as data_mask. The
    // stub path must resolve that metadata for qualified and loaded
    // calls; no hardcoded fallback entry shadows it.
    let qualified = check("dplyr::all_vars(unbound_col == other_col)\n");
    assert!(
        qualified
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "a data-masked expression must not resolve columns lexically: {qualified:?}"
    );

    let loaded = check("library(dplyr)\nall_vars(unbound_col == other_col)\n");
    assert!(
        loaded.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "a loaded dplyr call must reach the same mask metadata: {loaded:?}"
    );

    // Data-mask inference still runs on the argument: a literal type
    // error inside the masked expression fires, where the removed
    // fallback skipped the argument entirely.
    let checked = check("dplyr::all_vars(\"a\" + 1L)\n");
    assert!(
        checked.iter().any(|diagnostic| diagnostic.code == "RY040"),
        "the masked expression must still be inferred: {checked:?}"
    );
}
