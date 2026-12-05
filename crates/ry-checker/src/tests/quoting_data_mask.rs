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
            !["n", "numeric", "A", "B", "D", "E", "F", "unbound_name"]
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

#[test]
fn unloaded_all_vars_may_quote_its_argument() {
    // Without library(dplyr) and without a package qualifier, no stub
    // resolves all_vars, and dplyr metadata requires dplyr. A callee ry
    // cannot see may still quote its argument, so an unbound name there
    // is not reported (#969).
    let diagnostics = check("all_vars(unbound_name)\n");
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`unbound_name`")
        }),
        "an unseen callee's argument may be quoted: {diagnostics:?}"
    );
}

#[test]
fn alist_stub_metadata_quotes_dots_and_keeps_the_list_type() {
    // The base stub declares alist's dots as quoted_expression. The
    // stub path must suppress RY010 and keep the list result that the
    // removed hardcoded entry used to produce.
    let (diagnostics, scope) = check_with_scope("args <- alist(a = unbound_name, unbound_sym)\n");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "alist's quoted dots must not resolve captured names: {diagnostics:?}"
    );
    assert_eq!(
        scope.get("args").map(|ty| ty.mode),
        Some(Mode::List),
        "alist must keep its stub return type: {:?}",
        scope.get("args")
    );
}

#[test]
fn a_literal_tidyselect_call_is_an_unseen_callee() {
    // tidyselect is a package name, not a function, so no stub metadata
    // applies to a call spelled tidyselect(...). It is a callee ry cannot
    // see, which may quote its argument, so an unbound name there is not
    // reported (#969).
    let diagnostics = check("tidyselect(unbound_name)\n");
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`unbound_name`")
        }),
        "an unseen callee's argument may be quoted: {diagnostics:?}"
    );
}

#[test]
fn s3_generic_inherits_quoting_from_its_methods() {
    let diagnostics = check(
        "tabyl <- function(d, ...) UseMethod(\"tabyl\")\n\
         tabyl.data.frame <- function(d, ...) rlang::ensyms(...)\n\
         df <- data.frame()\n\
         tabyl(df, colA)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`colA`")
        }),
        "a quoting S3 method must make the generic's dots quoting: {diagnostics:?}"
    );
}

#[test]
fn s3_generic_dots_inherit_named_method_formal_quoting() {
    let diagnostics = check(
        "tabyl <- function(d, ...) UseMethod(\"tabyl\")\n\
         tabyl.data.frame <- function(d, var1, var2, var3, show_na = TRUE, ...) {\n\
           rlang::enquo(var1)\n\
           rlang::enquo(var2)\n\
           rlang::enquo(var3)\n\
         }\n\
         d <- data.frame()\n\
         tabyl(d, am, cyl)\n\
         d %>% tabyl(am, cyl)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("`am`") && !diagnostic.message.contains("`cyl`"))
        }),
        "named method quoting must make generic dots opaque: {diagnostics:?}"
    );
}

#[test]
fn project_s3_generic_dots_inherit_named_method_formal_quoting() {
    let mut project = Project::new();
    project.add_file(
        "generic.R".to_string(),
        parse_file(
            "generic.R",
            "tabyl <- function(dat, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    project.add_file(
        "method.R".to_string(),
        parse_file(
            "method.R",
            "tabyl.default <- function(dat, show_na = TRUE, ...) dat\n\
             tabyl.data.frame <- function(dat, var1, var2, var3, ...) {\n\
             if (missing(var1) && missing(var2) && missing(var3)) NULL\n\
             rlang::enquo(var1)\n\
             rlang::enquo(var2)\n\
             rlang::enquo(var3)\n\
             }\n",
        ),
    );
    project.add_file(
        "call.R".to_string(),
        parse_file("call.R", "d <- data.frame()\nd %>% tabyl(am, cyl)\n"),
    );
    let diagnostics: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("`am`") && !diagnostic.message.contains("`cyl`"))
        }),
        "project generic dots must inherit named method quoting: {diagnostics:?}"
    );
}

#[test]
fn s3_generic_without_quoting_methods_keeps_arguments_eager() {
    let diagnostics = check(
        "plain <- function(d, ...) UseMethod(\"plain\")\n\
         plain.data.frame <- function(d, ...) print(...)\n\
         df <- data.frame()\n\
         plain(df, unbound_column)\n",
    );
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`unbound_column`")
        }),
        "a non-quoting S3 method must not make the generic's arguments opaque: {diagnostics:?}"
    );
}

#[test]
fn project_s3_generic_inherits_quoting_from_methods_in_another_file() {
    let mut project = Project::new();
    project.add_file(
        "generic.R".to_string(),
        parse_file(
            "generic.R",
            "tabyl <- function(d, ...) UseMethod(\"tabyl\")\n",
        ),
    );
    project.add_file(
        "method.R".to_string(),
        parse_file(
            "method.R",
            "tabyl.data.frame <- function(d, ...) rlang::ensyms(...)\n",
        ),
    );
    project.add_file(
        "call.R".to_string(),
        parse_file("call.R", "df <- data.frame()\ntabyl(df, colA)\n"),
    );
    let diagnostics: Vec<_> = project
        .check()
        .into_iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .collect();
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`colA`")
        }),
        "cross-file S3 quoting must reach generic call sites: {diagnostics:?}"
    );
}

#[test]
fn on_exit_sees_locals_assigned_later_but_not_unbound_names() {
    let later_assigned = check(
        "f <- function() {\n\
           on.exit(print(later))\n\
           later <- 1L\n\
         }\n",
    );
    assert!(
        later_assigned.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`later`")
        }),
        "on.exit must see locals assigned later in its enclosing body: {later_assigned:?}"
    );

    let unbound = check("f <- function() on.exit(print(never_assigned))\n");
    assert!(
        unbound.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`never_assigned`")
        }),
        "on.exit must retain RY010 for names never assigned in its body: {unbound:?}"
    );
}

