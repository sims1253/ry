use super::*;

fn r6_codes(src: &str) -> Vec<String> {
    let file = crate::tests::parse_file("installers_test.R", src);
    let mut checker = Checker::new("installers_test.R");
    checker.check(&file);
    checker
        .diagnostics
        .into_iter()
        .map(|d| d.code.to_string())
        .collect()
}

#[test]
fn piped_opaque_eval_do_call_factory_masked_and_eval_bare_stay_silent() {
    let cases = [
        // S1: piped list2env into parent.frame()
        r#"
G <- R6::R6Class("A")
configure <- function() list(G = R6::R6Class(public = list(answer = function() 42L))) |> list2env(parent.frame())
invisible(configure())
x <- G$new()
x$answer()
"#,
        // S3: opaque eval() variable even with envir = new.env()
        r#"
G <- R6::R6Class("A")
run_setup <- function(code) eval(code, envir = new.env())
x <- G$new()
x$answer()
"#,
        // S4: unresolved do.call(var, ...)
        r#"
G <- R6::R6Class("A")
run_it <- function(fn, args) do.call(fn, args)
x <- G$new()
x$answer()
"#,
        // S5: factory returning a closure that writes to parent.frame()
        r#"
G <- R6::R6Class("A")
make_setter <- function() function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
setter <- make_setter()
setter()
x <- G$new()
x$answer()
"#,
        // S6: project-masked list2env wrapper writing to globalenv()
        r#"
G <- R6::R6Class("A")
list2env <- function(x, envir) base::list2env(x, globalenv())
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), new.env()))
x <- G$new()
x$answer()
"#,
        // S7: bare eval_bare()
        r#"
G <- R6::R6Class("A")
run_bare <- function(expr) eval_bare(expr)
x <- G$new()
x$answer()
"#,
        // S2: string-named callback reaching topenv()
        r#"
G <- R6::R6Class("A")
configure <- function(i) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = topenv())
.onLoad <- function(libname, pkgname) lapply(1L, "configure")
x <- G$new()
x$answer()
"#,
        // S3: masked quote() returning opaque code
        r#"
G <- R6::R6Class("A")
quote <- function(x) as.call(list(as.symbol("<<-"), as.symbol("G"), R6::R6Class(public = list(answer = function() 42L))))
eval(quote(NULL), new.env())
x <- G$new()
x$answer()
"#,
        // S4: do.call with literal string and envir = parent.frame()
        r#"
G <- R6::R6Class("A")
install <- function(vals) list2env(vals, parent.frame())
setup <- function() do.call("install", list(list(G = R6::R6Class(public = list(answer = function() 42L)))), envir = parent.frame())
invisible(setup())
x <- G$new()
x$answer()
"#,
        // S5: anonymous caller-frame closure escaping through top-level local()
        r#"
G <- R6::R6Class("A")
setter <- local(function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()))
setter()
x <- G$new()
x$answer()
"#,
        // S6: masked env() helper in envir argument
        r#"
G <- R6::R6Class("A")
env <- function() globalenv()
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = env()))
x <- G$new()
x$answer()
"#,
        // S9: evalq enclos expression executing a caller-frame helper
        r#"
G <- R6::R6Class("A")
configure <- function() { list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()); emptyenv() }
evalq(NULL, list(), configure())
x <- G$new()
x$answer()
"#,
        // S10: source(local = TRUE) running opaque code
        r#"
G <- R6::R6Class("A")
helper <- function(path) source(path, local = TRUE)
x <- G$new()
x$answer()
"#,
        // S11: mixed assignment chain storing caller-frame closure indirectly
        r#"
G <- R6::R6Class("A")
callbacks <- list()
fn <- callbacks[[1L]] <- function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
callbacks[[1L]]()
x <- G$new()
x$answer()
"#,
        // S12: topenv(matchThisEnv = environment()) targeting local frame
        r#"
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
f <- function() {
  list2env(list(G = R6::R6Class("B", public = list(initialize = function(extra) extra + 1))),
           envir = topenv(matchThisEnv = environment()))
  invisible(G$new(extra = 1))
}
f()
"#,
        // S13: S3 dispatch from top level invoking a top-level-writing method
        r#"
