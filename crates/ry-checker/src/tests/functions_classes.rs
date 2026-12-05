use super::*;

#[test]
fn trailing_comments_preserve_function_return_types() {
    let (diagnostics, scope) = check_with_scope(
        "# header\nf <- function() {\n1L\n# return value above\n}\ng <- function() {\n'word' # inline\n# another comment\n}\nvalue <- f()\nbad <- g() + 1L\n",
    );
    assert_eq!(scope.get("value").unwrap().mode, Mode::Integer);
    assert_eq!(diagnostics.iter().filter(|d| d.code == "RY040").count(), 1);
}

#[test]
fn closure_factory_infers_inner_return() {
    // `make_counter <- function() { function() { 1L } }` produces a
    // function whose `fn_sig.return_type` is itself a function with
    // `fn_sig.return_type` = integer<1>. So `c <- make_counter()`
    // binds `c` to a function-typed value with an inferred signature,
    // and `c()` resolves to integer<1>. We verify the signature
    // through the scope and prove the type was inferred (not opaque)
    // by using the result arithmetically: integer + character must
    // fire RY040.
    let (diags, scope) = check_with_scope(
        "make_counter <- function() { function() { 1L } }\n\
             c <- make_counter()\n\
             v <- c()\n\
             bad <- v + \"x\"\n",
    );
    let c = scope.get("c").expect("c should be bound");
    assert_eq!(
        c.mode,
        Mode::Function,
        "c must be function-typed, got {:?}",
        c
    );
    let sig = c.fn_sig.clone().expect("c must carry an inferred fn_sig");
    assert_eq!(
        sig.return_type.mode,
        Mode::Integer,
        "c() must resolve to integer, got {:?}",
        sig.return_type
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from integer closure result + character, got {:?}",
        diags
    );
}

#[test]
fn closure_capture_resolves_outer_binding() {
    // `make_adder(x)` returns a closure that references the captured
    // `x`. The inner function's body `x + y` (both double via
    // defaults) produces double<1>; the outer function's `fn_sig`
    // carries that as the return type. `add5(3)` therefore resolves
    // to double<1>, proven both through the scope and by the RY040
    // on `v + "x"`.
    let (diags, scope) = check_with_scope(
        "make_adder <- function(x = 0) {\n\
             \x20 function(y = 0) { x + y }\n\
             }\n\
             add5 <- make_adder(5)\n\
             v <- add5(3)\n\
             bad <- v + \"x\"\n",
    );
    let add5 = scope.get("add5").expect("add5 should be bound");
    assert_eq!(add5.mode, Mode::Function);
    let sig = add5
        .fn_sig
        .clone()
        .expect("add5 must carry an inferred fn_sig");
    assert_eq!(
        sig.return_type.mode,
        Mode::Double,
        "add5(3) must resolve to double, got {:?}",
        sig.return_type
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from double closure result + character, got {:?}",
        diags
    );
}

#[test]
fn nested_function_definition_visible_in_outer_body() {
    // The named-return closure pattern: `g <- function() { 1L }; g`
    // inside the outer body. The body simulator processes the
    // assignment so the trailing `g` picks up `g`'s inferred
    // `fn_sig`. The outer function's return type is therefore a
    // function value with an inferred signature, and `h()`
    // resolves to integer<1>, proven through the scope and by the
    // RY040 on `v + "x"`.
    let (diags, scope) = check_with_scope(
        "f <- function() {\n\
             \x20 g <- function() { 1L }\n\
             \x20 g\n\
             }\n\
             h <- f()\n\
             v <- h()\n\
             bad <- v + \"x\"\n",
    );
    let h = scope.get("h").expect("h should be bound");
    assert_eq!(h.mode, Mode::Function);
    let sig = h.fn_sig.clone().expect("h must carry an inferred fn_sig");
    assert_eq!(
        sig.return_type.mode,
        Mode::Integer,
        "h() must resolve to integer, got {:?}",
        sig.return_type
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from integer nested-closure result + character, got {:?}",
        diags
    );
}