#[test]
fn direct_forwarding_inherits_quoting_but_expressions_do_not() {
    let diagnostics = check(
        "q <- function(a) substitute(a)\n\
         w <- function(b) q(b)\n\
         w(unbound)\n\
         w2 <- function(b) q(b + 1)\n\
         w2(still_unbound)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`unbound`")
        }),
        "direct forwarding must inherit quoting: {diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`still_unbound`")
        }),
        "non-direct forwarding must remain evaluated: {diagnostics:?}"
    );
}

#[test]
fn direct_dots_forwarding_inherits_dots_quoting() {
    let diagnostics = check(
        "capture <- function(...) rlang::enexprs(...)\n\
         forward <- function(...) capture(...)\n\
         forward(unbound)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "direct dots forwarding must inherit dots quoting: {diagnostics:?}"
    );
}

#[test]
fn forwarding_to_quoted_stub_marks_the_user_formal_as_quoting() {
    let diagnostics = check(
        "forward <- function(...) dbplyr::translate_sql(...)\n\
         forward(unbound)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "quoted stub dots must make forwarded dots quoting: {diagnostics:?}"
    );
}

#[test]
fn qualified_quoted_stub_forwarding_ignores_a_same_named_user_function() {
    let diagnostics = check(
        "translate_sql <- function(x) x\n\
         forward <- function(...) dbplyr::translate_sql(...)\n\
         forward(unbound)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "a qualified stub call must not be masked by a user function: {diagnostics:?}"
    );
}

#[test]
fn forwarding_to_plain_stub_does_not_mark_the_user_formal_as_quoting() {
    let diagnostics = check("forward <- function(x) paste(x)\nforward(unbound)\n");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY010"),
        "normally evaluated stub arguments must remain evaluated: {diagnostics:?}"
    );
}

#[test]
fn quoted_stub_forwarding_suppresses_ry010_through_a_custom_infix_operator() {
    let diagnostics = check(
        "`%myop%` <- function(...) dbplyr::translate_sql(...)\n\
         x %myop% (unbound_ident + 1)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "the custom infix's forwarded dots must quote its operands: {diagnostics:?}"
    );
}

#[test]
fn quoted_operator_name_with_substitute_quotes_its_operands() {
    let diagnostics = check(
        "'%::%' <- function(signature, types) {\n\
           s <- deparse(substitute(signature))\n\
           t <- deparse(substitute(types))\n\
         }\n\
         fib(n) %::% numeric : numeric\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "quoted operator definitions must retain their NSE metadata: {diagnostics:?}"
    );
}

#[test]
fn unknown_dot_helper_quotes_its_operands_but_known_dot_evaluates_them() {
    let unknown = check(".(alcgp)\n");
    assert!(
        unknown.iter().all(|diagnostic| diagnostic.code != "RY010"),
        "unknown .() must quote its operands: {unknown:?}"
    );

    let known = check("`.` <- function(x) x\n.(alcgp)\n");
    assert!(
        known.iter().any(|diagnostic| {
            diagnostic.code == "RY010" && diagnostic.message.contains("`alcgp`")
        }),
        "user-defined .() operands must remain evaluated: {known:?}"
    );
}