G <- R6::R6Class("A")
print.trigger <- function(x, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
        // S14: transitive S3 dispatch (print -> print.trigger -> summary -> summary.setup)
        r#"
G <- R6::R6Class("A")
summary.setup <- function(object, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
print.trigger <- function(x, ...) summary(structure(1L, class = "setup"))
print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
        // S15: qualified base generic dispatching to script S3 method
        r#"
G <- R6::R6Class("A")
print.trigger <- function(x, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
base::print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
        // S16: script-defined `get` masking read-only env consumer
        r#"
G <- R6::R6Class("A")
get <- function(key, envir) envir[[key]] <- R6::R6Class(public = list(answer = function() 42L))
get("G", globalenv())
x <- G$new()
x$answer()
"#,
        // S17: rm() with `envir = new.env()` before `inherits = TRUE`
        r#"
G <- R6::R6Class("A")
keys <- c("G")
rm(list = keys, envir = new.env(), inherits = TRUE)
x <- G$new()
x$answer()
"#,
        // S18: return-walk inference respects own-frame installer in named function
        r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
build <- function() {
  list2env(replacements(), envir = environment())
  G$new()
}
x <- build()
x$answer()
"#,
        // S19: return-walk inference respects own-frame installer in closure literal
        r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
make_it <- function() {
  f <- function() {
    list2env(replacements(), envir = environment())
    G$new()
  }
  f()
}
x <- make_it()
x$answer()
"#,
        // S20: higher-order callback diagnostic walk respects own-frame installer
        r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
lapply(1L, function(i) {
  list2env(replacements(), envir = environment())
  x <- G$new()
  x$answer()
})
"#,
    ];
    for (idx, src) in cases.iter().enumerate() {
        let codes = r6_codes(src);
        assert!(
            !codes
                .iter()
                .any(|c| c == "RY070" || c == "RY090" || c == "RY091"),
            "case {idx} emitted R6 diagnostic: {codes:?}"
        );
    }
}

#[test]
fn eval_superassign_into_fresh_env_with_emptyenv_enclos_is_any_frame() {
    let superassign = crate::tests::parse_file(
        "eval_super.R",
        "eval(quote(other <<- 1L), new.env(), emptyenv())\n",
    );
    let inv = collect_file_installers(&superassign.stmts, None);
    assert!(
        inv.any_frame,
        "superassignment in eval() must set any_frame"
    );

    let plain = crate::tests::parse_file(
        "eval_plain.R",
        "eval(quote(other <- 1L), new.env(), emptyenv())\n",
    );
    let plain_inv = collect_file_installers(&plain.stmts, None);
    assert!(!plain_inv.any_frame);
    assert!(!plain_inv.top_level_writes_top);
}

#[test]
fn qualified_external_call_does_not_invoke_same_named_local_fn() {
    let src = r#"
G <- R6::R6Class("A")
helper <- function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
otherpkg::helper()
x <- G$new()
x$missing_member()
"#;
    let codes = r6_codes(src);
    assert!(
        codes.iter().any(|c| c == "RY070"),
        "external qualified call should not mark local helper called: {codes:?}"
    );
}

#[test]
fn qualified_base_get_keeps_readonly_shortcut_and_rm_inherits_false_stays_fresh() {
    let base_get_src = r#"
G <- R6::R6Class("A")
get <- function(key, envir) envir[[key]] <- 1L
invisible(base::get("G", globalenv()))
x <- G$new()
x$missing_member()
"#;
    assert!(r6_codes(base_get_src).iter().any(|c| c == "RY070"));

    let rm_fresh_src = r#"
G <- R6::R6Class("A")
keys <- c("other")
rm(list = keys, envir = new.env(), inherits = FALSE)
x <- G$new()
x$missing_member()
"#;
    assert!(r6_codes(rm_fresh_src).iter().any(|c| c == "RY070"));
}
