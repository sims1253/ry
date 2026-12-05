use super::*;

/// Standalone `rlang` assertion helpers must consult `package_typeshed("rlang")`
/// so a degraded `rlang` stub (#811) suppresses RY092 and returns `unknown`
/// instead of concrete `NULL`.
#[test]
fn degraded_rlang_standalone_assertion_skips_ry092_and_returns_unknown() {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rlang = ry_typeshed::load_package("rlang")
        .expect("embedded rlang stub")
        .degraded(&flag);
    let mut stubs = std::collections::BTreeMap::new();
    stubs.insert("rlang".to_string(), rlang);
    let stubs = Arc::new(stubs);

    let src = "\
check_string <- function(x, allow_null = FALSE, arg = caller_arg(x), call = caller_env()) NULL
f <- function() {
  x <- 1L
  r <- check_string(x)
  r()
}
";
    let diags = check_with(src, |c| {
        c.set_user_stubs(Arc::clone(&stubs));
    });
    assert!(
        !diags.iter().any(|d| d.code == "RY092" || d.code == "RY070"),
        "degraded standalone assertion must not emit RY092 or RY070: {diags:?}"
    );
    assert!(
        flag.load(std::sync::atomic::Ordering::Relaxed),
        "degraded rlang mark should be recorded"
    );
}

/// A degraded stub carrying a `test_template` return rule must suppress RY106
/// and yield `unknown` instead of applying the audited mode-collapse rule.
#[test]
fn degraded_test_template_stub_skips_ry106_and_returns_unknown() {
    let stub: ry_typeshed::Typeshed = serde_json::from_str(
        r#"{
            "schema_version": "1",
            "package": "tplpkg",
            "version": "1.0.0",
            "functions": {
                "my_ifelse": {
                    "params": [
                        {"name": "test", "required": true},
                        {"name": "yes", "required": true},
                        {"name": "no", "required": true}
                    ],
                    "return": {"mode": "yes_or_no", "length": "test", "na": true},
                    "return_mode": {
                        "kind": "test_template",
                        "test": "test",
                        "values": ["yes", "no"]
                    }
                }
            }
        }"#,
    )
    .expect("valid stub");

    let src = "x <- tplpkg::my_ifelse(NA, \"a\", \"b\")\ny <- x + 1L\n";

    let mut audited_stubs = std::collections::BTreeMap::new();
    audited_stubs.insert("tplpkg".to_string(), stub.clone());
    let audited_stubs = Arc::new(audited_stubs);
    let audited_diags = check_with(src, |c| {
        c.set_user_stubs(Arc::clone(&audited_stubs));
    });
    assert!(
        audited_diags.iter().any(|d| d.code == "RY106"),
        "control check should emit RY106: {audited_diags:?}"
    );

    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut degraded_stubs = std::collections::BTreeMap::new();
    degraded_stubs.insert("tplpkg".to_string(), stub.degraded(&flag));
    let degraded_stubs = Arc::new(degraded_stubs);
    let degraded_diags = check_with(src, |c| {
        c.set_user_stubs(Arc::clone(&degraded_stubs));
    });
    assert!(
        degraded_diags.is_empty(),
        "degraded test_template stub must suppress RY106 and return unknown: {degraded_diags:?}"
    );
    assert!(
        flag.load(std::sync::atomic::Ordering::Relaxed),
        "degraded mark should be recorded"
    );
}

/// Compound non-NULL + length guards exclude NULL defaults in `switch()` (#970).
#[test]
fn switch_null_default_honors_length_narrowing_guards() {
    let src = "\
f <- function(x = NULL) {
  if (!is.null(x) && length(x) == 1L) switch(x, a = 1, b = 2)
}
g <- function(x = NULL) {
  if (length(x) == 0L) return(NULL)
  switch(x, a = 1, b = 2)
}
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY001"),
        "expected no RY001 after length/non-NULL guards: {diags:?}"
    );
}