#[test]
fn runtime_stub_defines_package_function_for_checker() {
    let file = parse_file("runtime.R", "library(foo)\nx <- bar() + 1L\n");

    let mut without = Checker::new("runtime.R");
    let (without_diags, without_scope) = without.check_with_scope(&file);
    assert!(
        without_diags.is_empty(),
        "preserve current opaque-call behavior"
    );
    assert_eq!(
        without_scope.get("x").map(|ty| &ty.mode),
        Some(&Mode::Opaque),
        "without a user stub, bar() must remain opaque"
    );

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("foo.json"),
        r#"{
            "schema_version": "1",
            "package": "foo",
            "version": "test",
            "functions": {
                "bar": {
                    "params": [],
                    "return": {"mode": "integer", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("base.json"),
        r#"{
            "schema_version": "1",
            "package": "base",
            "version": "test",
            "functions": {
                "custom_base": {
                    "params": [],
                    "return": {"mode": "integer", "length": "1"}
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap());
    let mut with = Checker::new("runtime.R");
    with.set_user_stubs(Arc::clone(&stubs));
    let (with_diags, with_scope) = with.check_with_scope(&file);
    assert!(
        with_diags.is_empty(),
        "user stub should type bar(): {with_diags:?}"
    );
    assert_eq!(with_scope.get("x").map(|ty| &ty.mode), Some(&Mode::Integer));

    let base_file = parse_file("base.R", "x <- custom_base() + 1L\n");
    let mut base_checker = Checker::new("base.R");
    base_checker.set_user_stubs(stubs);
    let (base_diags, base_scope) = base_checker.check_with_scope(&base_file);
    assert!(
        base_diags.is_empty(),
        "user base stub must replace embedded base for this checker: {base_diags:?}"
    );
    assert_eq!(base_scope.get("x").map(|ty| &ty.mode), Some(&Mode::Integer));
}

#[test]
fn runtime_stub_schema_effect_extends_data_mask_semantics() {
    let file = parse_file(
        "runtime_nse.R",
        "library(fakepkg)\ndf <- data.frame(x = 1L)\nout <- enrich(df, y = x + 1L)\nz <- out$y + 1L\n",
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("fakepkg.json"),
        r#"{
            "schema_version": "1",
            "package": "fakepkg",
            "version": "test",
            "functions": {
                "enrich": {
                    "params": [".data", "..."],
                    "return": "arg0",
                    "eval": {"...": "data_mask"},
                    "schema_effect": "add_named_args"
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap());
    let mut checker = Checker::new("runtime_nse.R");
    checker.set_user_stubs(stubs);
    let (diagnostics, scope) = checker.check_with_scope(&file);
    assert!(
        diagnostics.is_empty(),
        "stub-defined data mask must resolve x and add y: {diagnostics:?}"
    );
    assert_eq!(scope.get("z").map(|ty| &ty.mode), Some(&Mode::Integer));
}

#[test]
fn qualified_base_schema_effect_is_applied() {
    let (diagnostics, scope) =
        check_with_scope("df <- data.frame(x = 1L)\ny <- base::with(df, x + 1L)\nz <- y + 1L\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("z").map(|ty| &ty.mode), Some(&Mode::Integer));
}

#[test]
fn base_schema_effects_retain_list_and_vector_receivers() {
    for call in [
        "base::with(list(x = 'a'), x)",
        "base::with(list(x = 'a'), 'a')",
        "base::subset(c('a', 'b'), TRUE)",
    ] {
        let diagnostics = check(&format!("value <- {call}\nresult <- value + 1L\n"));
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{call}: {diagnostics:?}"
        );
    }
    let transform =
        check("value <- base::transform(list(x = 'a'), y = x)\nresult <- value$y + 1L\n");
    assert!(transform.iter().any(|d| d.code == "RY040"), "{transform:?}");
    for call in [
        "base::with(list(x = 1L), x)",
        "base::subset(c(1L, 2L), TRUE)",
    ] {
        let diagnostics = check(&format!("value <- {call}\nresult <- value + 1L\n"));
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{call}: {diagnostics:?}"
        );
    }
    let numeric_transform =
        check("value <- base::transform(list(x = 1L), y = x)\nresult <- value$y + 1L\n");
    assert!(
        numeric_transform.iter().all(|d| d.code != "RY040"),
        "{numeric_transform:?}"
    );
    // The block in within() may write dynamic fields. Its source mode still
    // follows the base contract even when its output columns are incomplete.
    let (_, scope) = check_with_scope("value <- base::within(list(x = 'a'), { y <- x })\n");
    assert_eq!(scope.get("value").map(|ty| &ty.mode), Some(&Mode::List));
}

#[test]
fn base_subset_select_formal_keeps_source_column_names() {
    for selector in ["x", "c(new = x)"] {
        let source = format!(
            "d <- data.frame(x = 1L, g = 2L)\nout <- base::subset(d, select = {selector})\nvalue <- base::with(out, x + 1L)\n"
        );
        let (diagnostics, scope) = check_with_scope(&source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY010"),
            "{selector}: {diagnostics:?}"
        );
        let columns = scope.get("out").unwrap().columns.as_ref().unwrap();
        assert!(columns.get("x").is_some(), "{selector}: {columns:?}");
        assert!(columns.get("select").is_none(), "{selector}: {columns:?}");
        assert!(columns.get("new").is_none(), "{selector}: {columns:?}");
    }
}

#[test]
fn package_schema_effects_with_base_names_still_require_a_standard_frame() {
    assert!(
        Checker::new("package_nse.R")
            .resolve_schema_sig("other::with")
            .is_none()
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("fakepkg.json"),
        r#"{
            "schema_version": "1",
            "package": "fakepkg",
            "version": "test",
            "functions": {
                "subset": {
                    "params": ["x", "select"],
                    "return": "arg0",
                    "eval": {"select": "tidy_select"},
                    "schema_effect": "select"
                },
                "with": {
                    "params": ["data", "expr"],
                    "return": "arg0",
                    "eval": {"expr": "data_mask"},
                    "schema_effect": "expression_value"
                }
            }
        }"#,
    )
    .unwrap();
    let stubs = Arc::new(ry_typeshed::load_stub_dir(dir.path()).unwrap());
    for call in [
        "fakepkg::subset(c('a', 'b'), x)",
        "fakepkg::with(list(x = 'a'), x)",
    ] {
        let file = parse_file(
            "package_nse.R",
            &format!("value <- {call}\nresult <- value + 1L\n"),
        );
        let mut checker = Checker::new("package_nse.R");
        checker.set_user_stubs(stubs.clone());
        let (diagnostics, _) = checker.check_with_scope(&file);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY040"),
            "{call}: {diagnostics:?}"
        );
    }
}

#[test]
fn discarded_pure_expression_in_non_tail_if_branch_warns() {
    let diagnostics = check(
        "f <- function(z, text) {\n\
           if (z == 0) z + 0.001\n\
           if (!grepl(\"\\n$\", text)) paste0(text, \"\\n\")\n\
           z\n\
         }\n",
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY099")
            .count(),
        2,
        "both branch results are discarded: {diagnostics:?}"
    );
}

#[test]
fn intentional_side_effect_and_tail_expressions_remain_silent() {
    let diagnostics = check(
        "f <- function(x) {\n\
           if (x) message(\"side effect\")\n\
           if (x) x + 1 else x - 1\n\
         }\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY099"),
        "side effects and returned branch values are not discarded: {diagnostics:?}"
    );
}

#[test]
fn single_bracket_list_compared_with_scalar_by_identical_warns() {
    // Table-driven over constructors whose stubs declare a `mode: list`
    // return — the former hardcoded list/lapply/Map set plus everything
    // the stubs record the same way (strsplit, split, ...). The
    // `names(args) <-` replacement degrades the binding's type, so the
    // warning rides on the list-origin marker, not the resolved mode.
    for (note, construct) in [
        ("list literal", "args <- list(font = \"monospace\")"),
        ("lapply result", "args <- lapply(c(\"a\"), paste0)"),
        ("Map result", "args <- Map(paste0, c(\"a\"))"),
        ("strsplit result", "args <- strsplit(\"a b\", \" \")"),
        ("split result", "args <- split(c(1), c(\"a\"))"),
        (
            "block-wrapped result",
            "args <- { strsplit(\"a b\", \" \") }",
        ),
        (
            "if-expression result",
            "args <- if (TRUE) strsplit(\"a b\", \" \") else list()",
        ),
        (
            "branch-assigned result",
            "flag <- TRUE\nif (flag) {\n  args <- strsplit(\"a b\", \" \")\n}",
        ),
    ] {
        let src = format!("{construct}\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n");
        let diagnostics = check(&src);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY101"),
            "{note}: identical(list[...], scalar) is always false: {diagnostics:?}"
        );
    }
}

// Branch merges carry list-origin provenance with the same path
// discipline as the merged type: a non-list sibling binding (or a
// non-list parent kept alive by the untaken path) clears the marker, so
// `identical()` against a scalar is not provably FALSE and RY101 stays
// silent. A diverging sibling makes the live arm the only route to the
// continuation, so its marker is a fact there.
#[test]
fn branch_merged_list_origin_follows_the_merged_type() {
    for (note, src, expects_ry101) in [
        (
            "both branches bind lists",
            "flag <- TRUE\nif (flag) args <- strsplit(\"a b\", \" \") else args <- list(\"a\")\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            true,
        ),
        (
            "sibling branch binds an atomic vector",
            "flag <- TRUE\nif (flag) args <- strsplit(\"a b\", \" \") else args <- c(\"a\", \"b\")\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            false,
        ),
        (
            "list rebind of an atomic parent binding",
            "args <- c(\"a\", \"b\")\nflag <- TRUE\nif (flag) args <- strsplit(\"a b\", \" \")\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            false,
        ),
        (
            "diverging sibling keeps the live arm's marker",
            "f <- function(flag) {\nif (flag) {\nargs <- strsplit(\"a b\", \" \")\n} else {\nreturn(NULL)\n}\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n}\nf(TRUE)\n",
            true,
        ),
        (
            "diverging sibling of an atomic arm stays unmarked",
            "f <- function(flag) {\nif (flag) {\nreturn(NULL)\n} else {\nargs <- c(\"a\", \"b\")\n}\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n}\nf(TRUE)\n",
            false,
        ),
    ] {
        let diagnostics = check(src);
        assert_eq!(
            diagnostics.iter().any(|d| d.code == "RY101"),
            expects_ry101,
            "{note}: {diagnostics:?}"
        );
    }
}

/// Loop bodies execute in the enclosing environment, so an in-loop list
/// assignment carries its list-origin marker to the code after the loop
/// — and an in-loop atomic rebinding clears a marker established before
/// it, mirroring the branch-merge discipline above.
#[test]
fn loop_merged_list_origin_follows_the_loop_body() {
    for (note, src, expects_ry101) in [
        (
            "for-loop assigns a list",
            "for (i in 1:2) args <- strsplit(\"a b\", \" \")\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            true,
        ),
        (
            "while-loop assigns a list",
            "i <- 1\nwhile (i < 3) {\nargs <- strsplit(\"a b\", \" \")\ni <- i + 1\n}\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            true,
        ),
        (
            "for-loop rebinds an atomic vector over a list parent",
            "args <- strsplit(\"a b\", \" \")\nfor (i in 1:2) args <- c(\"a\", \"b\")\nnames(args) <- \"x\"\nidentical(args[1], \"s\")\n",
            false,
        ),
    ] {
        let diagnostics = check(src);
        assert_eq!(
            diagnostics.iter().any(|d| d.code == "RY101"),
            expects_ry101,
            "{note}: {diagnostics:?}"
        );
    }
}

#[test]
fn double_bracket_list_compared_with_scalar_by_identical_is_valid() {
    let diagnostics = check(
        "args <- list(font = \"monospace\")\n\
         identical(args[[\"font\"]], \"monospace\")\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY101"),
        "double-bracket extraction returns the scalar element: {diagnostics:?}"
    );
}

