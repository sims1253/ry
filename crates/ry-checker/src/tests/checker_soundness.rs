//! Regression tests for Wave 1B `ry-checker` soundness bugs:
//! F127, F134, F136, F142, F152, F154, F158, F187, F191, F228, F255.

use super::*;

// ── F127: fixpoint stuck-bottom deferral ───────────────────────────────────

#[test]
fn f127_unpruned_fixpoint_defers_recursive_fn_reading_external_bottom() {
    // Pass 1 evaluates `a()` (which calls `z()`, staying bottom in pass 1),
    // making `y()` unreachable in `f`. In pass 2, `a` resolves first, then
    // `[f]` reaches still-bottom `[y]` and must defer rather than clobber `f`
    // to `unknown`.
    let src = "\
        a <- function() z()\n\
        f <- function(n) if (n == 0L) { a(); y() } else f(n - 1L)\n\
        y <- function() zz()\n\
        z <- function() 1L\n\
        zz <- function() \"hello\"\n\
        out <- f(3L)\n\
        bad <- out + 1L\n";
    let (diags, scope) = check_with_scope(src);
    assert_eq!(scope.get("out").unwrap().mode, Mode::Character);
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 on `out + 1L` once `f` converges to character: {diags:?}"
    );
}

#[test]
fn f127_pruned_fixpoint_waking_mutual_recursion_matches_cold_check() {
    let mut project = Project::new();
    project.add_file(
        "seed.R".into(),
        parse_file("seed.R", "seed <- function() 1L\n"),
    );
    project.add_file(
        "rec.R".into(),
        parse_file(
            "rec.R",
            "a_rec <- function(n) z_rec(n)\n\
             z_rec <- function(n) if (n == 0L) seed() else a_rec(n - 1L)\n\
             bad <- a_rec(1L) + 1L\n",
        ),
    );
    let initial = project.check_incremental();
    let initial_ry040: Vec<_> = initial
        .iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY040")
        .collect();
    assert!(
        initial_ry040.is_empty(),
        "integer seed should not trigger RY040: {initial:?}"
    );

    // Edit `seed` to return character; pruned mutual recursion `{a_rec, z_rec}`
    // wakes after pass 1 and must converge to character without premature
    // widening to unknown on pass 2.
    project.update_file(
        "seed.R".into(),
        Arc::new(parse_file("seed.R", "seed <- function() \"str\"\n")),
    );
    let warm = project.check_incremental();
    let warm_ry040 = warm
        .iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY040")
        .count();
    let cold = project.check();
    let cold_ry040 = cold
        .iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY040")
        .count();
    assert_eq!(
        warm_ry040, 1,
        "warm pruned check must catch RY040: {warm:?}"
    );
    assert_eq!(warm_ry040, cold_ry040);
}

#[test]
fn f127_divergent_mutual_recursion_still_terminates_as_unknown() {
    let src = "\
        a_div <- function() z_div()\n\
        z_div <- function() a_div()\n\
        out <- a_div()\n";
    let (diags, scope) = check_with_scope(src);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("out").unwrap().mode, Mode::Opaque);
}

// ── F134: inline callback frame invariants ─────────────────────────────────

#[test]
fn f134_inline_callback_maintains_formals_deferred_captures_and_selective_attachments() {
    // 1. `enclosing_formals`: `hasArg(x)` matches the callback formal `x`,
    // while `hasArg(a)` does not (even though `a` is a formal of `f`).
    let has_arg_diags = check(
        "f <- function(a) {\n\
           lapply(1:3, function(x) {\n\
             ok <- methods::hasArg(x)\n\
             bad <- methods::hasArg(a)\n\
             ok\n\
           })\n\
         }\n",
    );
    let ry096: Vec<_> = has_arg_diags.iter().filter(|d| d.code == "RY096").collect();
    assert_eq!(
        ry096.len(),
        1,
        "expected RY096 only for `a`: {has_arg_diags:?}"
    );
    assert!(
        ry096[0].message.contains("hasArg(a)"),
        "RY096 should report `a`, not `x`: {:?}",
        ry096[0]
    );

    // 2. `deferred_captures`: `on.exit(print(y))` sees `y` assigned later in
    // the callback body without emitting a false-positive RY010.
    let on_exit_diags = check(
        "f <- function() {\n\
           lapply(1:3, function(x) {\n\
             on.exit(print(y))\n\
             y <- x\n\
             y\n\
           })\n\
         }\n",
    );
    assert!(
        !on_exit_diags.iter().any(|d| d.code == "RY010"),
        "deferred capture inside callback must suppress RY010 on `y`: {on_exit_diags:?}"
    );

    // 3. `selective_attached_bindings`: dynamic `include.only` inside a
    // callback must not leak into code after the callback.
    let attach_diags = check(
        "f <- function(pkg_var) {\n\
           lapply(1:3, function(x) {\n\
             library(pkg_var, character.only = TRUE, include.only = \"secret_cb_sym\")\n\
             secret_cb_sym\n\
           })\n\
           secret_cb_sym\n\
         }\n",
    );
    let leaked_ry010: Vec<_> = attach_diags
        .iter()
        .filter(|d| d.code == "RY010" && d.message.contains("secret_cb_sym"))
        .collect();
    assert_eq!(
        leaked_ry010.len(),
        1,
        "callback-scoped include.only binding must not leak outside callback: {attach_diags:?}"
    );
}