#[test]
fn closure_depth_cap_falls_back_to_opaque() {
    // Four levels of nested closures exceeds MAX_CLOSURE_DEPTH (3).
    // The deepest call must NOT produce a false-positive RY040 when
    // used arithmetically, because the result is opaque (we gave up
    // inferring). This verifies the depth cap is respected.
    let diags = check(
        "f1 <- function() { function() { function() { function() { 1L } } } }\n\
             a <- f1()()()()\n\
             bad <- a + \"x\"\n",
    );
    // `a` is opaque (depth cap exceeded), so `a + "x"` must NOT
    // fire RY040. We allow any diagnostics EXCEPT RY040.
    assert!(
        diags.iter().all(|d| d.code != "RY040"),
        "depth-capped closure should be opaque, not integer; got {:?}",
        diags
    );
}

#[test]
fn lapply_anon_callback_infers_integer() {
    // `lapply(1:3, function(i) i * 2L)` returns a list whose
    // elements carry the callback's integer return type. We assert
    // the inferred list type through the test scope and prove the
    // element type is real: `result[[1]]` resolves through the
    // schema to integer, so mixing it with a character fires RY040.
    let (diags, scope) = check_with_scope(
        "result <- lapply(1:3, function(i) i * 2L)\n\
             bad <- result[[1]] + \"x\"\n",
    );
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "no RY010 expected in lapply callback body, got {:?}",
        diags
    );
    let result = scope.get("result").expect("result should be bound");
    assert_eq!(result.mode, Mode::List, "got {:?}", result);
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "result[[1]] must resolve to the callback's integer element type, got {:?}",
        diags
    );
}

#[test]
fn sapply_anon_callback_simplifies_to_vector() {
    // `sapply(1:5, function(x) x * 2L)` simplifies to an integer
    // vector (callback returns length-1 integer). Using the result
    // with a character must fire RY040, proving simplification
    // happened (opaque would not fire RY040).
    let diags = check(
        "v <- sapply(1:5, function(x) x * 2L)\n\
             bad <- v + \"hello\"\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from sapply result + character, got {:?}",
        diags
    );
}

#[test]
fn sapply_named_callback_simplifies() {
    // Named user-fn callback: `dbl` returns integer (default x=1L,
    // body x * 2L). `sapply(1:5, dbl)` simplifies to integer vector.
    let diags = check(
        "dbl <- function(x = 1L) { x * 2L }\n\
             v <- sapply(1:5, dbl)\n\
             bad <- v + \"x\"\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from sapply(named_fn) + character, got {:?}",
        diags
    );
}

#[test]
fn sapply_typeshed_callback_simplifies() {
    // Typeshed callback: `floor` returns double.
    // `sapply(c(1.0, 4.0), floor)` simplifies to double vector.
    let diags = check(
        "v <- sapply(c(1.0, 4.0), floor)\n\
             bad <- v + \"x\"\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "expected RY040 from sapply(floor) + character, got {:?}",
        diags
    );

    // The integrated candidate typeshed (vendor/SOURCE cd81a0f) types
    // the complex-capable math family as union(double, complex) —
    // `sqrt(-1)` is complex in R, so a plain double claim was wrong.
    // The simplify rule declines on a union callback return instead of
    // claiming a double vector, and the arithmetic guard on the
    // may-be-complex result correctly stays silent.
    let (diags, scope) = check_with_scope("v <- sapply(c(1.0, 4.0), sqrt)\n");
    assert!(diags.is_empty(), "{diags:?}");
    let v = scope.get("v").expect("v should be bound");
    assert_ne!(
        v.mode,
        Mode::Double,
        "union-returning callbacks must not simplify to a double claim"
    );
}

#[test]
fn vapply_uses_fun_value_template() {
    // `vapply(X, FUN, FUN.VALUE)` returns FUN.VALUE's type.
    // Here FUN.VALUE = `numeric(1)` = double<1>, so the result is
    // double; using it with a character fires RY040.
    let (diags, scope) = check_with_scope(
        "v <- vapply(c(1, 2, 3), function(x) x * 2, numeric(1))\n\
             bad <- v + \"x\"\n",
    );
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "no RY010 expected in vapply, got {:?}",
        diags
    );
    let v = scope.get("v").expect("v should be bound");
    assert_eq!(
        v.mode,
        Mode::Double,
        "FUN.VALUE = numeric(1) must template the result type, got {:?}",
        v
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "double result + character must fire RY040, got {:?}",
        diags
    );
}