#[test]
fn magrittr_braced_rhs_binds_dot_pronoun() {
    let diagnostics = check(
        "library(magrittr)\n\
         data.frame(value = 1L) %>% { .$value == 1L } %>% all()\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "the braced RHS is a magrittr dot lambda: {diagnostics:?}"
    );
}

#[test]
fn unknown_bare_parameter_short_circuit_operands_remain_silent() {
    let diagnostics = check("f <- function(x, y) x && y\n");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY032" && diagnostic.code != "RY130"),
        "unknown bare parameters are not proof of vector misuse: {diagnostics:?}"
    );
}

#[test]
fn vectorized_predicates_over_parameters_warn_in_short_circuit_ops() {
    let diagnostics = check(
        "guarded <- function(x) {\n\
           if (is.null(x) || x == \"\") return(NULL)\n\
           paste(x, collapse = \"\\n\")\n\
         }\n\
         non_missing <- function(x) {\n\
           if (length(x) > 0 && !is.na(x)) NULL\n\
           paste(x, collapse = \",\")\n\
         }\n",
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY130")
            .count(),
        2,
        "parameter predicates may be vectors at runtime (opt-in RY130): {diagnostics:?}"
    );
}

#[test]
fn intersect_only_preserves_its_exact_zero_fact() {
    let (_, scope) = check_with_scope(
        "empty <- intersect(NULL, 1:3)\n\
         bounded <- intersect(1:3, 1L)\n",
    );
    assert_eq!(scope.get("empty").map(|ty| ty.length), Some(Length::Zero));
    let bounded = scope.get("bounded").expect("bounded should stay bound");
    assert_eq!(bounded.mode, Mode::Integer);
    assert_eq!(
        bounded.length,
        Length::Unknown,
        "without an exact-zero fact, intersect length must remain unknown"
    );
}