#[test]
fn f134_closures_returned_from_callbacks_keep_enclosing_deferred_captures() {
    // Closures returned from inline callbacks, blocks, `local()`, and purrr
    // formulas inherit enclosing deferred captures (names assigned later in
    // the enclosing function), while direct reads inside the eager callback
    // body itself still report RY010.
    for (label, src) in [
        (
            "lapply closure",
            "f <- function() {\n\
               hs <- lapply(1:3, function(i) { function() later4 + i })\n\
               later4 <- 2\n\
               hs[[1]]()\n\
             }\n",
        ),
        (
            "lapply block-bound closure",
            "f <- function() {\n\
               hs <- lapply(1:3, function(i) { g <- function() later4 + i; g })\n\
               later4 <- 2\n\
               hs[[1]]()\n\
             }\n",
        ),
        (
            "lapply local closure",
            "f <- function() {\n\
               hs <- lapply(1:3, function(i) local({ function() later4 + i }))\n\
               later4 <- 2\n\
               hs[[1]]()\n\
             }\n",
        ),
        (
            "purrr formula closure",
            "f <- function() {\n\
               hs <- purrr::map(1:3, ~ function() later4 + .x)\n\
               later4 <- 2\n\
               hs[[1]]()\n\
             }\n",
        ),
    ] {
        let diags = check(src);
        assert!(
            !diags.iter().any(|d| d.code == "RY010"),
            "{label} must not emit false-positive RY010 on `later4`: {diags:?}"
        );
    }

    // A direct read of `later4` inside the eager callback runs before
    // `later4 <- 2` executes and must still emit RY010.
    let direct_read_diags = check(
        "f <- function() {\n\
           hs <- lapply(1:3, function(i) later4 + i)\n\
           later4 <- 2\n\
           hs\n\
         }\n",
    );
    assert!(
        direct_read_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("later4")),
        "direct read of later-bound name inside eager callback must still report RY010: {direct_read_diags:?}"
    );
}

#[test]
fn f134_eager_callbacks_preserve_load_time_ry124_and_onload_depth() {
    // 1. Top-level `lapply` callback runs at load time -> RY124.
    let lapply_diags = check(
        "urls <- c(\"https://example.com/a\")\n\
         r <- lapply(urls, function(u) utils::download.file(u, \"x\"))\n",
    );
    assert!(
        lapply_diags.iter().any(|d| d.code == "RY124"),
        "top-level lapply callback must still emit RY124: {lapply_diags:?}"
    );

    // 2. Top-level `purrr::map` formula runs at load time -> RY124.
    let purrr_diags = check(
        "urls <- c(\"https://example.com/a\")\n\
         r <- purrr::map(urls, ~ download.file(.x, \"x\"))\n",
    );
    assert!(
        purrr_diags.iter().any(|d| d.code == "RY124"),
        "top-level purrr::map formula must still emit RY124: {purrr_diags:?}"
    );

    // 3. Eager callback directly inside `.onLoad` runs at load time -> RY124.
    let onload_diags = check(
        ".onLoad <- function(libname, pkgname) {\n\
           urls <- c(\"https://example.com/a\")\n\
           lapply(urls, function(u) utils::download.file(u, \"x\"))\n\
         }\n",
    );
    assert!(
        onload_diags.iter().any(|d| d.code == "RY124"),
        "eager callback inside .onLoad must still emit RY124: {onload_diags:?}"
    );

    // 4. Deferred closure returned from an eager callback in `.onLoad` (or at
    // top level) does not run at load time -> no RY124.
    let deferred_diags = check(
        ".onLoad <- function(libname, pkgname) {\n\
           urls <- c(\"https://example.com/a\")\n\
           lapply(urls, function(u) function() utils::download.file(u, \"x\"))\n\
         }\n",
    );
    assert!(
        !deferred_diags.iter().any(|d| d.code == "RY124"),
        "deferred closure inside .onLoad callback must not emit RY124: {deferred_diags:?}"
    );

    // 5. Eager callback inside an ordinary function is not load time -> no RY124.
    let fn_diags = check(
        "fetch_all <- function(urls) {\n\
           lapply(urls, function(u) utils::download.file(u, \"x\"))\n\
         }\n",
    );
    assert!(
        !fn_diags.iter().any(|d| d.code == "RY124"),
        "callback inside regular function must not emit RY124: {fn_diags:?}"
    );
}