#[test]
fn vapply_fun_value_ignores_character_dots() {
    let (diags, scope) = check_with_scope(
        "x <- c(1, 2)\nf <- function(x, extra) x\nout <- vapply(x, f, FUN.VALUE = character(1), USE.NAMES = FALSE, extra = \"chr\")\n",
    );
    assert!(diags.is_empty(), "unexpected vapply diagnostics: {diags:?}");
    assert_eq!(scope.get("out").map(|ty| &ty.mode), Some(&Mode::Character));
}

#[test]
fn inherits_narrows_positive_and_negated_else_branches() {
    let diags = check(
        "print.foo <- function(x) 1L\nf <- function(x) { if (inherits(x, \"foo\")) print(x); if (!inherits(x, \"foo\")) 0L else print(x) }\n",
    );
    assert!(
        diags.iter().all(|diagnostic| diagnostic.code != "RY050"),
        "inherits narrowing should enable S3 dispatch: {diags:?}"
    );
}

#[test]
fn dynlib_prefix_resolves_only_with_nonempty_remainder() {
    let diags = check_with("value <- pkg_call\n", |c| {
        c.set_package_facts(ry_workspace::PackageFacts {
            native_routine_prefixes: HashSet::from(["pkg_".to_string()]),
            ..Default::default()
        });
    });
    assert!(diags.is_empty());

    let diags = check_with("value <- pkg_\n", |c| {
        c.set_package_facts(ry_workspace::PackageFacts {
            native_routine_prefixes: HashSet::from(["pkg_".to_string()]),
            ..Default::default()
        });
    });
    assert!(diags.iter().any(|d| d.code == "RY010"));
}

fn registered_native_package() -> ry_workspace::PackageFacts {
    ry_workspace::PackageFacts {
        native_registration: true,
        ..Default::default()
    }
}

/// `call_with_cleanup(native_symbol, ...)` is the cleancall
/// wrapper purrr, cli and rlang vendor; its first argument is a registered
/// native routine, not a variable. It is an ordinary R function, so the
/// native-symbol suppression is licensed by `useDynLib(..., .registration =
/// TRUE)`. Without it the vendored helper is still a callee ry cannot see,
/// which may quote its arguments, so the symbol stays quiet (#969).
#[test]
fn call_with_cleanup_symbol_is_quiet_with_or_without_registration() {
    let src = "f <- function(x) call_with_cleanup(map_impl, environment(), x)\n";

    let diags = check_with(src, |c| {
        c.set_external_bindings(HashSet::from(["call_with_cleanup".to_string()]));
        c.set_package_facts(registered_native_package());
    });
    assert!(
        !diags.iter().any(|d| d.message.contains("map_impl")),
        "registered native symbol must not be reported unbound: {diags:?}"
    );

    // Without `.registration = TRUE` the native-symbol rule does not
    // apply, but `call_with_cleanup` has no stub or project body, so its
    // arguments may be quoted and the symbol is not reported either.
    let diags = check_with(src, |c| {
        c.set_external_bindings(HashSet::from(["call_with_cleanup".to_string()]));
    });
    assert!(
        !diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("map_impl")),
        "an unseen callee's argument may be quoted: {diags:?}"
    );
}

/// Positive witness for the `.registration = TRUE` gate on `call_with_cleanup`:
/// when `call_with_cleanup` is a seen project-defined wrapper (not an unseen
/// callee), its first argument is suppressed as a native routine only when
/// `useDynLib(..., .registration = TRUE)` is declared, and reports RY010
/// without it.
#[test]
fn call_with_cleanup_seen_wrapper_requires_registration() {
    let src = "\
call_with_cleanup <- function(sym, ...) .Call(sym, ...)
f <- function(x) call_with_cleanup(map_impl, environment(), x)
";

    let with_reg = check_with(src, |c| {
        c.set_package_facts(registered_native_package());
    });
    assert!(
        !with_reg.iter().any(|d| d.message.contains("map_impl")),
        "registered native symbol must not be reported unbound: {with_reg:?}"
    );

    let without_reg = check(src);
    assert!(
        without_reg
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("map_impl")),
        "without .registration = TRUE, a seen call_with_cleanup wrapper must report map_impl unbound: {without_reg:?}"
    );
}