#[test]
fn paste_consumes_recycled_value_and_control_bindings() {
    let (diagnostics, scope) = check_with_scope(
        "empty <- paste(NULL, NULL)\n\
         collapsed <- paste(NULL, collapse = \"\")\n\
         reordered <- paste(collapse = \"\", NULL)\n\
         recycled <- paste(recycle0 = TRUE, NULL, \"x\")\n",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(scope.get("empty").map(|ty| ty.length), Some(Length::Zero));
    assert_eq!(
        scope.get("collapsed").map(|ty| ty.length),
        Some(Length::One)
    );
    assert_eq!(
        scope.get("reordered").map(|ty| ty.length),
        Some(Length::One),
        "named controls after `...` must be excluded from recycled values"
    );
    assert_eq!(
        scope.get("recycled").map(|ty| ty.length),
        Some(Length::Zero),
        "recycle0 must use its declared, formally bound control"
    );
}

#[test]
fn callback_recycled_length_does_not_look_argumentless() {
    let (_, scope) = check_with_scope("result <- sapply(letters, paste0)\n");
    assert_eq!(
        scope.get("result").map(|ty| ty.length),
        Some(Length::Known(26)),
        "callback types without source arguments must not imply an empty call"
    );
}

#[test]
fn join_normal_arguments_use_the_ordinary_scope() {
    let diagnostics = check(
        "library(dplyr)\nx <- unknown_source()\ny <- data.frame(id = 1L)\nleft_join(x, y, by = missing_name)\n",
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("missing_name")
    }));
}

#[test]
fn typeshed_parameter_modes_drive_data_mask_evaluation() {
    let diagnostics = check_with(
        "x <- as_draws_df(source)\ny <- mutate_variables(x, tau2 = tau^2)\n",
        |c| c.set_loaded(HashSet::from(["posterior".to_string()])),
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("tau")
        }),
        "data-mask metadata should make tau an opaque masked binding: {:?}",
        diagnostics
    );
}

#[test]
fn embedded_package_eval_metadata_drives_data_mask_evaluation() {
    let diagnostics = check("library(rlist)\nr <- list.map(some_list(), . + score)\n");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "loaded rlist metadata should mask both `.` and `score`: {diagnostics:?}"
    );
}

#[test]
fn user_s3_method_inherits_generic_eval_metadata() {
    let diagnostics = check(
        "library(dplyr)\ncount.mystep <- function(.data, ...) 1\nobj <- structure(list(internal = 1L), class = \"mystep\")\ncount(obj, some_col)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("some_col")
        }),
        "the user method must inherit dplyr count's data mask: {diagnostics:?}"
    );
}

#[test]
fn dynamically_registered_s3_method_inherits_generic_eval_metadata() {
    let diagnostics = check(
        "complete.custom <- function(data, ...) data\nobj <- structure(list(), class = \"custom\")\ncomplete(obj, missing_column)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("missing_column")
        }),
        "the method should inherit tidyr complete's data mask: {diagnostics:?}"
    );
}

#[test]
fn s3_method_inherits_schema_generic_eval_metadata() {
    let diagnostics = check(
        "library(dplyr)\ngroup_by.custom <- function(.data, ...) .data\nobj <- structure(data.frame(known = 1L), class = c(\"custom\", \"data.frame\"))\ngroup_by(obj, missing_column)\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("missing_column")
        }),
        "the method should inherit group_by's data mask: {diagnostics:?}"
    );
}

#[test]
fn data_mask_metadata_without_a_data_frame_is_still_opaque() {
    let diagnostics =
        check("library(patrick)\nwith_parameters_test_that(\"case\", n2 + n3, n2 = 1L, n3 = 2L)\n");
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "patrick's masked code should not require a data-frame first argument: {diagnostics:?}"
    );
}

#[test]
fn data_mask_binds_dot_inside_do_with_native_pipe() {
    let diagnostics = check("library(dplyr)\ndf <- data.frame(x = 1L)\ndf |> do(head(., 1))\n");
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`.`")
        }),
        "the current-group dot should be bound in do(): {diagnostics:?}"
    );
}

#[test]
fn user_function_defused_parameters_are_opaque_at_call_sites() {
    let diagnostics = check(
        "capture <- function(expr, other) {\n  expr <- rlang::enquo(expr)\n  other\n}\ncapture(.input + missing, other = 1L)\ncapture(other = 1L, expr = named_missing)\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010"),
        "positionally and named defused arguments should be opaque: {diagnostics:?}"
    );
}

#[test]
fn lexical_types_are_opaque_under_unknown_data_masks_only() {
    let masked = check("library(dplyr)\ndf <- get(\"df\")\ny <- \"a\"\nmutate(df, x = x / y)\n");
    assert!(
        masked.iter().all(|diagnostic| diagnostic.code != "RY040"),
        "a lexical type must not drive arithmetic diagnostics under an unknown mask: {masked:?}"
    );

    let outside = check("y <- \"a\"\ny / 1L\n");
    assert!(
        outside.iter().any(|diagnostic| diagnostic.code == "RY040"),
        "the same lexical type must still be checked outside a mask: {outside:?}"
    );
}

/// withr's `wrap()` factory (R/wrap.R) quotes its `pre`/`post` blocks with
/// `substitute()`, splices them into a generated closure via `bquote`,
/// and injects the wrapped function's formals with
/// `formals(fun) <- formals(f)`. A block name like `append` — a formal of
/// the wrapped `message_sink(file = NULL, append = FALSE)` — therefore
/// evaluates to that logical formal at runtime, never to
/// `base::append`. Under an unknown data mask the search-path
/// function-value rungs must yield `unknown`, so `if (append)` inside
/// the quoted block cannot borrow base::append's function type (RY001).
#[test]
fn quoted_factory_block_names_do_not_borrow_base_function_types() {
    let source = "wrap <- function(f, pre, post, envir = parent.frame()) {\n  fmls <- formals(f)\n  called_fmls <- setNames(lapply(names(fmls), as.symbol), names(fmls))\n  f_call <- as.call(c(substitute(f), called_fmls))\n  pre <- substitute(pre)\n  post <- substitute(post)\n  fun <- eval(bquote(function(args) {\n    .(pre)\n    .retval <- .(f_call)\n    .(post)\n  }, as.environment(list(f_call = f_call, pre = pre, post = post))))\n  formals(fun) <- fmls\n  environment(fun) <- envir\n  fun\n}\nmessage_sink <- function(file = NULL, append = FALSE) {\n  sink(file = file, append = append, type = \"message\", split = FALSE)\n}\nset_message_sink <- wrap(\n  message_sink,\n  {\n    con <- if (is.character(file)) {\n      file <- file(file, if (append) \"a\" else \"w\")\n    }\n  },\n  {\n    list(n = sink.number(type = \"message\"), con = con)\n  })\n";
    let diagnostics = check(source);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY001"),
        "the quoted block's `append` is an injected formal, not base::append: {diagnostics:?}"
    );
}