// ── F136: eval_mode_for_arg normal formal vs dots ──────────────────────────

#[test]
fn f136_explicit_normal_formals_do_not_inherit_dots_eval_mode() {
    // `dbplyr::translate_sql(..., con = ...)` quotes `...` but evaluates `con` normally.
    let dbplyr_diags = check("dbplyr::translate_sql(x, con = bad_con_var)\n");
    assert!(
        dbplyr_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bad_con_var")),
        "normal formal `con` must be inferred and flag RY010: {dbplyr_diags:?}"
    );
    assert!(
        !dbplyr_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("`x`")),
        "dots argument `x` stays quoted: {dbplyr_diags:?}"
    );

    // Passing a user formal to `con` must not mark that user formal as quoting.
    let wrapper_diags = check(
        "wrap <- function(c) dbplyr::translate_sql(x, con = c)\n\
         wrap(bad_wrapper_arg)\n",
    );
    assert!(
        wrapper_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bad_wrapper_arg")),
        "wrapper formal forwarded to normal `con` must not be marked quoting: {wrapper_diags:?}"
    );

    // `dplyr::filter(.data, ..., .preserve = FALSE)` evaluates `.preserve` normally.
    let filter_diags = check(
        "df <- data.frame(x = 1L)\n\
         dplyr::filter(df, x > 0L, .preserve = bad_preserve)\n",
    );
    assert!(
        filter_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bad_preserve")),
        "normal formal `.preserve` must not inherit DataMask from `...`: {filter_diags:?}"
    );

    // `dplyr::rename_with(.data, .fn, .cols, ...)` evaluates `.fn` normally.
    let rename_diags = check(
        "df <- data.frame(x = 1L)\n\
         dplyr::rename_with(df, .fn = bad_fn, .cols = x)\n",
    );
    assert!(
        rename_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bad_fn")),
        "normal formal `.fn` must not inherit TidySelect from `...`: {rename_diags:?}"
    );
}

// ── F142: assign_nested_record_path subscripts, rebinding, root guard ──────