/// String literals, shadowing closures, later `missing()` checks, and
/// conditional loop binds must not cause false-positive RY091 (#979).
#[test]
fn ry091_stays_silent_for_strings_shadowing_closures_later_missing_and_loops() {
    let src = "\
f1 <- function(init, x) {
  label <- \"x\"
  if (init) x <- 1
  x + 1
}
f1(TRUE)

f2 <- function(mode, x) {
  if (mode == \"x\") x <- 1
  x + 1
}
f2(\"x\")

f3 <- function(init, x) {
  y <- lapply(1:3, function(x) x + 1)
  if (init) x <- 1
  x + 1
}
f3(TRUE)

f4 <- function(init, x) {
  if (init) x <- 1
  if (!missing(x)) print(x)
  x + 1
}
f4(TRUE)

f5 <- function(x) {
  for (i in 1:2) {
    if (i == 1) x <- 1
  }
  x + 1
}
f5()
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY091"),
        "expected no RY091: {diags:?}"
    );
}

/// Non-base qualified `invisible()`/`return()` must not be treated as base exits (#996).
#[test]
fn qualified_non_base_invisible_is_not_base_exit() {
    let src = "\
f <- function() otherpkg::invisible(\"s\")
f() + 1L
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY040"),
        "otherpkg::invisible() must not claim string return: {diags:?}"
    );
}

/// `data.frame()` with unnamed non-atomic or opaque arguments does not claim
/// length 1 when the argument may expand to zero or many columns (#968).
#[test]
fn data_frame_unnamed_non_atomic_length_is_unknown() {
    let (diags, scope) = check_with_scope(
        "\
d1 <- data.frame(iris)
d2 <- data.frame(data.frame())
f <- function(x) data.frame(x)
d3 <- f(unknown_fn())
",
    );
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("d1").unwrap().length, Length::Known(5));
    assert_eq!(scope.get("d2").unwrap().length, Length::Unknown);
    assert_eq!(scope.get("d3").unwrap().length, Length::Unknown);
}