/// The same shadowing rule for ordinary data-mask blocks: a mask column
/// named like a base function (`class`, as in parsnip's
/// `mutate(class = class == "VF")`) is data at runtime, so the
/// search-path function type must not drive a comparison diagnostic
/// (RY030) inside the mask — while the same name outside a mask keeps
/// its function typing and diagnostics.
#[test]
fn base_function_names_are_opaque_inside_unknown_data_masks() {
    let masked =
        check("library(dplyr)\ndf <- get(\"df\")\nout <- mutate(df, is_vf = class == \"VF\")\n");
    assert!(
        masked.iter().all(|diagnostic| diagnostic.code != "RY030"),
        "a mask column shadowing base::class must not drive RY030: {masked:?}"
    );

    let outside = check("x <- class == \"VF\"\n");
    assert!(
        outside.iter().any(|diagnostic| diagnostic.code == "RY030"),
        "outside a mask, base::class used as a value keeps its diagnostics: {outside:?}"
    );
}

#[test]
fn exclusively_defused_dots_are_opaque_at_call_sites() {
    let source = "f <- function(...) enquos(...)\ny <- \"a\"\nf(not_a_binding == 1, y / 1L)\n";
    let file = parse_file("test.R", source);
    let mut checker = Checker::new("test.R");
    checker.collect_fns(&file.stmts);
    assert!(checker.fn_table.functions["f"].params[0].defused);

    let diagnostics = check(source);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY010" && diagnostic.code != "RY040"),
        "arguments absorbed by defused dots should be opaque: {diagnostics:?}"
    );
}

#[test]
fn propagated_quoting_generic_keeps_lazy_default_silent() {
    // `g`'s `x` turns quoting only through S3 propagation from its method,
    // and the propagated flag must hold through the nested lazy default.
    let source = "g <- function(x) UseMethod(\"g\")\n\
                  g.foo <- function(x) enquo(x)\n\
                  wrapper <- function() {\n\
                    inner <- function(a = a) {\n\
                      a <- g(a)\n\
                      a\n\
                    }\n\
                    inner\n\
                  }\n\
                  wrapper()\n";
    let file = parse_file("test.R", source);
    let mut checker = Checker::new("test.R");
    checker.collect_fns(&file.stmts);
    checker.run_fixpoint();
    assert!(
        checker.fn_table.functions["g"].params[0].quoting,
        "S3 propagation must mark the generic's formal quoting"
    );

    let diagnostics = check(source);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.code != "RY098"),
        "a propagated-quoting generic defuses its argument, so the lazy default stays safe: {diagnostics:?}"
    );
}

#[test]
fn normally_used_dots_remain_eager_at_call_sites() {
    let diagnostics = check("g <- function(...) sum(...)\ng(not_a_binding)\n");
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("not_a_binding")
    }));

    let mixed =
        check("h <- function(...) { captured <- enquos(...); list(...) }\nh(still_not_bound)\n");
    assert!(mixed.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("still_not_bound")
    }));
}

#[test]
fn embraced_parameters_are_defused_at_call_sites() {
    let source = "library(dplyr)\nwrapper <- function(df, var) select(df, {{ var }})\nwrapper(data.frame(a = 1L), a)\n";
    let file = parse_file("test.R", source);
    let mut checker = Checker::new("test.R");
    checker.collect_fns(&file.stmts);
    assert!(checker.fn_table.functions["wrapper"].params[1].defused);

    let diagnostics = check(source);
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010" || !diagnostic.message.contains("`a`")
        }),
        "an embraced parameter should forward its call-site expression: {diagnostics:?}"
    );
}

#[test]
fn normal_use_before_defusing_keeps_parameter_eager() {
    let diagnostics = check(
        "capture <- function(expr) {\n  print(expr)\n  expr <- enquo(expr)\n}\ncapture(still_missing)\n",
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("still_missing")
    }));
}

#[test]
fn normal_first_use_in_any_branch_keeps_parameter_eager() {
    let diagnostics = check(
        "capture <- function(expr, flag) {\n  if (flag) enquo(expr) else print(expr)\n}\ncapture(still_missing, TRUE)\n",
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("still_missing")
    }));
}

#[test]
fn foreach_user_infix_binds_named_iteration_variables() {
    let diagnostics = check(
        "foreach(iter = seq_along(xs), parm = values, .errorhandling = \"stop\") %op% {\n  iter + parm + genuinely_missing\n}\nforeach(outer = xs) %:% foreach(inner = ys) %dopar% { outer + inner }\n",
    );
    assert!(
        diagnostics.iter().all(|diagnostic| {
            diagnostic.code != "RY010"
                || (!diagnostic.message.contains("iter")
                    && !diagnostic.message.contains("parm")
                    && !diagnostic.message.contains("outer")
                    && !diagnostic.message.contains("inner"))
        }),
        "foreach iteration bindings should be scoped over the RHS: {diagnostics:?}"
    );
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "RY010" && diagnostic.message.contains("genuinely_missing")
    }));
}

#[test]
fn ordinary_double_negation_keeps_base_r_semantics() {
    let (diags, scope) = check_with_scope("truth <- !!1\nbad <- !!list(1)\n");
    assert_eq!(scope.get("truth"), Some(&RType::scalar(Mode::Logical)));
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, "RY021");
    let diags = check("with(data.frame(x = 'text'), !!x)");
    assert!(diags.iter().any(|d| d.code == "RY021"), "{diags:?}");
}