#[test]
fn f142_nested_record_path_infers_subscripts_checks_rebind_and_guards_root() {
    // Diagnostics inside unmodeled intermediate subscripts must fire.
    let diag_unbound = check(
        "l <- list(a = list(list(b = 1L)))\n\
         l$a[[unknown_idx]]$b <- 2L\n",
    );
    assert!(
        diag_unbound
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("unknown_idx")),
        "expected RY010 on intermediate subscript: {diag_unbound:?}"
    );

    let diag_arith = check(
        "l <- list(a = list(list(b = 1L)))\n\
         l$a[[1L + \"z\"]]$b <- 2L\n",
    );
    assert!(
        diag_arith.iter().any(|d| d.code == "RY040"),
        "expected RY040 on intermediate subscript arithmetic: {diag_arith:?}"
    );

    // Side effects inside intermediate subscripts must persist in scope.
    let (side_diags, side_scope) = check_with_scope(
        "l <- list(a = list(list(b = 1L)))\n\
         l$a[side <- 1L]$b <- 2L\n\
         bad <- side + \"z\"\n",
    );
    assert_eq!(side_scope.get("side").unwrap().mode, Mode::Integer);
    assert!(
        side_diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 using side-effect binding from intermediate subscript: {side_diags:?}"
    );

    // Rebound `[<-` must invalidate `l` on `l$a[1L]$b <- 2L`.
    let (_, rebound_scope) = check_with_scope(
        "`[<-` <- function(x, i, value) \"hijacked\"\n\
         l <- list(a = list(list(b = 1L)))\n\
         l$a[1L]$b <- 2L\n",
    );
    assert_eq!(
        rebound_scope.get("l").unwrap().mode,
        Mode::Opaque,
        "rebound `[<-` must widen nested record root to opaque"
    );

    // Atomic root must fall back to getter inference (RY061) and not fabricate
    // list column metadata.
    let (atomic_diags, atomic_scope) = check_with_scope("x <- 1L\nx$a$b <- 2L\n");
    assert!(
        atomic_diags.iter().any(|d| d.code == "RY061"),
        "atomic root `x$a$b <- 2L` must report RY061 on `x$a`: {atomic_diags:?}"
    );
    assert!(
        atomic_scope.get("x").unwrap().columns().is_none(),
        "atomic root must not acquire fabricated columns"
    );

    // Classed S3 root must not fabricate nested list field types and must not
    // emit false-positive RY061 when the final step is `$<-` over an atomic
    // field (R coerces atomic LHS of `$<-` to a list with a warning, not an
    // error).
    let (classed_diags, classed_scope) = check_with_scope(
        "x <- structure(list(a = list(b = 1L)), class = \"foo\")\n\
         x$a$b <- \"str\"\n",
    );
    assert!(
        classed_diags.is_empty(),
        "classed S3 nested write should be clean: {classed_diags:?}"
    );
    assert!(
        classed_scope.get("x").unwrap().columns().is_none(),
        "classed S3 root must clear stale columns instead of fabricating nested list metadata"
    );

    let (cfg_diags, cfg_scope) = check_with_scope(
        "s <- structure(list(meta = \"v1\"), class = \"cfg\")\n\
         s$meta$version <- 2L\n",
    );
    assert!(
        !cfg_diags.iter().any(|d| d.code == "RY061"),
        "classed list root with `$<-` on atomic field must not emit false-positive RY061: {cfg_diags:?}"
    );
    assert!(
        cfg_diags.is_empty(),
        "expected no diagnostics for classed list `$<-`: {cfg_diags:?}"
    );
    assert!(
        cfg_scope.get("s").unwrap().columns().is_none(),
        "classed list root must clear stale columns after nested write"
    );

    // Subscript diagnostics on rejected classed roots still fire.
    let cfg_sub_diags = check(
        "s <- structure(list(meta = \"v1\"), class = \"cfg\")\n\
         s$meta[[missing_idx]]$version <- 2L\n",
    );
    assert!(
        cfg_sub_diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("missing_idx")),
        "inner subscript diagnostic on classed root must still fire: {cfg_sub_diags:?}"
    );
    assert!(
        !cfg_sub_diags.iter().any(|d| d.code == "RY061"),
        "outer `$<-` on classed root must not emit RY061: {cfg_sub_diags:?}"
    );

    // Creating a new data-frame column through a classed list root must not
    // emit false-positive RY060 on the intermediate column step, while genuine
    // RY061 on deeper atomic `$` reads and RY060 inside subscript arguments
    // must still fire.
    for case in [
        "s$df$fresh[1:3] <- 1\n",
        "s$df$fresh[s$df$a > 1] <- \"hi\"\n",
        "s$df$fresh$x <- 1\n",
        "s$df$fresh[[\"x\"]] <- list(1)\n",
        "s$df[[\"fresh\"]][s$df$a > 1] <- \"hi\"\n",
    ] {
        let src =
            format!("s <- structure(list(df = data.frame(a = 1:3)), class = \"cfg\")\n{case}");
        let diags = check(&src);
        assert!(
            diags.is_empty(),
            "creating new data-frame column through classed list should be clean for `{case}`: {diags:?}"
        );
    }

    let deep_atomic_diags = check(
        "s <- structure(list(meta = \"v1\"), class = \"cfg\")\n\
         s$meta$version$major <- 2L\n",
    );
    assert!(
        deep_atomic_diags.iter().any(|d| d.code == "RY061"),
        "deeper `$` read on atomic field in classed list must still report RY061: {deep_atomic_diags:?}"
    );

    let sub_ry060_diags = check(
        "s <- structure(list(df = data.frame(a = 1:3)), class = \"cfg\")\n\
         s$df$fresh[s$df$missing > 1] <- \"hi\"\n",
    );
    assert!(
        sub_ry060_diags.iter().any(|d| d.code == "RY060"),
        "genuine RY060 inside subscript argument must still fire: {sub_ry060_diags:?}"
    );

    // Rejected environment roots (e.g. R6 instances) must clear stale field
    // schemas on nested writes instead of retaining old field types.
    let r6_nested_diags = check(
        "G <- R6::R6Class(\"G\", public = list(a = NULL))\n\
         obj <- G$new()\n\
         obj$a <- list(b = \"old\")\n\
         obj$a$b <- 1L\n\
         obj$a$b + 1L\n",
    );
    assert!(
        !r6_nested_diags.iter().any(|d| d.code == "RY040"),
        "nested write through R6 environment root must clear stale field type: {r6_nested_diags:?}"
    );
}