/// The registration gate licenses the native-symbol position only. Other
/// arguments of the same call are still ordinary reads.
#[test]
fn call_with_cleanup_still_checks_non_symbol_arguments() {
    let diags = check_with(
        "f <- function() call_with_cleanup(map_impl, undefined_thing_xyz)\n",
        |c| {
            c.set_external_bindings(HashSet::from(["call_with_cleanup".to_string()]));
            c.set_package_facts(registered_native_package());
        },
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("undefined_thing_xyz")),
        "only the first argument is a native symbol"
    );
}

#[test]
fn r6_and_s7_class_body_pronouns_are_bound() {
    let diags = check(include_str!("../../testdata/ok_r6_class_body_bindings.R"));
    assert!(
        diags.is_empty(),
        "class-body fixture should be clean: {diags:?}"
    );
}

#[test]
fn r6_non_portable_public_field_binds_in_sibling_method() {
    // `portable = FALSE` makes the object's own environment the enclosure
    // of every method, so `.dir` resolves without a `self$` prefix.
    let diags = check(
        r#"FileUploadOperation <- R6Class(
  "FileUploadOperation",
  portable = FALSE,
  class = FALSE,
  public = list(
    .dir = character(0),
    initialize = function(dir) {
      .dir <<- dir
    },
    fileBegin = function() {
      file.path(.dir, "x")
    }
  )
)
"#,
    );
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "non-portable R6 fields should be bound in sibling methods, got {diags:?}"
    );
}

#[test]
fn r6_non_portable_binds_private_and_active_members() {
    // All three member lists share one environment, so a public method may
    // name a private field and vice versa.
    let diags = check(
        r#"Thing <- R6::R6Class(
  "Thing",
  portable = FALSE,
  public = list(
    show = function() {
      cat(secret, computed_size)
    }
  ),
  private = list(
    secret = "s",
    peek = function() {
      show()
    }
  ),
  active = list(
    computed_size = function() {
      nchar(secret)
    }
  )
)
"#,
    );
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "public, private and active members should all be bound, got {diags:?}"
    );
}

#[test]
fn r6_non_portable_field_type_comes_from_literal_initialiser() {
    // `.dir = character(0)` declares the field's mode, so a comparison
    // against a number is still caught inside the method body.
    let diags = check(
        r#"Thing <- R6Class(
  "Thing",
  portable = FALSE,
  public = list(
    .dir = character(0),
    bad = function() {
      .dir < 42
    }
  )
)
"#,
    );
    assert!(
        diags.iter().any(|d| d.code == "RY033"),
        "field type should come from the declared initialiser, got {diags:?}"
    );
}

#[test]
fn r6_non_portable_placeholder_field_is_untyped_once_reassigned() {
    // shiny's convention: the declared value names the class the field will
    // hold rather than storing a string, and `initialize()` overwrites it.
    // Taking the declaration at face value would make every method call on
    // the field a `$`-on-atomic error.
    let diags = check(
        r#"Logger <- R6Class(
  "Logger",
  portable = FALSE,
  public = list(
    msg = "<MessageLogger>",
    initialize = function(logger) {
      self$msg <- logger
    },
    emit = function() {
      msg$log("x")
    }
  )
)
"#,
    );
    assert!(
        diags.is_empty(),
        "a reassigned placeholder field carries no type: {diags:?}"
    );
}

#[test]
fn r6_non_portable_superassigned_field_is_untyped() {
    // `.dir <<- dir` replaces the declared `character(0)` with whatever the
    // caller passed, so the declaration no longer describes the field.
    let diags = check(
        r#"Thing <- R6Class(
  "Thing",
  portable = FALSE,
  public = list(
    .dir = character(0),
    initialize = function(dir) {
      .dir <<- dir
    },
    compare = function() {
      .dir < 42
    }
  )
)
"#,
    );
    assert!(
        diags.iter().all(|d| d.code != "RY033"),
        "a superassigned field must not keep its declared mode, got {diags:?}"
    );
}