#[test]
fn injection_contexts_do_not_leak_into_following_expressions() {
    for source in [
        "rlang::inject(list(!!list(1)))",
        "rlang::expr(!!list(1))",
        "dplyr::mutate(data.frame(x = 1), y = !!'text')",
        "library(dplyr)\nmutate(data.frame(x = 1), y = !!'text')",
    ] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
        let diags = check(&format!("{source}\n!!list(1)"));
        assert_eq!(
            diags.iter().filter(|d| d.code == "RY021").count(),
            1,
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn forwarded_dynamic_dots_support_splicing() {
    for source in [
        "rlang::list2(!!!list(1))",
        "wrap <- function(...) rlang::list2(...); wrap(!!!list(1))",
        "inner <- function(x, ...) rlang::list2(...); wrap <- function(...) inner(1, ...); wrap(!!!list(1))",
        "purrr::pluck(list(1), !!!list(1))",
    ] {
        assert!(check(source).is_empty(), "{source}: {:?}", check(source));
    }
    for source in [
        "rlang::list2(!!list(1))",
        "plain <- function(x) x; plain(!!list(1))",
    ] {
        assert!(check(source).iter().any(|d| d.code == "RY021"), "{source}");
    }
}

#[test]
fn triple_bang_splicing_in_call_arguments_avoids_ry021() {
    for source in [
        "library(rlang)\nxs <- list(a = 1L, b = 2L)\nlist2(!!!xs)",
        "library(rlang)\nxs <- list(a = 1L, b = 2L)\nlocal_bindings(!!!xs, .env = global_env())",
        "library(rlang)\nlocal_methods <- function(..., .frame = caller_env()) {\n  local_bindings(..., .env = global_env(), .frame = .frame)\n}\nxs <- list(a = 1L, b = 2L)\nlocal_methods(.frame = environment(), !!!xs)",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!!!xs)",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(! ! !xs)",
        "xs <- list(a = 1L, b = 2L)\n\"%collect%\" <- function(...) rlang::local_bindings(...)\n\"%collect%\"(!!!xs)",
        "xs <- list(a = 1L, b = 2L)\n(function(...) rlang::local_bindings(...))(!!!xs)",
    ] {
        let diags = check(source);
        assert!(diags.is_empty(), "{source}: {diags:?}");
    }

    // Genuine unary `!` and non-splice `!!!` outside unparenthesized unnamed call arguments still emit RY021.
    for source in [
        "xs <- list(a = 1L, b = 2L)\n!xs",
        "xs <- list(a = 1L, b = 2L)\n!!xs",
        "xs <- list(a = 1L, b = 2L)\n!!!xs",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!xs)",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!!xs)",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect((!!!xs))",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!(!(!xs)))",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(a = !!!xs)",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(1L + !!!xs)",
        "xs <- list(a = 1L, b = 2L)\n\"%combine%\" <- function(a, b) list(a, b)\n1L %combine% !!!xs",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!!!list(!xs))",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!!!list(a = !!!xs))",
        "xs <- list(a = 1L, b = 2L)\ncollect <- function(...) list(...)\ncollect(!!!list(1L + !!!xs))",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().any(|d| d.code == "RY021"),
            "expected RY021 for:\n{source}\ngot: {diags:?}"
        );
    }

    // Inner expression of `!!!` is still checked for unbound variables.
    let diags = check("collect <- function(...) list(...)\ncollect(!!!missing_splice_target)");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("missing_splice_target")),
        "{diags:?}"
    );
}

#[test]
fn forwarded_quoting_uses_complete_r_argument_matching() {
    for forwarding in [
        "capture(1, value)",
        "capture(expr = value, first = 1)",
        "capture(expression = value, 1)",
    ] {
        let source = format!(
            "capture <- function(first, expression) substitute(expression)\nwrap <- function(value) {forwarding}\nwrap(unbound)"
        );
        assert!(check(&source).is_empty(), "{source}: {:?}", check(&source));
    }
}

#[test]
fn project_refinement_resolves_forwarded_library_calls() {
    let source = "library(rlang)\nwrap <- function(...) list2(...)\nwrap(!!!list(1))";
    let mut project = crate::Project::new();
    project.add_file("test.R".into(), parse_file("test.R", source));
    for (_, diags) in project.check() {
        assert!(diags.is_empty(), "{diags:?}");
    }
}

#[test]
fn unresolved_callables_do_not_prove_that_injection_is_negation() {
    for source in [
        "unknown_capture(!!!list(1))",
        "unknown_object$method(!!!list(1))",
        "wrap <- function(...) unknown_capture(...); wrap(!!!list(1))",
        "dplyr::select(data.frame(x = 1), !!!list())",
        "dplyr::tibble(!!'x' := 1)",
        "dplyr::tibble(!!!list(x = 1))",
        "rlang::pairlist2(!!!list(x = 1))",
        "rlang::env(!!!list(x = 1))",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY021"),
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn dynamic_dot_names_and_s3_methods_preserve_injection() {
    for source in [
        "rlang::exec(identity, !!'x' := 1)",
        "patch <- function(x, ...) UseMethod('patch'); patch.foo <- function(x, ...) rlang::list2(...); patch(structure(1, class = 'foo'), !!!list(1))",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY021"),
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn forwarded_data_mask_dots_do_not_use_lexical_column_types() {
    let source = "wrap <- function(data, ...) dplyr::summarise(data, ...)\nx <- list(1)\nwrap(data.frame(x = 1), result = mean(x))";
    assert!(check(source).is_empty(), "{:?}", check(source));
}

#[test]
fn wrapper_capture_modes_follow_the_matched_helper_formal() {
    for body in [
        "base::delayedAssign(val=p, x='held')",
        "base::substitute(en=list(), ex=p)",
        "rlang::enquos(item=p, .named=FALSE)",
    ] {
        let diagnostics = check(&format!("f <- function(p) {body}; f(unbound_capture)"));
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == "RY010" && d.message.contains("unbound_capture")),
            "{body}: {diagnostics:?}"
        );
    }
    for body in [
        "base::delayedAssign(p, 1L)",
        "base::delayedAssign('held', 1L, eval.env=p)",
        "base::delayedAssign('held', 1L, assign.env=p)",
        "base::substitute(env=p, expr=1L)",
        "rlang::enquos(.named=p)",
    ] {
        let diagnostics = check(&format!("f <- function(p) {body}; f(unbound_control)"));
        assert!(
            diagnostics
                .iter()
                .any(|d| d.code == "RY010" && d.message.contains("unbound_control")),
            "{body}: {diagnostics:?}"
        );
    }
}

#[test]
fn forwarded_dots_keep_exact_and_all_capture_actuals_quoted() {
    for body in [
        "rlang::enquo(p, ...)",
        "rlang::enquo(..., p)",
        "rlang::enquo(ar=p, ...)",
        "rlang::enquo(arg=p, ...)",
        "delayedAssign(x='held', value=p, ...)",
    ] {
        let diagnostics = check(&format!("f <- function(p, ...) {body}; f(unbound_capture)"));
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == "RY010" && d.message.contains("unbound_capture")),
            "{body}: {diagnostics:?}"
        );
    }
}