#[test]
fn f142_nested_record_path_still_models_null_unknown_and_list_or_null_union_roots() {
    // 1. `NULL` root promotes to `Mode::List` and tracks nested field types.
    let (null_diags, null_scope) = check_with_scope(
        "x <- NULL\n\
         x$a$b <- \"s\"\n\
         bad <- x$a$b + 1\n",
    );
    assert_eq!(
        null_scope.get("x").unwrap().mode,
        Mode::List,
        "NULL root after `x$a$b <- \"s\"` must become Mode::List, not stay NULL"
    );
    assert!(
        null_diags.iter().any(|d| d.code == "RY040"),
        "`x$a$b + 1` after writing character to NULL root must emit RY040: {null_diags:?}"
    );

    // 2. `NULL` root with `x$a[1L] <- "s"` (handled by `assign_index_target`)
    // also promotes to `Mode::List`.
    let (null_idx_diags, null_idx_scope) = check_with_scope(
        "x <- NULL\n\
         x$a[1L] <- \"s\"\n",
    );
    assert!(null_idx_diags.is_empty(), "{null_idx_diags:?}");
    assert_eq!(
        null_idx_scope.get("x").unwrap().mode,
        Mode::List,
        "NULL root after `x$a[1L] <- \"s\"` must become Mode::List"
    );

    // 3. Unknown parameter root still tracks nested field types.
    let unknown_diags = check("f <- function(o) { o$a$b <- 2; o$a$b + \"x\" }\n");
    assert!(
        unknown_diags.iter().any(|d| d.code == "RY040"),
        "unknown root `o$a$b <- 2; o$a$b + \"x\"` must emit RY040: {unknown_diags:?}"
    );

    // 4. List-or-`NULL` union root still tracks nested field types.
    let union_diags = check(
        "f <- function(p) {\n\
           x <- if (p) list() else NULL\n\
           x$a$b <- \"s\"\n\
           x$a$b + 1\n\
         }\n",
    );
    assert!(
        union_diags.iter().any(|d| d.code == "RY040"),
        "list-or-NULL union root `x$a$b <- \"s\"; x$a$b + 1` must emit RY040: {union_diags:?}"
    );
}

// ── F152: callable_function_union partial signatures & named args ──────────

#[test]
fn f152_callable_function_union_avoids_false_positive_ry092() {
    // 1. Partial-signature union (one typed member + one untyped member):
    // the untyped member may accept `1L`, so RY092 must not fire.
    let partial_diags = check(
        "wrap <- function(p) {\n\
           f <- if (p) function(x = \"a\") x else base::identity\n\
           f(1L)\n\
         }\n",
    );
    assert!(
        !partial_diags.iter().any(|d| d.code == "RY092"),
        "partial-signature union must not emit RY092: {partial_diags:?}"
    );

    // 2. Named/reordered arguments on a fully-typed union: positional check
    // would wrongly compare `b = 1L` against param 0 (`character`).
    let named_diags = check(
        "wrap <- function(p) {\n\
           f <- if (p) function(a = \"x\", b = 1L) a else function(a = \"y\", b = 2L) a\n\
           f(b = 1L, a = \"z\")\n\
         }\n",
    );
    assert!(
        !named_diags.iter().any(|d| d.code == "RY092"),
        "named/reordered call on function union must not emit RY092: {named_diags:?}"
    );

    // 3. Forwarded `...` cannot be matched positionally.
    let dots_diags = check(
        "wrap <- function(p, ...) {\n\
           f <- if (p) function(a = \"x\", b = 1L) a else function(a = \"y\", b = 2L) a\n\
           f(...)\n\
         }\n",
    );
    assert!(
        !dots_diags.iter().any(|d| d.code == "RY092"),
        "forwarded `...` call on function union must not emit RY092: {dots_diags:?}"
    );

    // 4. Genuine positional incompatibility on a fully-typed union still emits RY092.
    // Distinct return types ensure `RType::join` preserves a `Mode::Union`.
    let genuine_diags = check(
        "wrap <- function(p) {\n\
           f <- if (p) function(a = \"x\") 1L else function(a = \"y\") TRUE\n\
           f(1L)\n\
         }\n",
    );
    assert!(
        genuine_diags.iter().any(|d| d.code == "RY092"),
        "fully-typed union incompatible positional call must still emit RY092: {genuine_diags:?}"
    );
}