/// Unseen callee tidyselect `&`/`|` on strings stays quiet while `||` still flags (#969).
#[test]
fn unseen_callee_tidyselect_char_and_or_quiet_but_scalar_or_flags() {
    let ok = check(
        "\
f <- function(d) {
  somepkg::sel(d, \"a\" | \"b\")
  somepkg::sel(d, \"a\" & !\"b\")
}
",
    );
    assert!(
        !ok.iter().any(|d| d.code == "RY031"),
        "expected no RY031 on tidyselect &/|: {ok:?}"
    );

    let bad = check("f <- function(d) somepkg::sel(d, \"a\" || \"b\")\n");
    assert!(
        bad.iter().any(|d| d.code == "RY031"),
        "expected RY031 on scalar || with strings: {bad:?}"
    );
}

/// R6 complete inventory (`r-typeshed v0.7.3`) enables bare `R6Class` checking
/// after `library(R6)`, while `assign("R6Class", ...)` and project `$.*`
/// methods keep R6 checks silent (#648).
#[test]
fn r6_complete_inventory_and_soundness_guards() {
    let attached = check(
        "\
library(R6)
Thing <- R6Class(\"Thing\", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()
",
    );
    assert!(
        attached.iter().any(|d| d.code == "RY070"),
        "expected RY070 on undefined R6 member after library(R6): {attached:?}"
    );

    let assigned = check(
        "\
library(R6)
assign(\"R6Class\", function(...) list())
Thing <- R6Class(\"Thing\", public = list(run = function() 1))
t1 <- Thing$new()
t1$walk()
",
    );
    assert!(
        !assigned.iter().any(|d| d.code == "RY070"),
        "assign(\"R6Class\", ...) must keep R6 unchecked: {assigned:?}"
    );

    let mutated = check(
        "\
`$.MyExtra` <- function(x, name) function() 42
A <- R6::R6Class(\"A\", public = list(foo = function() 1))
x <- A$new()
y <- x
class(y) <- c(\"MyExtra\", class(y))
x$bar()
",
    );
    assert!(
        !mutated.iter().any(|d| d.code == "RY070"),
        "project `$` method must keep R6 unchecked: {mutated:?}"
    );
}

/// Top-level dynamic `assign()` silences #972 RY070, while joining two
/// arithmetic-result branches preserves `non_function` (lattice idempotence).
#[test]
fn ry070_arithmetic_top_level_assign_and_branch_join() {
    let assigned = check(
        "\
mu <- unknown_fn()
v <- mu * 2
nm <- \"v\"
assign(nm, function(x) x + 1)
v(mu)
",
    );
    assert!(
        !assigned.iter().any(|d| d.code == "RY070"),
        "top-level dynamic assign() must keep #972 RY070 silent: {assigned:?}"
    );

    let joined = check(
        "\
f <- function(c, mu) {
  if (c) v <- mu * 2 else v <- mu * 3
  v(mu)
}
",
    );
    assert!(
        joined.iter().any(|d| d.code == "RY070"),
        "joining two arithmetic results must preserve non_function: {joined:?}"
    );
}

/// `NextMethod()` / `UseMethod()` forward formals implicitly, silencing RY111 (#974).
#[test]
fn ry111_stays_silent_when_method_forwards_via_next_method() {
    let src = "\
helper <- function(x, data = NULL, ci = NULL) x
foo.sub <- function(x, data = NULL, ci = NULL, ...) {
  helper(x, data = NULL, ci = NULL)
  NextMethod()
}
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY111"),
        "NextMethod() must keep RY111 silent: {diags:?}"
    );
}

/// `library(lubridate)` in the `then` branch must not leak into `else` (#933).
#[test]
fn executed_attachments_do_not_leak_across_if_else() {
    let src = "\
f <- function(cond) {
  if (cond) {
    library(lubridate)
  } else {
    date()
  }
}
if (TRUE) {
  library(lubridate)
} else {
  date()
}
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY091"),
        "library(lubridate) in then-arm must not leak into else-arm: {diags:?}"
    );
}

/// Vendored `r-typeshed v0.7.3` drops exact closed classes on `lm()`/`aov()` so
/// multi-response fits and `Error()` strata do not emit FP RY050.
#[test]
fn model_fits_do_not_claim_exact_closed_class() {
    let src = "\
r2x <- function(model, ...) UseMethod(\"r2x\")
r2x.mlm <- function(model, ...) 1
r2x.aovlist <- function(model, ...) 2
f <- function() {
  m <- lm(cbind(qsec, drat) ~ wt + mpg, data = mtcars)
  a <- aov(mpg ~ wt + Error(cyl), data = mtcars)
  c(r2x(m), r2x(a))
}
";
    let diags = check(src);
    assert!(
        !diags.iter().any(|d| d.code == "RY050"),
        "multi-response lm()/aov() must not emit RY050: {diags:?}"
    );
}

/// R6 instance `obj$new()` falls through to member checking when `obj` is not a
/// closed generator (#1012).
#[test]
fn r6_instance_new_member_call_is_checked() {
    let missing = check(
        "\
Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1))
obj <- Gen$new()
obj$new()
",
    );
    assert!(
        missing.iter().any(|d| d.code == "RY070"),
        "expected RY070 on obj$new() when instance has no `new` member: {missing:?}"
    );

    let defined = check(
        "\
Gen <- R6::R6Class(\"Gen\", public = list(new = function() 1))
obj <- Gen$new()
obj$new()
",
    );
    assert!(
        !defined.iter().any(|d| d.code == "RY070"),
        "expected no RY070 when instance defines `new`: {defined:?}"
    );
}

/// R6 generators inside top-level control flow (`if`/`for`/`while`) are not
/// collected as closed top-level definitions (#1012).
#[test]
fn r6_generator_inside_top_level_control_flow_is_not_collected() {
    for src in [
        "if (TRUE) { Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1)) }\nx <- Gen$new()\nx$missing()\n",
        "for (i in 1:1) { Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1)) }\nx <- Gen$new()\nx$missing()\n",
        "while (FALSE) { Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1)) }\nx <- Gen$new()\nx$missing()\n",
    ] {
        let diags = check(src);
        assert!(
            !diags.iter().any(|d| d.code == "RY070"),
            "control-flow R6Class must stay open: {diags:?}"
        );
    }
}

/// `e$registerS3method(...)` and `e$attach(...)` set `runtime_dispatch = true`
/// despite `dollar_args: false` in `collect_r6_name_uses` (#1012).
#[test]
fn r6_dollar_runtime_dispatch_helpers_silence_member_checks() {
    for call in [
        "e$registerS3method(\"$\", \"Gen\", function(x, name) function() 1)",
        "e$attach(list())",
    ] {
        let src = format!(
            "\
Gen <- R6::R6Class(\"Gen\", public = list(run = function() 1))
setup <- function(e) {call}
x <- Gen$new()
x$missing()
"
        );
        let diags = check(&src);
        assert!(
            !diags.iter().any(|d| d.code == "RY070"),
            "`{call}` must mark runtime_dispatch and silence RY070: {diags:?}"
        );
    }
}

/// `Child$get_inherit()$set(...)` keeps `Parent` open, and `replaces_self`
/// tracks aliases of `self` such as `y <- self; class(y) <- ...` (#1012).
#[test]
fn r6_parent_mutation_via_child_and_self_alias_replacement_keep_class_open() {
    let mutated_parent = check(
        "\
Parent <- R6::R6Class(\"Parent\", public = list(a = function() 1))
Child <- R6::R6Class(\"Child\", inherit = Parent, public = list(b = function() 2))
Child$get_inherit()$set(\"public\", paste0(\"ex\", \"tra\"), function() 3)
p <- Parent$new()
p$extra()
",
    );
    assert!(
        !mutated_parent.iter().any(|d| d.code == "RY070"),
        "Child$get_inherit()$set(...) must keep Parent open: {mutated_parent:?}"
    );

    let non_escaping_open_child = check(
        "\
Parent <- R6::R6Class(\"Parent\", public = list(a = function() 1))
Child <- R6::R6Class(\"Child\", inherit = Parent, portable = FALSE, public = list(b = function() 2))
p <- Parent$new()
p$missing()
",
    );
    assert!(
        non_escaping_open_child.iter().any(|d| d.code == "RY070"),
        "non-escaping open child must not silence Parent RY070: {non_escaping_open_child:?}"
    );

    let self_alias = check(
        "\
Gen <- R6::R6Class(\"Gen\", public = list(
  initialize = function() {
    y <- self
    z <- y
    class(z)[1] <- \"Custom\"
  }
))
x <- Gen$new()
x$extra()
",
    );
    assert!(
        !self_alias.iter().any(|d| d.code == "RY070"),
        "indexed replacement on alias of self must keep Gen open: {self_alias:?}"
    );
}

/// S4 `slots` and `prototype` accept `base::list` and reject `otherpkg::list`
/// / `methods::list` (#1012).
#[test]
fn s4_list_qualification_accepts_base_and_rejects_other_packages() {
    let base_slots = check(
        "\
methods::setClass(\"A\", slots = base::list(x = \"numeric\"))
methods::new(\"A\", y = 1)
",
    );
    assert!(
        base_slots.iter().any(|d| d.code == "RY090"),
        "base::list in slots must be recognized: {base_slots:?}"
    );

    let other_slots = check(
        "\
methods::setClass(\"A\", slots = otherpkg::list(x = \"numeric\"))
methods::new(\"A\", y = 1)
",
    );
    assert!(
        !other_slots.iter().any(|d| d.code == "RY090"),
        "otherpkg::list in slots must keep class open: {other_slots:?}"
    );

    let base_proto = check(
        "\
methods::setClass(\"A\", slots = base::list(x = \"numeric\"), prototype = base::list(x = 1))
methods::new(\"A\", y = 1)
",
    );
    assert!(
        base_proto.iter().any(|d| d.code == "RY090"),
        "base::list in prototype must be recognized: {base_proto:?}"
    );

    let methods_proto = check(
        "\
methods::setClass(\"A\", slots = base::list(x = \"numeric\"), prototype = methods::list(x = 1))
methods::new(\"A\", y = 1)
",
    );
    assert!(
        !methods_proto.iter().any(|d| d.code == "RY090"),
        "methods::list in prototype must keep class open: {methods_proto:?}"
    );
}

/// Bare `setClass`/`representation`/`prototype` stay unchecked when the search
/// path is open, while qualified `methods::` forms still check (#1012).
#[test]
fn s4_bare_heads_respect_open_search_path() {
    for src in [
        "library(unknownpkg)\nsetClass(\"A\", slots = base::list(x = \"numeric\"))\nmethods::new(\"A\", y = 1)\n",
        "library(unknownpkg)\nmethods::setClass(\"A\", representation = representation(x = \"numeric\"))\nmethods::new(\"A\", y = 1)\n",
        "library(unknownpkg)\nmethods::setClass(\"A\", slots = base::list(x = \"numeric\"), prototype = prototype(x = 1))\nmethods::new(\"A\", y = 1)\n",
    ] {
        let diags = check(src);
        assert!(
            !diags.iter().any(|d| d.code == "RY090"),
            "bare S4 head with open search path must stay unchecked: {diags:?}"
        );
    }

    let qualified = check(
        "\
library(unknownpkg)
methods::setClass(
  \"A\",
  representation = methods::representation(x = \"numeric\"),
  prototype = methods::prototype(x = 1)
)
methods::new(\"A\", y = 1)
",
    );
    assert!(
        qualified.iter().any(|d| d.code == "RY090"),
        "qualified methods:: heads must still check under open search path: {qualified:?}"
    );
}

/// RY111: `$`/`@` member names are field/slot literals, not formal reads (#1014).
#[test]
fn ry111_dollar_and_slot_member_names_are_not_formal_reads() {
    let dollar_read = check(
        "\
helper <- function(x, data = NULL, ci = NULL) x
f <- function(model, data = NULL, ci = NULL) {
  a <- model$data
  b <- model@ci
  model$data <- a
  helper(b, data = NULL, ci = NULL)
}
",
    );
    assert_eq!(
        dollar_read.iter().filter(|d| d.code == "RY111").count(),
        2,
        "expected RY111 on both dead formals despite $/@ member names: {dollar_read:?}"
    );

    // Negative control: bracket indexing genuinely reads the formal `data`.
    let bracket_read = check(
        "\
helper <- function(x, data = NULL, ci = NULL) x
f <- function(model, data = NULL, ci = NULL) {
  a <- model[data]
  helper(a, data = NULL, ci = NULL)
}
",
    );
    assert!(
        !bracket_read.iter().any(|d| d.code == "RY111"),
        "bracket read of `data` leaves only one dead formal (no copied signature): {bracket_read:?}"
    );
}

/// RY111: `copied_signature` counts distinct pinned formals per owning frame (#1014).
#[test]
fn ry111_copied_signature_counts_per_owning_frame() {
    // Outer pins 1 dead formal (`data`), inner pins 1 dead formal (`ci`):
    // neither frame pins >= 2 dead formals, so neither NULL/string pin fires.
    let split_frames = check(
        "\
helper <- function(data = NULL, ci = \"wald\") data
outer <- function(data = NULL) {
  inner <- function(ci = \"wald\") {
    helper(data = NULL, ci = \"wald\")
  }
  inner
}
",
    );
    assert!(
        !split_frames.iter().any(|d| d.code == "RY111"),
        "formals from distinct enclosing frames must not combine into copied_signature: {split_frames:?}"
    );

    // Mixed: outer pins 2 dead formals (`data`, `predict`), inner pins 1 (`ci`).
    // Only outer's two formals should report RY111.
    let mixed_frames = check(
        "\
helper <- function(data = NULL, predict = \"link\", ci = NULL) data
outer <- function(data = NULL, predict = \"link\") {
  inner <- function(ci = NULL) {
    helper(data = NULL, predict = \"link\", ci = NULL)
  }
  inner
}
",
    );
    let ry111: Vec<_> = mixed_frames.iter().filter(|d| d.code == "RY111").collect();
    assert_eq!(
        ry111.len(),
        2,
        "expected RY111 only on outer's 2 formals: {mixed_frames:?}"
    );
    assert!(
        ry111.iter().all(|d| !d.message.contains("`ci =")),
        "inner's lone NULL pin must stay quiet: {ry111:?}"
    );
}

/// RY111: `rlang::call_match`, `rlang::current_env`, `rlang::current_call`,
/// `get`, and `get0` on the current frame silence RY111, while `get`/`get0`
/// on another environment do not (#1014).
#[test]
fn ry111_argument_reflection_additions_and_negative_controls() {
    let silent_cases = [
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE) { rlang::call_match(); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE) { rlang::current_env(); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE) { rlang::current_call(); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"na.rm\") { get(nm); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"na.rm\") { get(nm, -1L); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"na.rm\") { base::`get`(nm); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"na.rm\") { get0(nm); helper(x, na.rm = TRUE) }\n",
    ];
    for src in silent_cases {
        let diags = check(src);
        assert!(
            !diags.iter().any(|d| d.code == "RY111"),
            "current-frame reflection must keep RY111 silent:\n{src}\n{diags:?}"
        );
    }

    let firing_cases = [
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"a\", env = new.env()) { get(nm, envir = env); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, env = new.env()) { get(x = \"a\", env); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"a\", env = new.env()) { get0(nm, envir = env); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, env = new.env()) { get0(x = \"a\", env); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, env = new.env()) { mget(\"a\", pos = env); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE) { rlang::call_match(quote(identity(1L)), base::identity); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE) { otherpkg::current_env(); helper(x, na.rm = TRUE) }\n",
        "helper <- function(x, na.rm = TRUE) x\nf <- function(x, na.rm = TRUE, nm = \"a\") { otherpkg::get(nm); helper(x, na.rm = TRUE) }\n",
    ];
    for src in firing_cases {
        let diags = check(src);
        assert!(
            diags.iter().any(|d| d.code == "RY111"),
            "non-current-frame get/get0 must not silence RY111:\n{src}\n{diags:?}"
        );
    }
}

/// Non-final statement-position `invisible(...)` does not widen the function's
/// return type, while final `invisible(...)` and non-final `return(...)` still
/// contribute (#996, #1014).
#[test]
fn non_final_invisible_does_not_widen_return_type() {
    let (diags, scope) = check_with_scope(
        "\
f <- function() {
  invisible(NULL)
  1L
}
g <- function() {
  base::invisible(\"ignored\")
  1L
}
y <- f()
z <- g() + 1L
if (is.na(y)) 1L else 2L
",
    );
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("y").unwrap().mode, Mode::Integer);
    assert_eq!(scope.get("z").unwrap().mode, Mode::Integer);

    // Final-position `invisible()` (direct and inside trailing `if`) still returns its argument.
    let final_direct = check("f <- function() { 1L; invisible(\"s\") }\nf() + 1L\n");
    assert!(
        final_direct.iter().any(|d| d.code == "RY040"),
        "final invisible() must return its argument: {final_direct:?}"
    );
    let final_branch = check(
        "f <- function(c) {\n  if (c) {\n    x <- \"a\"\n    invisible(x)\n  } else {\n    x <- 1L\n    invisible(\"other\")\n  }\n}\nf(TRUE) + 1L\n",
    );
    assert!(
        final_branch.iter().any(|d| d.code == "RY040"),
        "final branch invisible(x) must preserve per-arm scope type: {final_branch:?}"
    );

    let final_branch_fn = check(
        "f <- function(flag) if (flag) function() \"s\" else function() \"s\"\ng <- f(TRUE)\ng() + 1L\n",
    );
    assert!(
        final_branch_fn.iter().any(|d| d.code == "RY040"),
        "final branch function literals must preserve return signatures: {final_branch_fn:?}"
    );

    // Non-final `return()` still exits early.
    let early_return = check("f <- function() { return(\"s\"); 1L }\nf() + 1L\n");
    assert!(
        early_return.iter().any(|d| d.code == "RY040"),
        "non-final return() must still exit early: {early_return:?}"
    );
}

/// `importFrom(otherpkg, invisible)` and `importFrom(otherpkg, return)` mask
/// bare statement-position `invisible`/`return`, while `base::` stays unmasked
/// (#996, #1014).
#[test]
fn imported_non_base_invisible_and_return_are_masked() {
    let mut checker = Checker::new("test.R");
    checker.set_imported_from(HashMap::from([
        ("invisible".to_string(), "otherpkg".to_string()),
        ("return".to_string(), "otherpkg".to_string()),
    ]));
    let file = parse_file(
        "test.R",
        "\
f_inv <- function() invisible(\"s\")
f_inv_nested <- function() { { invisible(\"s\") } }
f_ret <- function() return(\"s\")
f_ret_continues <- function() { return(\"s\"); 1L }
a <- f_inv() + 1L
b <- f_inv_nested() + 1L
c <- f_ret() + 1L
d <- f_ret_continues()
",
    );
    let (diags, scope) = checker.check_with_scope(&file);
    assert!(
        !diags.iter().any(|d| d.code == "RY040"),
        "importFrom(otherpkg, invisible/return) must mask base exit semantics: {diags:?}"
    );
    assert_eq!(
        scope.get("d").unwrap().mode,
        Mode::Integer,
        "code after importFrom(otherpkg, return) must remain reachable"
    );

    // Positive control: explicit `base::` bypasses `importFrom(otherpkg, ...)`.
    let mut base_checker = Checker::new("test.R");
    base_checker.set_imported_from(HashMap::from([
        ("invisible".to_string(), "otherpkg".to_string()),
        ("return".to_string(), "otherpkg".to_string()),
    ]));
    let base_file = parse_file(
        "test.R",
        "\
g_inv <- function() base::invisible(\"s\")
g_ret <- function() base::return(\"s\")
a <- g_inv() + 1L
b <- g_ret() + 1L
",
    );
    let base_diags = base_checker.check(&base_file);
    assert_eq!(
        base_diags.iter().filter(|d| d.code == "RY040").count(),
        2,
        "base::invisible and base::return must stay unmasked: {base_diags:?}"
    );
}

/// `infer_assert_scalar_call` must not narrow on unrelated `otherpkg::`
/// qualifiers (#933, #1014).
#[test]
fn assert_scalar_call_rejects_unrelated_package_qualifier() {
    for src in [
        "f <- function(x) { otherpkg::assert_character_scalar(x); x + 1L }\n",
        "f <- function(x) { otherpkg::assert_function(x); x + 1L }\n",
    ] {
        let diags = check(src);
        assert!(
            !diags.iter().any(|d| d.code == "RY040"),
            "otherpkg:: assert helper must not narrow:\n{src}\n{diags:?}"
        );
    }

    // Positive controls: unqualified unmasked helper and `checkmate::assert_function`.
    for src in [
        "f <- function(x) { assert_character_scalar(x); x + 1L }\n",
        "f <- function(x) { checkmate::assert_function(x); x + 1L }\n",
    ] {
        let diags = check(src);
        assert!(
            diags.iter().any(|d| d.code == "RY040"),
            "unmasked scalar assertion or checkmate::assert_function must still narrow:\n{src}\n{diags:?}"
        );
    }
}

/// `infer_local_assign_call` accepts `base::assign`, `base:::assign`, and
/// backticked `` `assign` ``, while rejecting `otherpkg::assign` and
/// `importFrom(otherpkg, assign)` (#933, #1014).
#[test]
fn local_assign_call_accepts_base_qualified_and_rejects_otherpkg() {
    for src in [
        "base::assign(\"x\", \"hello\")\nx + 1L\n",
        "base:::assign(\"x\", \"hello\")\nx + 1L\n",
        "`assign`(\"x\", \"hello\")\nx + 1L\n",
        "base::`assign`(\"x\", \"hello\")\nx + 1L\n",
    ] {
        let diags = check(src);
        assert!(
            diags.iter().any(|d| d.code == "RY040"),
            "base assign form must bind `x` as character:\n{src}\n{diags:?}"
        );
    }

    let other_qualified = check("otherpkg::assign(\"x\", \"hello\")\nx + 1L\n");
    assert!(
        !other_qualified.iter().any(|d| d.code == "RY040"),
        "otherpkg::assign must not bind local `x`: {other_qualified:?}"
    );

    let mut imported_checker = Checker::new("test.R");
    imported_checker.set_imported_from(HashMap::from([(
        "assign".to_string(),
        "otherpkg".to_string(),
    )]));
    let imported_diags =
        imported_checker.check(&parse_file("test.R", "assign(\"x\", \"hello\")\nx + 1L\n"));
    assert!(
        !imported_diags.iter().any(|d| d.code == "RY040"),
        "importFrom(otherpkg, assign) must not bind local `x`: {imported_diags:?}"
    );
}

#[test]
fn pr_1051_coderabbit_followups() {
    // 1. Computed `sys.call(frame)` selector stays conservatively reflected (no false RY111).
    let diags = check(
        "helper <- function(na.rm = FALSE) na.rm\nouter <- function(na.rm = FALSE) {\n  frame <- sys.nframe()\n  captured <- sys.call(frame)\n  helper(na.rm = TRUE)\n  captured\n}\n",
    );
    assert!(
        !diags.iter().any(|d| d.code == "RY111"),
        "computed sys.call(frame) reflects own args: {diags:?}"
    );

    // 3. Locally masked `::` prevents `base::assign(...)` from binding `x`.
    let diags = check(
        "x <- 1L\n`::` <- function(pkg, name) function(...) NULL\nbase::assign(\"x\", \"hello\")\nx + 1L\n",
    );
    assert!(
        !diags.iter().any(|d| d.code == "RY040"),
        "masked `::` must not model base::assign: {diags:?}"
    );

    // 4. Guard-proven non-function parameter (`message = NULL` inside `is.null(message)`)
    // is skipped by R's function-mode lookup, so `base::message` runs and RY001 fires.
    let diags = check(
        "f <- function(message = NULL) {\n  if (is.null(message)) message(\"bad\")\n  if (is.na(message)) 1 else 2\n}\nf()\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "RY001"),
        "guard-proven NULL parameter must not count as opaque callback: {diags:?}"
    );

    // 5. Masked `invisible` in block-value position preserves masking return type.
    let diags = check("invisible <- function(x) \"s\"\ny <- {\n  invisible(1L)\n}\ny + 1L\n");
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "masked block-tail invisible must preserve Character return type: {diags:?}"
    );

    // 6. Masked `invisible` in block-value position preserves unforced arguments.
    let diags = check("invisible <- function(x) 1L\ny <- {\n  invisible(\"oops\" + 1L)\n}\n");
    assert!(
        !diags.iter().any(|d| d.code == "RY040"),
        "masked block-tail invisible must preserve unforced argument suppression: {diags:?}"
    );
}