#[test]
fn escaped_names_of_all_capture_helpers_add_no_eager_wrapper_diagnostic() {
    let diagnostics = check(r"f <- function(p) rlang::enquo(`\x61rg`=p); f(unbound_capture)");
    let mut codes: Vec<_> = diagnostics.iter().map(|d| d.code).collect();
    codes.sort();
    // The ordinary matcher still sees the recovery spelling. Preserve its
    // existing diagnostics, without adding RY010 at the valid wrapper call.
    assert_eq!(codes, ["RY090", "RY091"]);
}

#[test]
fn named_data_arguments_supply_masks_in_any_position() {
    for call in [
        "dplyr::mutate(new = .data$missing, .data = d)",
        "dplyr::select(.data$missing, .data = d)",
        "dplyr::transmute(new = .data$missing, .data = d)",
        "tidyr::pivot_longer(cols = .data$missing, data = d)",
    ] {
        let diagnostics = check(&format!("d <- data.frame(x = 1L)\n{call}\n"));
        assert!(
            diagnostics.iter().any(|d| d.code == "RY060"),
            "{call}: {diagnostics:?}"
        );
        let valid = call.replace("missing", "x");
        let diagnostics = check(&format!("d <- data.frame(x = 1L)\n{valid}\n"));
        assert!(
            diagnostics
                .iter()
                .all(|d| !matches!(d.code, "RY010" | "RY060" | "RY061")),
            "{valid}: {diagnostics:?}"
        );
    }
}

#[test]
fn tidyselect_without_a_data_formal_keeps_an_unknown_mask() {
    let diagnostics = check("dplyr::vars(1L, .data$column)\n");
    assert!(
        diagnostics
            .iter()
            .all(|d| !matches!(d.code, "RY060" | "RY061")),
        "{diagnostics:?}"
    );
}

#[test]
fn data_arguments_are_checked_once_in_the_caller_scope() {
    for call in [
        "dplyr::select(missing_data, column)",
        "dplyr::select(column, .data = missing_data)",
        "dplyr::transmute(column, .data = missing_data)",
    ] {
        let diagnostics = check(call);
        let unbound: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY010").collect();
        assert_eq!(unbound.len(), 1, "{call}: {diagnostics:?}");
        assert!(
            unbound[0].message.contains("missing_data"),
            "{diagnostics:?}"
        );
    }
}

#[test]
fn named_data_arguments_preserve_result_schemas_and_values() {
    let (diagnostics, scope) = check_with_scope(
        "d <- data.frame(x = 1L)\n\
         changed <- dplyr::mutate(new = x + 1L, .data = d)\n\
         value <- with(expr = x + 1L, data = d)\n\
         joined <- dplyr::left_join(y = data.frame(x = 1L, z = 2L), x = d, by = \"x\")\n",
    );
    assert!(
        diagnostics
            .iter()
            .all(|d| !matches!(d.code, "RY010" | "RY060" | "RY061")),
        "{diagnostics:?}"
    );
    assert_eq!(scope.get("value").unwrap().mode, Mode::Integer);
    for (binding, column) in [("changed", "new"), ("joined", "z")] {
        let columns = scope.get(binding).unwrap().columns.as_ref().unwrap();
        assert!(
            columns.columns.iter().any(|(name, _)| name == column),
            "{binding}: {columns:?}"
        );
    }
}

#[test]
fn character_name_vectors_do_not_make_the_data_pronoun_atomic() {
    let diagnostics = check("tidyselect::vars_rename(c('a', 'b'), B = .data$b)");
    assert!(
        diagnostics
            .iter()
            .all(|d| !matches!(d.code, "RY060" | "RY061")),
        "{diagnostics:?}"
    );
}

#[test]
fn s3_generic_inherits_embrace_defusing_from_its_methods() {
    let diagnostics = check(
        "summarise_col <- function(data, ...) UseMethod(\"summarise_col\")\n\
         summarise_col.data.frame <- function(data, col, ...) dplyr::select(data, {{ col }})\n\
         plain <- function(data, ...) UseMethod(\"plain\")\n\
         plain.data.frame <- function(data, col, ...) print(col)\n\
         summarise_col(mtcars, col = mpg)\n\
         plain(mtcars, col = unbound_column)\n",
    );
    let unbound = |name: &str| {
        diagnostics
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains(&format!("`{name}`")))
    };
    assert!(
        !unbound("mpg"),
        "an embracing S3 method must make the generic's dots defused: {diagnostics:?}"
    );
    assert!(
        unbound("unbound_column"),
        "an evaluating S3 method must keep its generic's dots eager: {diagnostics:?}"
    );
}