/// `r6_rebound_members` must handle replacement-function assignment targets
/// (`class(x) <- v`) inside a non-portable R6 class body. The target is an
/// `Expr::Call`, not an `Expr::Ident` or `Expr::Index`, and the unhandled
/// catch-all arm silently dropped it — the field kept its declared type even
/// though the replacement overwrites it.
#[test]
fn r6_non_portable_replacement_function_assignment_rebinds_field() {
    let diags = check(
        r#"Thing <- R6Class(
  "Thing",
  portable = FALSE,
  public = list(
    kind = "default",
    upgrade = function() {
      class(kind) <- "upgraded"
    },
    show = function() {
      kind$render()
    }
  )
)
"#,
    );
    assert!(
        diags.is_empty(),
        "class(kind) <- v should rebind `kind` to unknown,          preventing RY033/RY061 on the later `$`: {diags:?}"
    );
}

#[test]
fn r6_non_portable_still_reports_undeclared_names() {
    // Injecting the member names must not blanket-suppress RY010 inside
    // the class body.
    let diags = check(
        r#"Thing <- R6Class(
  "Thing",
  portable = FALSE,
  public = list(
    .dir = character(0),
    bad = function() {
      file.path(.no_such_field_xyz, "x")
    }
  )
)
"#,
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains(".no_such_field_xyz")),
        "a name that is not a declared member is still unbound, got {diags:?}"
    );
}

/// R6 turns every `active` member into an active binding, so reading the
/// bare name yields the getter's *result*, not the function. Typing it
/// `function` made ordinary arithmetic on an active field an RY040 error.
#[test]
fn r6_non_portable_active_member_is_a_value_not_a_function() {
    let diags = check(
        r#"Counter <- R6::R6Class(
  "Counter",
  portable = FALSE,
  public = list(
    n = 1,
    use = function() total + n
  ),
  active = list(
    total = function() 2
  )
)
"#,
    );
    assert!(
        diags.is_empty(),
        "an active binding reads as its getter's result: {diags:?}"
    );
}

#[test]
fn r6_portable_default_leaves_bare_field_unbound() {
    // Negative control (recall guard). R6 defaults to `portable = TRUE`,
    // where method enclosures do not contain the members: a bare `.dir`
    // genuinely fails at runtime and must still be reported.
    let diags = check(
        r#"Thing <- R6Class(
  "Thing",
  public = list(
    .dir = character(0),
    fileBegin = function() {
      file.path(.dir, "x")
    }
  )
)
"#,
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains(".dir")),
        "portable (default) R6 must still report the bare field, got {diags:?}"
    );
}

#[test]
fn r6_explicit_portable_true_leaves_bare_field_unbound() {
    // Negative control (recall guard), explicit spelling.
    let diags = check(
        r#"Thing <- R6::R6Class(
  "Thing",
  portable = TRUE,
  public = list(
    .dir = character(0),
    fileBegin = function() {
      file.path(.dir, "x")
    }
  )
)
"#,
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains(".dir")),
        "explicit `portable = TRUE` must still report the bare field, got {diags:?}"
    );
}

#[test]
fn local_standalone_errors_idiom_is_clean() {
    let diags = check(include_str!("../../testdata/ok_local_standalone_errors.R"));
    assert!(
        diags.is_empty(),
        "local() fixture should be clean: {diags:?}"
    );
}

#[test]
fn namespace_assign_introduces_a_binding() {
    let diags = check(
        "assign(\"style\", function(x) x, envir = asNamespace(\"crayon\"))\nvalue <- style(\"x\")\n",
    );
    assert!(
        diags.is_empty(),
        "namespace assign should bind style: {diags:?}"
    );
}

#[test]
fn replacement_calls_keep_targets_bound_without_argument_diagnostics() {
    let diags = check(
        "x <- matrix(1:4, 2)\ndimnames(x) <- list(c(\"a\", \"b\"), c(\"c\", \"d\"))\nnames(x) <- c(\"a\", \"b\")\nattr(x, \"tag\") <- TRUE\nlevels(x) <- c(\"a\", \"b\")\nf <- function() NULL\nenvironment(f) <- globalenv()\ny <- x\nf()\n",
    );
    assert!(
        diags.is_empty(),
        "replacement calls should be opaque-safe: {diags:?}"
    );
}