// ── F154 & F191: bare checkmate::assert_function uses stub assertion ───────

#[test]
fn f154_f191_bare_checkmate_assert_function_uses_stub_assertion_handler() {
    // 1. `null.ok = TRUE` preserves NULL in the narrowed union (never narrows
    // away NULL to plain `Mode::Function`).
    let (null_ok_diags, null_ok_scope) = check_with_scope(
        "library(checkmate)\n\
         f <- NULL\n\
         assert_function(f, null.ok = TRUE)\n",
    );
    assert!(null_ok_diags.is_empty(), "{null_ok_diags:?}");
    let f_ty = null_ok_scope.get("f").unwrap();
    assert!(
        f_ty.mode == Mode::Null
            || (f_ty.mode == Mode::Union
                && f_ty
                    .members()
                    .as_ref()
                    .is_some_and(|ms| ms.iter().any(|m| m.mode == Mode::Null))),
        "assert_function(f, null.ok = TRUE) must allow NULL, got {f_ty:?}"
    );

    let (_, union_scope) = check_with_scope(
        "library(checkmate)\n\
         make <- function(p) if (p) identity else NULL\n\
         f <- make(runif(1L) > 0.5)\n\
         assert_function(f, null.ok = TRUE)\n",
    );
    let u_ty = union_scope.get("f").unwrap();
    assert!(
        u_ty.mode == Mode::Union
            && u_ty
                .members()
                .as_ref()
                .is_some_and(|ms| ms.iter().any(|m| m.mode == Mode::Null)),
        "assert_function(f, null.ok = TRUE) must retain NULL member, got {u_ty:?}"
    );

    // 2. `add = coll` collects errors instead of throwing, so it must not narrow.
    let (add_diags, _) = check_with_scope(
        "library(checkmate)\n\
         check_fn <- function(x, coll) {\n\
           assert_function(x, add = coll)\n\
           x + 1L\n\
         }\n",
    );
    assert!(
        !add_diags.iter().any(|d| d.code == "RY040"),
        "`add = coll` must not narrow `x` to function: {add_diags:?}"
    );

    // 3. Invalid literal input triggers RY092.
    let invalid_diags = check(
        "library(checkmate)\n\
         assert_function(1L)\n",
    );
    assert!(
        invalid_diags.iter().any(|d| d.code == "RY092"),
        "bare checkmate::assert_function(1L) must emit RY092: {invalid_diags:?}"
    );

    // 4. Return type is `Mode::Function` (returns `x` invisibly), not `Mode::Null`.
    let (ret_diags, ret_scope) = check_with_scope(
        "library(checkmate)\n\
         out <- assert_function(identity)\n",
    );
    assert!(ret_diags.is_empty(), "{ret_diags:?}");
    assert_eq!(
        ret_scope.get("out").unwrap().mode,
        Mode::Function,
        "assert_function returns the asserted function, not NULL"
    );

    // 5a. Reordered named `x = fn` narrows `fn` itself (starting opaque so
    // narrowing is observable).
    let (_, named_scope) = check_with_scope(
        "library(checkmate)\n\
         fn <- get_fn()\n\
         assert_function(null.ok = FALSE, x = fn)\n",
    );
    assert_eq!(
        named_scope.get("fn").unwrap().mode,
        Mode::Function,
        "reordered named `x = fn` must narrow `fn` itself"
    );

    // 5b. `add = coll` collects errors instead of throwing, so `coll` must
    // never be narrowed to function.
    let (_, add_scope) = check_with_scope(
        "library(checkmate)\n\
         coll <- makeAssertCollection()\n\
         probe <- get_fn()\n\
         assert_function(add = coll, x = probe)\n",
    );
    assert_ne!(
        add_scope.get("coll").unwrap().mode,
        Mode::Function,
        "`add = coll` must never be narrowed to function"
    );
}

// ── F158: check_identical_list_subset formals, single-infer, provenance ────

#[test]
fn f158_identical_list_subset_respects_formals_single_inference_and_provenance() {
    // 1. Boolean control flags (`ignore.environment = FALSE`, `num.eq = FALSE`)
    // must not trigger RY101 on valid list-to-list comparisons.
    let control_diags = check(
        "x <- list(a = 1L)\n\
         y <- list(a = 1L)\n\
         identical(x[\"a\"], y[\"a\"], ignore.environment = FALSE)\n\
         identical(x[\"a\"], list(a = 1L), num.eq = FALSE)\n",
    );
    assert!(
        !control_diags.iter().any(|d| d.code == "RY101"),
        "identical() control flags must not trigger RY101: {control_diags:?}"
    );

    // 2. `base` must be inferred only once (no duplicate diagnostics).
    let single_infer_diags = check(
        "get_list <- function(v) list(a = v)\n\
         identical(get_list(unbound_ident_arg)[\"a\"], 1L)\n",
    );
    let ry010_count = single_infer_diags
        .iter()
        .filter(|d| d.code == "RY010" && d.message.contains("unbound_ident_arg"))
        .count();
    let ry101_count = single_infer_diags
        .iter()
        .filter(|d| d.code == "RY101")
        .count();
    assert_eq!(
        ry010_count, 1,
        "base expression must not be double-inferred: {single_infer_diags:?}"
    );
    assert_eq!(
        ry101_count, 1,
        "genuine RY101 must still fire once: {single_infer_diags:?}"
    );

    // 3. Non-base qualified `otherpkg::identical` must not trigger RY101.
    let otherpkg_diags = check(
        "x <- list(a = 1L)\n\
         otherpkg::identical(x[\"a\"], 1L)\n",
    );
    assert!(
        !otherpkg_diags.iter().any(|d| d.code == "RY101"),
        "otherpkg::identical must not trigger RY101: {otherpkg_diags:?}"
    );

    // 4. Named `x`/`y` arguments with control flags still emit RY101 when warranted.
    let named_diags = check(
        "x <- list(a = 1L)\n\
         identical(y = 1L, x = x[\"a\"], num.eq = FALSE)\n",
    );
    assert_eq!(
        named_diags.iter().filter(|d| d.code == "RY101").count(),
        1,
        "named x/y list-subset vs scalar must emit RY101: {named_diags:?}"
    );

    // 5. A later argument mutating `x` to a list must not retroactively poison
    // an earlier `x[1L]` operand's list-origin check.
    let later_rebind_diags = check(
        "x <- 1L\n\
         identical(x[1L], { x <- list(); 1L })\n",
    );
    assert!(
        !later_rebind_diags.iter().any(|d| d.code == "RY101"),
        "later argument rebinding x to list must not trigger RY101 on earlier integer x[1L]: {later_rebind_diags:?}"
    );
}

// ── F187: tail-position & expression-position function assignments ─────────

#[test]
fn f187_tail_and_expression_position_function_assignments_check_bodies() {
    for (label, src) in [
        ("block tail", "res <- { f <- function() 1L + \"bad\" }\n"),
        (
            "local tail",
            "res <- local({ f <- function() 1L + \"bad\" })\n",
        ),
        (
            "if expression arm",
            "g <- function(p) { res <- if (p) { f <- function() 1L + \"bad\" } }\n",
        ),
        ("chained assign expr", "a <- b <- function() 1L + \"bad\"\n"),
        (
            "parenthesized assign expr",
            "a <- (b <- function() 1L + \"bad\")\n",
        ),
        (
            "dead-code block tail",
            "res <- { stop(\"boom\"); f <- function() 1L + \"bad\" }\n",
        ),
    ] {
        let diags = check(src);
        assert!(
            diags.iter().any(|d| d.code == "RY040"),
            "{label} must walk function body and emit RY040: {diags:?}"
        );
    }
}

// ── F228: invalidate_script_sources forwards to audit_twin ─────────────────