#[test]
fn mode_replacements_discard_the_previous_binding_type() {
    for accessor in ["storage.mode", "mode"] {
        for source in [
            format!("x <- '2'; {accessor}(x) <- 'integer'; x + 1L"),
            format!("x <- list(2); {accessor}(x) <- 'integer'; x + 1L"),
            format!(
                "f <- function(mode = 'integer') {{ x <- '2'; {accessor}(x) <- mode; x }}; f() + 1L"
            ),
            format!(
                "`{accessor}<-` <- function(x, value) 2L; x <- 'old'; {accessor}(x) <- 'integer'; x + 1L"
            ),
        ] {
            let diagnostics = check(&source);
            assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        }
        let source = format!("x <- 2L; y <- ({accessor}(x) <- 'character'); y + 1L");
        let (diagnostics, scope) = check_with_scope(&source);
        assert_eq!(scope.get("x").unwrap().mode, Mode::Opaque);
        assert_eq!(scope.get("y").unwrap().mode, Mode::Character);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY040")
        );
        let source = format!(
            "x <- 2L; marker <- 1L; {accessor}(x) <- {{ marker <- 'evaluated'; 'character' }}"
        );
        let (_, scope) = check_with_scope(&source);
        assert_eq!(scope.get("marker").unwrap().mode, Mode::Character);
    }
    let diagnostics = check("x <- '2'; storage.mode(x); x + 1L");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "RY040")
    );
}

#[test]
fn purrr_map_walks_callback_and_infers_list() {
    // purrr::map(.x, .f) is modeled like lapply -- the
    // callback body is walked (RY010 fires on the unbound `bug`)
    // and the result is a list.
    let diags = check(
        "library(purrr)\n\
             xs <- map(1:3, function(x) bug + x)\n",
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bug")),
        "purrr map should walk the callback and flag `bug`, got {:?}",
        diags
    );
}

#[test]
fn purrr_map_dbl_infers_double_vector() {
    // map_dbl returns a double vector; using it in character
    // arithmetic fires RY040 (proving the typed-mode result).
    let diags = check(
        "library(purrr)\n\
             v <- map_dbl(1:3, function(x) x + 0.5)\n\
             bad <- v + \"x\"\n",
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "map_dbl result used with character should fire RY040, got {:?}",
        diags
    );
}

#[test]
fn purrr_map_dbl_type_mismatch_fires_ry080() {
    // A character result cannot be coerced into a typed double map.
    let diags = check(
        "library(purrr)\n\
             xs <- map_dbl(1:3, function(x) paste(\"n\", x))\n",
    );
    assert!(
        diags.iter().any(|d| {
            d.code == "RY080"
                && d.message
                    == "`map_dbl` requires a scalar `double` callback result, but the callback returns `character<len=1>`; R rejects this result"
        }),
        "map_dbl with character callback should fire RY080, got {:?}",
        diags
    );
}

#[test]
fn purrr_typed_maps_accept_a_logical_na_result() {
    // #352: purrr widens a logical `NA` callback result to the target's
    // `NA`. Other logical results are still rejected.
    for source in [
        "library(purrr)\nmap_chr(NA, identity)\n",
        "library(purrr)\nx <- map_chr(list(1, 2), function(v) NA)\n",
        "library(purrr)\nx <- map_int(list(1, 2), function(v) NA)\n",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY080"),
            "{source}: {diags:?}"
        );
    }
    for source in [
        "library(purrr)\nx <- map_chr(list(1, 2), function(v) TRUE)\n",
        "library(purrr)\nx <- map_chr(list(1, 2), function(v) c(NA, NA))\n",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().any(|d| d.code == "RY080"),
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn purrr_in_parallel_is_transparent() {
    // in_parallel(.f) is type-transparent. map(sims,
    // in_parallel(f)) must walk `f`'s body identically to
    // map(sims, f) -- here the unbound `bug` must fire RY010.
    let diags = check(
        "library(purrr)\n\
             sims <- list(1, 2)\n\
             out <- map(sims, in_parallel(function(s) bug + s[[1]]))\n",
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "RY010" && d.message.contains("bug")),
        "in_parallel-wrapped callback should still be walked, got {:?}",
        diags
    );
}

#[test]
fn purrr_not_loaded_does_not_treat_map_as_higher_order() {
    // Without library(purrr), a bare `map` must NOT be treated as
    // purrr's map (it is an unbound name -> RY010 on `map` itself,
    // or opaque). Either way, no purrr higher-order modeling.
    let diags = check("xs <- map(1:3, function(x) x)\n");
    // `map` is unbound (not in base typeshed); it resolves opaque
    // and the callback is NOT walked. No RY010 on a callback-local
    // name confirms the callback was not entered.
    assert!(
        diags
            .iter()
            .all(|d| d.code != "RY010" || !d.message.contains("map")),
        "ungated map should not get purrr treatment: {:?}",
        diags
    );
}

#[test]
fn reduce_accumulator_is_not_an_input_element() {
    for code in [
        "Reduce(function(keep, cmp) keep | startsWith('cc main.c', cmp), c('cc', 'c++'), FALSE)",
        "Reduce(x = c('cc', 'c++'), init = FALSE, f = function(keep, cmp) keep | startsWith('cc main.c', cmp))",
        "Reduce(function(cmp, keep) keep | startsWith('cc main.c', cmp), c('cc', 'c++'), FALSE, right = TRUE)",
        "Reduce(function(a, b) { if (is.character(a)) 1L else a + 1L }, c('a', 'b', 'c'))",
    ] {
        let diagnostics = check(code);
        assert!(
            !diagnostics
                .iter()
                .any(|d| matches!(d.code, "RY031" | "RY040")),
            "{code}: {diagnostics:?}"
        );
    }
}

#[test]
fn reduce_preserves_element_errors_when_direction_is_known() {
    for code in [
        "Reduce(function(a, b) b | TRUE, c('a', 'b'))",
        "Reduce(function(a, b) a | TRUE, c('a', 'b'), right = TRUE)",
        "Reduce(function(a, b) b | TRUE, c('a', 'b'), right = FALSE)",
        "Reduce(x = c('a', 'b'), f = function(a, b) a | TRUE, ri = TRUE)",
        "purrr::reduce(c('a', 'b'), function(a, b) b | TRUE)",
        "purrr::reduce(.f = function(a, b) a | TRUE, .x = c('a', 'b'), .dir = 'backward')",
    ] {
        let diagnostics = check(code);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY031"),
            "{code}: {diagnostics:?}"
        );
    }
}

#[test]
fn reduce_dynamic_controls_and_skipped_callbacks_stay_conservative() {
    for code in [
        "f <- function(flag) Reduce(function(a, b) a | b, c('a', 'b'), FALSE, right = flag)",
        "f <- function(...) Reduce(function(a, b) a | b, c('a', 'b'), ...)",
        "f <- function(direction) purrr::reduce(c('a', 'b'), function(a, b) a | b, .init = FALSE, .dir = direction)",
        "Reduce(function(a, b) b | TRUE, 'a')",
        "Reduce(function(a, b) b | TRUE, character(), FALSE)",
        "Reduce(function(a, b) b | TRUE, 'a', init = )",
        "purrr::reduce('a', function(a, b) b | TRUE)",
        "purrr::reduce(c('a', 'b'), function(a, b) a | TRUE, .init = FALSE)",
        "purrr::reduce(c('a', 'b'), function(a, b) b | TRUE, .init = FALSE, .dir = 'backward')",
    ] {
        let diagnostics = check(code);
        assert!(
            !diagnostics.iter().any(|d| d.code == "RY031"),
            "{code}: {diagnostics:?}"
        );
    }
}