#[test]
fn f228_invalidate_script_sources_forwards_to_audit_twin() {
    let dir = tempfile::tempdir().unwrap();
    let helper_path = dir.path().join("helper.R");
    let main_path = dir.path().join("main.R");
    std::fs::write(&helper_path, "val <- 1L\n").unwrap();
    let main_src = "\
        source(\"helper.R\")\n\
        x <- stats::rnorm(1L)\n\
        initial_err <- \"a\" + 1L\n\
        from_helper <- val + 1L\n";
    std::fs::write(&main_path, main_src).unwrap();

    let mut project = Project::new();
    // Degrade `stats` so `audit_twin` is created on the first check when
    // `initial_err` produces a finding after `stats::rnorm` sets degraded_use.
    project.set_degraded_stubs(std::collections::BTreeSet::from(["stats".to_string()]));
    project.set_script_entrypoint(Some(crate::ScriptEntrypointOptions::new(
        dir.path().to_path_buf(),
    )));
    let main_path_str = main_path.to_string_lossy().to_string();
    let mut parsed_main = parse_file(&main_path_str, main_src);
    parsed_main.native_path = Some(main_path.clone());
    project.add_file(main_path_str.clone(), parsed_main);

    let first = project.check_incremental();
    let first_ry040 = first
        .iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY040")
        .count();
    assert_eq!(
        first_ry040, 1,
        "first check should report only initial_err: {first:?}"
    );

    // Update the sourced helper on disk so `val + 1L` becomes a type error,
    // invalidate script sources, and run incremental check. `audit_twin` must
    // also invalidate its script source cache so the new RY040 is not dropped.
    std::fs::write(&helper_path, "val <- \"now_char\"\n").unwrap();
    project.invalidate_script_sources();

    let second = project.check_incremental();
    let second_ry040 = second
        .iter()
        .flat_map(|(_, ds)| ds)
        .filter(|d| d.code == "RY040")
        .count();
    assert_eq!(
        second_ry040, 2,
        "after helper.R edit and invalidate_script_sources, both RY040s must survive audit_twin: {second:?}"
    );
}

// ── F255: named subassignment on atomic vectors ────────────────────────────

#[test]
fn f255_named_subassignment_on_atomic_vector_coerces_schema_and_keeps_ry061() {
    // 1. Character vector + integer write: element coerces to scalar character,
    // so `x[["b"]] + 1L` emits RY040 and `x$b` emits RY061.
    let (char_diags, char_scope) = check_with_scope(
        "x <- c(a = \"hello\")\n\
         x[\"b\"] <- 1L\n\
         v <- x[[\"b\"]]\n\
         bad <- v + 1L\n\
         dollar <- x$b\n",
    );
    assert_eq!(char_scope.get("v").unwrap().mode, Mode::Character);
    assert_eq!(char_scope.get("v").unwrap().length(), Length::One);
    assert!(
        char_diags.iter().any(|d| d.code == "RY040"),
        "coerced character element + 1L must emit RY040: {char_diags:?}"
    );
    assert!(
        char_diags.iter().any(|d| d.code == "RY061"),
        "`$` on named atomic vector after named subassign must emit RY061: {char_diags:?}"
    );

    // 2. Double vector + integer write via `[[`: element coerces to scalar double.
    let (dbl_diags, dbl_scope) = check_with_scope(
        "x <- c(a = 1.0)\n\
         x[[\"b\"]] <- 1L\n\
         v <- x[[\"b\"]]\n",
    );
    assert!(dbl_diags.is_empty(), "{dbl_diags:?}");
    assert_eq!(dbl_scope.get("v").unwrap().mode, Mode::Double);
    assert_eq!(dbl_scope.get("v").unwrap().length(), Length::One);

    // 3. Multi-element replacement into single named atomic slot stores scalar mode.
    let (len_diags, len_scope) = check_with_scope(
        "x <- \"hello\"\n\
         x[\"b\"] <- c(1L, 2L)\n\
         v <- x[[\"b\"]]\n",
    );
    assert!(len_diags.is_empty(), "{len_diags:?}");
    assert_eq!(len_scope.get("v").unwrap().mode, Mode::Character);
    assert_eq!(len_scope.get("v").unwrap().length(), Length::One);

    // 4. `$<-` on an atomic vector coerces it to a list, so subsequent `$` is valid.
    let (list_diags, list_scope) = check_with_scope(
        "x <- c(a = 1L)\n\
         x$b <- 2L\n\
         v <- x$b\n",
    );
    assert!(
        !list_diags.iter().any(|d| d.code == "RY061"),
        "`$<-` coerces atomic vector to list, so subsequent `$` is valid: {list_diags:?}"
    );
    assert_eq!(list_scope.get("v").unwrap().mode, Mode::Integer);
}