#[test]
fn reduce_result_does_not_borrow_input_or_first_callback_type() {
    for code in [
        "v <- Reduce(function(a, b) TRUE, c('a', 'b')); v | FALSE",
        "v <- Reduce(function(a, b) 'changed', 1:3, FALSE); nchar(v)",
        "v <- Reduce(function(a, b) TRUE, character(), list(1L)); v[[1L]]",
        "v <- Reduce(function(a, b) TRUE, c('a', 'b'), accumulate = TRUE)",
        "v <- purrr::reduce('a', function(a, b) TRUE)",
    ] {
        let (diagnostics, scope) = check_with_scope(code);
        assert_eq!(scope.get("v").unwrap().mode, Mode::Opaque, "{code}");
        assert!(
            !diagnostics
                .iter()
                .any(|d| matches!(d.code, "RY031" | "RY040")),
            "{code}: {diagnostics:?}"
        );
    }
}

#[test]
fn filter_result_does_not_assume_input_mode() {
    let diagnostics = check(
        "`[.filter_result` <- function(x, i, ...) 1:3\n\
         x <- structure('a', class = 'filter_result')\n\
         result <- Filter(function(x) TRUE, x)\n\
         result + 1L\n",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn typeshed_fn_as_value_not_unbound() {
    // Passing a precisely modeled function as a callback remains valid;
    // the shadowed-symbol boost targets ambient-only resolution.
    let diags = check("v <- sapply(c(1.0, 2.0), sqrt)\n");
    assert!(diags.iter().all(|d| d.code != "RY010"), "got {diags:?}");
}

#[test]
fn user_fn_as_value_not_unbound() {
    // Passing a user-defined function name as a bare identifier must
    // NOT trigger RY010.
    let diags = check(
        "dbl <- function(x = 1L) x * 2L\n\
             v <- sapply(1:3, dbl)\n",
    );
    assert!(
        diags.iter().all(|d| d.code != "RY010"),
        "user fn name used as value should not be RY010, got {:?}",
        diags
    );
}

#[test]
fn typed_multi_input_maps_preserve_atomic_modes_without_claiming_a_length() {
    for (suffix, value, mode) in [
        ("chr", "\"x\"", Mode::Character),
        ("dbl", "1.0", Mode::Double),
        ("int", "1L", Mode::Integer),
        ("lgl", "TRUE", Mode::Logical),
    ] {
        for (prefix, inputs) in [("map2", "1L, 1:3"), ("pmap", "list(1L, 1:3)")] {
            for qualifier in ["", "purrr::"] {
                let source = format!(
                    "library(purrr)\nresult <- {qualifier}{prefix}_{suffix}({inputs}, function(...) {value})\n"
                );
                let (_, scope) = check_with_scope(&source);
                let result = scope.get("result").unwrap();
                assert_eq!(result.mode, mode, "{source}");
                assert_eq!(result.length, Length::Unknown, "{source}");
            }
        }
    }
    let (_, scope) = check_with_scope("position <- Position(is.na, c(1, 2, 3))\n");
    assert_eq!(scope.get("position").unwrap().mode, Mode::Opaque);
    assert_eq!(scope.get("position").unwrap().length, Length::Unknown);
}

#[test]
fn expand_grid_dropped_columns_do_not_inherit_list_storage() {
    let (diagnostics, _) =
        check_with_scope("p23 <- expand.grid(0:2, 0:2)\nvalue <- 2^p23[, 1] * 3^p23[, 2]\n");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let (diagnostics, _) = check_with_scope("x <- list(1L)\nx + 1L\n");
    assert!(diagnostics.iter().any(|d| d.code == "RY040"));
}

#[test]
fn custom_mode_setters_cannot_preserve_unproven_list_origin() {
    for setter in ["mode", "storage.mode"] {
        for result in ["1L", "x"] {
            let source = format!(
                "`{setter}<-` <- function(x, value) {result}\nx <- list(1L)\n{setter}(x) <- 'integer'\nidentical(x[1L], 1L)\n"
            );
            let (diagnostics, scope) = check_with_scope(&source);
            assert_eq!(scope.get("x").unwrap().mode, Mode::Opaque);
            assert!(!scope.has_list_origin("x"));
            assert!(
                diagnostics.iter().all(|d| d.code != "RY101"),
                "{source}: {diagnostics:?}"
            );
        }
    }
}
