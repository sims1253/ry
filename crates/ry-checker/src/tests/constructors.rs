use super::*;

#[test]
fn vector_sizes_use_values_and_r_argument_matching() {
    for (name, mode) in [
        ("integer", Mode::Integer),
        ("numeric", Mode::Double),
        ("double", Mode::Double),
        ("logical", Mode::Logical),
        ("character", Mode::Character),
        ("raw", Mode::Raw),
    ] {
        for (argument, length) in [
            ("", Length::Zero),
            ("0", Length::Zero),
            ("1", Length::One),
            ("10", Length::Known(10)),
            ("len = 3", Length::Known(3)),
            ("length = 2.9", Length::Known(2)),
            ("-0.2", Length::Zero),
            ("-2", Length::Unknown),
            ("NA_real_", Length::Unknown),
            ("Inf", Length::Unknown),
            ("size", Length::Unknown),
        ] {
            for callee in [name.to_string(), format!("base::{name}")] {
                let (_, scope) =
                    check_with_scope(&format!("size <- readLines()\nx <- {callee}({argument})"));
                assert_eq!(
                    scope.get("x"),
                    Some(&RType::new(mode, length)),
                    "{callee}({argument})"
                );
            }
        }
    }
    for (arguments, mode, length) in [
        ("", Mode::Logical, Length::Zero),
        ("length = 3", Mode::Logical, Length::Known(3)),
        ("length = 2, 'integer'", Mode::Integer, Length::Known(2)),
        ("len = 2, mo = 'double'", Mode::Double, Length::Known(2)),
    ] {
        let (diags, scope) = check_with_scope(&format!("x <- vector({arguments})"));
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(scope.get("x"), Some(&RType::new(mode, length)));
    }
}

#[test]
fn local_constructors_override_base_metadata() {
    let (diags, scope) = check_with_scope("numeric <- function(length) 'local'\nx <- numeric(10)");
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(
        scope.get("x"),
        Some(&RType::scalar(Mode::Character).with_string_literal("local"))
    );
}

#[test]
fn lengths_overlap_respects_lattice_order_for_assertions() {
    // Nonempty (e.g. after `length(x) > 0` or `unique(...)`) overlaps `One`:
    // standalone rlang scalar assertions must neither emit RY092 nor mark
    // following code unreachable (#923).
    let src = "check_string <- function(x, arg = NULL, call = NULL) invisible(NULL)\n\
               f <- function(x) {\n\
                 if (is.character(x) && length(x) > 0L) {\n\
                   check_string(x)\n\
                   y <- 1 + 'a'\n\
                 }\n\
               }\n";
    let stub = r#"{
        "schema_version": "2",
        "package": "rlang",
        "version": "0.0.1",
        "functions": {
            "check_string": {
                "params": ["x", "arg", "call"],
                "return": {"mode": "null", "length": "0"},
                "assertion": {
                    "subject_param": "x",
                    "target": {"mode": "character", "length": "1"},
                    "provenance": {"kind": "standalone_types_check", "fingerprint_params": ["arg", "call"]}
                }
            }
        }
    }"#;
    let (diags, _) = check_with_stubs(
        "f <- function(x) {\n\
           if (is.character(x) && length(x) > 0L) {\n\
             rlang::check_string(x)\n\
             y <- 1 + 'a'\n\
           }\n\
         }\n",
        &[("rlang.json", stub)],
    );
    assert!(
        !diags.iter().any(|d| d.code == "RY092"),
        "Nonempty must overlap One: {diags:?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "RY040"),
        "code after check_string(nonempty) must remain reachable: {diags:?}"
    );

    // Control: proven length >= 2 still does NOT overlap One (RY092 stays).
    let (bad_diags, _) = check_with_stubs(
        "f <- function(x) {\n\
           if (is.character(x) && length(x) > 1L) {\n\
             rlang::check_string(x)\n\
           }\n\
         }\n",
        &[("rlang.json", stub)],
    );
    assert!(
        bad_diags.iter().any(|d| d.code == "RY092"),
        "AtLeast(2) must not overlap One: {bad_diags:?}"
    );
    let _ = src;
}

#[test]
fn longest_arg_length_preserves_zero_and_lower_bounds() {
    use crate::infer::longest_arg_length;

    let zero = RType::new(Mode::Integer, Length::Zero);
    let one = RType::new(Mode::Integer, Length::One);
    let three = RType::new(Mode::Integer, Length::Known(3));
    let nonempty = RType::new(Mode::Integer, Length::Nonempty);
    let unknown = RType::new(Mode::Integer, Length::Unknown);

    assert_eq!(
        longest_arg_length(std::slice::from_ref(&zero)),
        Length::Zero
    );
    assert_eq!(
        longest_arg_length(&[zero.clone(), three.clone()]),
        Length::Known(3)
    );
    assert_eq!(
        longest_arg_length(&[three.clone(), unknown.clone()]),
        Length::AtLeast(3)
    );
    assert_eq!(
        longest_arg_length(&[three.clone(), nonempty.clone()]),
        Length::AtLeast(3)
    );
    assert_eq!(
        longest_arg_length(&[one.clone(), unknown.clone()]),
        Length::Nonempty
    );
    assert_eq!(longest_arg_length(&[zero, unknown]), Length::Unknown);

    let (diags, scope) = check_with_scope("df <- data.frame(a = integer(0))\nx <- df$a\n");
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("x").unwrap().length, Length::Zero);
}

#[test]
fn transpose_data_frame_returns_unclassed_matrix_not_data_frame() {
    let (diags, scope) = check_with_scope(
        "df <- data.frame(a = 1, b = 2L)\n\
         m <- t(df)\n\
         ok <- m + 1\n",
    );
    assert!(
        diags.is_empty(),
        "t(df) + 1 must not trigger RY040: {diags:?}"
    );
    let m = scope.get("m").unwrap();
    assert_eq!(m.mode, Mode::Double);
    assert!(m.class.is_classless());
    assert!(m.columns.is_none());

    // `$` on t(df) must report RY061 (atomic vector).
    let dollar_diags = check("df <- data.frame(a = 1)\nt(df)$a\n");
    assert!(
        dollar_diags.iter().any(|d| d.code == "RY061"),
        "t(df)$a must report RY061: {dollar_diags:?}"
    );
}

#[test]
fn data_frame_named_atomic_and_incomplete_schema_lengths() {
    // 1-arg named atomic vector creates a 1-column data frame, not 2 columns (#923).
    let (diags, scope) = check_with_scope("df <- data.frame(c(a = 1, b = 2))\n");
    assert!(diags.is_empty(), "{diags:?}");
    let df = scope.get("df").unwrap();
    assert_eq!(df.length, Length::Known(1));
    assert!(
        df.columns
            .as_ref()
            .is_none_or(|cols| cols.get("a").is_none()),
        "named atomic vector must not become columns a/b: {df:?}"
    );

    // Incomplete schema passed to data.frame()/as.data.frame() keeps lower bound,
    // not an exact column count.
    let (diags2, scope2) = check_with_scope(
        "f <- function(extra) {\n\
           l <- list(a = 1)\n\
           l[[extra]] <- 2\n\
           d1 <- data.frame(l)\n\
           d2 <- as.data.frame(l)\n\
           list(d1, d2)\n\
         }\n\
         l <- list(a = 1)\n\
         k <- readLines()\n\
         l[[k]] <- 2\n\
         d1 <- data.frame(l)\n\
         d2 <- as.data.frame(l)\n",
    );
    assert!(diags2.is_empty(), "{diags2:?}");
    assert_ne!(scope2.get("d1").unwrap().length, Length::Known(1));
    assert_ne!(scope2.get("d2").unwrap().length, Length::Known(1));
}

#[test]
fn constructor_and_trycatch_provenance_and_user_stub_override_precedence() {
    // Qualified external package `otherpkg::t(x)` / `otherpkg::list(x)` must
    // not be hijacked as base constructors (#924).
    let other_stub = r#"{
        "schema_version": "2",
        "package": "otherpkg",
        "version": "0.0.1",
        "functions": {
            "t": {"params": ["x"], "return": {"mode": "character", "length": "1"}},
            "list": {"params": ["..."], "return": {"mode": "integer", "length": "1"}}
        }
    }"#;
    let (diags, scope) = check_with_stubs(
        "a <- otherpkg::t(1L)\nb <- otherpkg::list('x', 'y')\n",
        &[("otherpkg.json", other_stub)],
    );
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("a").unwrap().mode, Mode::Character);
    assert_eq!(scope.get("b").unwrap().mode, Mode::Integer);

    // S3 method `t.foo` must win over base `t` (#924).
    let (diags_s3, scope_s3) = check_with_scope(
        "t.foo <- function(x) 'transposed'\n\
         x <- structure(1L, class = 'foo')\n\
         y <- t(x)\n",
    );
    assert!(diags_s3.is_empty(), "{diags_s3:?}");
    assert_eq!(scope_s3.get("y").unwrap().mode, Mode::Character);

    // Project-level `t <- function(...)` must win over base `t` (#924).
    let (diags_fn, scope_fn) = check_with_scope("t <- function(x) 'helper'\ny <- t(1L)\n");
    assert!(diags_fn.is_empty(), "{diags_fn:?}");
    assert_eq!(scope_fn.get("y").unwrap().mode, Mode::Character);

    // `base::tryCatch` infers the join, while shadowed `tryCatch` uses the user fn (#924).
    let (diags_tc, scope_tc) =
        check_with_scope("x <- base::tryCatch(1L, error = function(e) 2L)\n");
    assert!(diags_tc.is_empty(), "{diags_tc:?}");
    assert_eq!(scope_tc.get("x").unwrap().mode, Mode::Integer);

    let (diags_tc_shadow, scope_tc_shadow) = check_with_scope(
        "tryCatch <- function(expr, ...) 'shadowed'\n\
         x <- tryCatch(1L, error = function(e) 2L)\n",
    );
    assert!(diags_tc_shadow.is_empty(), "{diags_tc_shadow:?}");
    assert_eq!(scope_tc_shadow.get("x").unwrap().mode, Mode::Character);

    // User stub for a standard package (`stats`) wins over embedded base DB
    // on qualified calls (`stats::median`) (#924).
    let stats_stub = r#"{
        "schema_version": "2",
        "package": "stats",
        "version": "0.0.1",
        "functions": {
            "median": {"params": ["x"], "return": {"mode": "character", "length": "1"}}
        }
    }"#;
    let (diags_stats, scope_stats) =
        check_with_stubs("x <- stats::median(1:3)\n", &[("stats.json", stats_stub)]);
    assert!(diags_stats.is_empty(), "{diags_stats:?}");
    assert_eq!(scope_stats.get("x").unwrap().mode, Mode::Character);

    // Non-generic constructors (`list`, `data.frame`) must NOT dispatch to
    // user functions named `list.<class>` (#924).
    let (diags_list_s3, scope_list_s3) = check_with_scope(
        "list.foo <- function(x) 'wrong'\n\
         x <- structure(1L, class = 'foo')\n\
         y <- list(x)\n",
    );
    assert!(diags_list_s3.is_empty(), "{diags_list_s3:?}");
    assert_eq!(scope_list_s3.get("y").unwrap().mode, Mode::List);

    // Shadowing `::` disables qualified base constructor fast paths (#924).
    let (diags_ns_shadow, scope_ns_shadow) = check_with_scope(
        "`::` <- function(pkg, name) function(...) 'text'\n\
         x <- base::c(1L)\n",
    );
    assert!(diags_ns_shadow.is_empty(), "{diags_ns_shadow:?}");
    assert_ne!(scope_ns_shadow.get("x").unwrap().mode, Mode::Integer);

    // Wrapper `data.frame(..., stringsAsFactors = FALSE)` forwarding `...`
    // to `base::data.frame` must produce an open data frame, never a closed
    // schema with a literal `"..."` column (usethis regression).
    let diags_df_dots = check(
        "data.frame <- function(..., stringsAsFactors = FALSE) {\n\
           base::data.frame(..., stringsAsFactors = stringsAsFactors)\n\
         }\n\
         pick_tag <- function(nm) {\n\
           dat <- data.frame(nm = nm, stringsAsFactors = FALSE)\n\
           dat$nm[1]\n\
         }\n",
    );
    assert!(
        diags_df_dots.is_empty(),
        "data.frame(...) wrapper must not trigger RY060: {diags_df_dots:?}"
    );

    // `dplyr::left_join` changes row counts relative to both inputs: column
    // lengths from a multi-row lookup table must not leak onto the joined
    // output and trigger RY001 (gt regression).
    let diags_join = check(
        "twip_factors <- c(a = 1, b = 2, c = 3, d = 4, e = 5, f = 6)\n\
         twip_factors_df <- data.frame(unit = names(twip_factors), conv = unname(twip_factors))\n\
         abs_len <- function(lengths_df) {\n\
           res <- dplyr::left_join(lengths_df, twip_factors_df, by = c('unit' = 'unit'))\n\
           dplyr::select(res, 'unit')\n\
         }\n\
         f <- function(df) {\n\
           out <- abs_len(df)\n\
           if (out$unit == '%') 1L else 2L\n\
         }\n",
    );
    assert!(
        diags_join.is_empty(),
        "left_join must not propagate lookup table row count onto joined columns: {diags_join:?}"
    );
}

#[test]
fn data_frame_mangling_expansion_metadata_and_union_columns() {
    // Default check.names = TRUE mangles invalid names via make.names(..., unique = TRUE).
    let (diags, scope) = check_with_scope(
        "d <- data.frame(\"a b\" = 1L, \"if\" = 2L, \"1a\" = 3L, \"a-b\" = 4L, a.b = 5L, \"-sales\" = 6L)\n\
         v1 <- d$a.b\n\
         v2 <- d$a.b.1\n\
         v3 <- d$a.b.2\n\
         v4 <- d$if.\n\
         v5 <- d$X1a\n\
         v6 <- d$X.sales\n",
    );
    assert!(diags.is_empty(), "{diags:?}");
    let schema = scope.get("d").unwrap().columns.as_ref().unwrap();
    assert_eq!(
        schema.names(),
        vec!["a.b.1", "if.", "X1a", "a.b.2", "a.b", "X.sales"]
    );
    assert_eq!(scope.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope.get("v6").unwrap().mode, Mode::Integer);

    // Non-ASCII names under default check.names = TRUE depend on runtime locale,
    // so schema stays unknown rather than emitting false-positive RY060.
    let diags_non_ascii = check(
        "d1 <- data.frame(\"a\u{00b2}\" = 1L)\n\
         d1[[\"a.\"]]\n\
         d2 <- data.frame(\"a\u{0660}\" = 1L)\n\
         d2[[\"a\u{0660}\"]]\n",
    );
    assert!(diags_non_ascii.is_empty(), "{diags_non_ascii:?}");

    // Unmangled access triggers RY060 when check.names = TRUE.
    let miss = check("d <- data.frame(\"a b\" = 1L)\nd$\"a b\"\n");
    assert!(
        miss.iter().any(|d| d.code == "RY060"),
        "expected RY060 for unmangled name under default check.names: {miss:?}"
    );

    // Backticked `check.names` = FALSE is a metadata argument, not a column,
    // and preserves unmangled names.
    let (diags_bt, scope_bt) = check_with_scope(
        "d <- data.frame(\"a b\" = 1L, `check.names` = FALSE)\n\
         v <- d$\"a b\"\n",
    );
    assert!(diags_bt.is_empty(), "{diags_bt:?}");
    assert_eq!(
        scope_bt.get("d").unwrap().columns.as_ref().unwrap().names(),
        vec!["a b"]
    );
    assert_eq!(scope_bt.get("v").unwrap().mode, Mode::Integer);
    let bt_miss = check("d <- data.frame(\"a b\" = 1L, `check.names` = FALSE)\nd$check.names\n");
    assert!(
        bt_miss.iter().any(|d| d.code == "RY060"),
        "backticked check.names must not become a column: {bt_miss:?}"
    );

    // Dynamic check.names with a name that would mangle leaves schema unknown
    // rather than risking a false-positive RY060.
    let (diags_dyn, scope_dyn) = check_with_scope(
        "f <- function(flag) {\n\
           d <- data.frame(\"a b\" = 1L, check.names = flag)\n\
           list(d$a.b, d$\"a b\")\n\
         }\n",
    );
    assert!(diags_dyn.is_empty(), "{diags_dyn:?}");
    let _ = scope_dyn;

    // Single-arg list fast path also mangles names by default.
    let (diags_list, scope_list) = check_with_scope(
        "d <- data.frame(list(\"a b\" = 1L))\n\
         v <- d$a.b\n",
    );
    assert!(diags_list.is_empty(), "{diags_list:?}");
    assert_eq!(scope_list.get("v").unwrap().mode, Mode::Integer);

    // Named data.frame / list arguments expand rather than becoming one column.
    let (diags_iris, scope_iris) = check_with_scope(
        "d <- data.frame(a = iris)\n\
         v <- d$a.Sepal.Length\n\
         d1 <- data.frame(a = data.frame(x = 1L))\n\
         v1 <- d1$x\n\
         d2 <- data.frame(a = list(x = 1L, y = 2L))\n\
         v2 <- d2$a.y\n",
    );
    assert!(diags_iris.is_empty(), "{diags_iris:?}");
    assert_eq!(scope_iris.get("d").unwrap().length, Length::Known(5));
    let iris_cols: std::collections::BTreeSet<&str> = scope_iris
        .get("d")
        .unwrap()
        .columns
        .as_ref()
        .unwrap()
        .names()
        .into_iter()
        .collect();
    assert_eq!(
        iris_cols,
        std::collections::BTreeSet::from([
            "a.Sepal.Length",
            "a.Sepal.Width",
            "a.Petal.Length",
            "a.Petal.Width",
            "a.Species",
        ])
    );
    assert_eq!(scope_iris.get("v").unwrap().mode, Mode::Double);
    assert_eq!(scope_iris.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope_iris.get("v2").unwrap().mode, Mode::Integer);
    let iris_miss = check("d <- data.frame(a = iris)\nd$a\n");
    assert!(
        iris_miss.iter().any(|d| d.code == "RY060"),
        "data.frame(a = iris) must not expose a single column `a`: {iris_miss:?}"
    );

    // Nested plain list expansion stays unknown (both named and unnamed single-arg)
    // rather than rejecting expanded columns, while atomic-union elements still expand.
    let diags_nested = check(
        "d1 <- data.frame(a = list(x = list(y = 1L), z = 2L))\n\
         d1$a.y\n\
         d2 <- data.frame(list(x = list(y = 1L), \"z a\" = 2L))\n\
         d2$y\n",
    );
    assert!(diags_nested.is_empty(), "{diags_nested:?}");
    let (diags_list_u, scope_list_u) = check_with_scope(
        "cond <- sample(c(TRUE, FALSE), 1L)\n\
         x <- if (cond) 1L else \"s\"\n\
         d <- data.frame(a = list(x = x, y = 1:3))\n\
         col <- d$a.x\n",
    );
    assert!(diags_list_u.is_empty(), "{diags_list_u:?}");
    assert_eq!(scope_list_u.get("col").unwrap().mode, Mode::Union);
    assert_eq!(scope_list_u.get("col").unwrap().length, Length::Known(3));

    // Forwarded `...` can steal mangled names or supply `row.names = "x"`, so
    // `data.frame(..., ...)` drops column facts.
    let (diags_dots, scope_dots) = check_with_scope(
        "f <- function(...) data.frame(\"a b\" = 1L, ...)$a.b\n\
         out1 <- f(a.b = \"s\")\n\
         g <- function(...) data.frame(x = 1:2, y = 3:4, ...)$x\n\
         out2 <- g(row.names = \"x\")\n",
    );
    assert!(diags_dots.is_empty(), "{diags_dots:?}");
    assert_eq!(scope_dots.get("out1").unwrap().mode, Mode::Opaque);
    assert_eq!(scope_dots.get("out2").unwrap().mode, Mode::Opaque);

    // Literal-quoted attribute tags in `structure()` are not double-unquoted.
    let (diags_struct, scope_struct) =
        check_with_scope("s <- structure(1L, '\"class\"' = \"factor\")\n");
    assert!(diags_struct.is_empty(), "{diags_struct:?}");
    assert!(scope_struct.get("s").unwrap().class.is_classless());

    // Union-typed columns keep valid non-empty union members with coerced length.
    let (diags_union, scope_u_top) = check_with_scope(
        "cond <- sample(c(TRUE, FALSE), 1L)\n\
         x <- if (cond) 1L else \"s\"\n\
         d <- data.frame(a = x, b = 1:3)\n\
         col <- d$a\n",
    );
    assert!(diags_union.is_empty(), "{diags_union:?}");
    let col = scope_u_top.get("col").unwrap();
    assert_eq!(col.mode, Mode::Union);
    let members = col
        .members
        .as_ref()
        .expect("Mode::Union column must preserve non-empty members");
    assert_eq!(members.len(), 2);
    assert!(members.iter().all(|m| m.length == Length::Known(3)));

    // Escaped and raw-string `$` and argument tags match `[[` decoded names.
    let (diags_esc, scope_esc) = check_with_scope(
        "d <- data.frame(\"a\\nb\" = 1L, r\"(c\\nd)\" = \"x\", check.names = FALSE)\n\
         v1 <- d$\"a\\nb\"\n\
         v2 <- d[[\"a\\nb\"]]\n\
         v3 <- d$r\"(c\\nd)\"\n\
         v4 <- d[[r\"(c\\nd)\"]]\n",
    );
    assert!(diags_esc.is_empty(), "{diags_esc:?}");
    assert_eq!(scope_esc.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope_esc.get("v2").unwrap().mode, Mode::Integer);
    assert_eq!(scope_esc.get("v3").unwrap().mode, Mode::Character);
    assert_eq!(scope_esc.get("v4").unwrap().mode, Mode::Character);
}

#[test]
fn data_frame_and_decoded_tag_review_regressions() {
    // 1. Escaped source-spelled formals match decoded argument tags, while
    // literal-quoted tags still do not match.
    let diags_escaped_formal = check("f <- function(`\\x61`) 1L\nf(`\\x61` = 2L)\nf(a = 3L)\n");
    assert!(
        !diags_escaped_formal
            .iter()
            .any(|d| matches!(d.code, "RY090" | "RY091")),
        "escaped formal should match decoded tag: {diags_escaped_formal:?}"
    );
    let diags_lit_quote = check("f <- function(`\\x61`) 1L\nf('\"a\"' = 2L)\n");
    assert!(
        diags_lit_quote.iter().any(|d| d.code == "RY090"),
        "literal-quoted tag must not match escaped formal: {diags_lit_quote:?}"
    );

    // 2. Single-arg `data.frame(list(...))` fast path recycles column lengths.
    let (diags_recycle, scope_recycle) = check_with_scope(
        "d <- data.frame(list(\"a b\" = 1L, b = c(2L, 3L)))\n\
         col <- d$a.b\n",
    );
    assert!(diags_recycle.is_empty(), "{diags_recycle:?}");
    assert_eq!(scope_recycle.get("col").unwrap().mode, Mode::Integer);
    assert_eq!(scope_recycle.get("col").unwrap().length, Length::Known(2));

    // 3. Scalar `row.names` removes the selected column (or falls back when
    // dynamic), while full-length `row.names` keeps all columns.
    let (diags_rn, scope_rn) = check_with_scope(
        "d1 <- data.frame(a = data.frame(id = c(\"r1\", \"r2\"), x = c(1L, 2L)), row.names = \"a.id\")\n\
         v1 <- d1$a.x\n\
         d2 <- data.frame(id = c(\"r1\", \"r2\"), x = c(1L, 2L), row.names = 1L)\n\
         v2 <- d2$x\n\
         d3 <- data.frame(id = c(\"r1\", \"r2\"), x = c(1L, 2L), row.names = c(\"r1\", \"r2\"))\n\
         v3 <- d3$id\n\
         rn <- sample(c(\"id\", \"x\"), 1L)\n\
         d4 <- data.frame(id = c(\"r1\", \"r2\"), x = c(1L, 2L), row.names = rn)\n\
         v4 <- d4$id\n",
    );
    assert!(diags_rn.is_empty(), "{diags_rn:?}");
    assert_eq!(scope_rn.get("d1").unwrap().length, Length::Known(1));
    assert_eq!(scope_rn.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope_rn.get("d2").unwrap().length, Length::Known(1));
    assert_eq!(scope_rn.get("v2").unwrap().mode, Mode::Integer);
    assert_eq!(scope_rn.get("d3").unwrap().length, Length::Known(2));
    assert_eq!(scope_rn.get("v3").unwrap().mode, Mode::Character);
    assert_eq!(scope_rn.get("d4").unwrap().length, Length::Unknown);
    assert_eq!(scope_rn.get("v4").unwrap().mode, Mode::Opaque);
    let diags_rn_removed = check(
        "d <- data.frame(a = data.frame(id = c(\"r1\", \"r2\"), x = c(1L, 2L)), row.names = \"a.id\")\n\
         d$a.id\n",
    );
    assert!(
        diags_rn_removed.iter().any(|d| d.code == "RY060"),
        "removed row.names column should report RY060: {diags_rn_removed:?}"
    );

    // 4. Numeric scalar literals in `check.names` match R's `as.logical`.
    let (diags_cn, scope_cn) = check_with_scope(
        "d0 <- data.frame(\"a b\" = 1L, check.names = 0L)\n\
         v0 <- d0$\"a b\"\n\
         d1 <- data.frame(\"a b\" = 1L, check.names = 1L)\n\
         v1 <- d1$a.b\n\
         d2 <- data.frame(\"a b\" = 1L, check.names = 0)\n\
         v2 <- d2$\"a b\"\n",
    );
    assert!(diags_cn.is_empty(), "{diags_cn:?}");
    assert_eq!(scope_cn.get("v0").unwrap().mode, Mode::Integer);
    assert_eq!(scope_cn.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope_cn.get("v2").unwrap().mode, Mode::Integer);

    // 5. Definite `NULL` named argument expands to zero columns while keeping
    // sibling columns; unions containing `NULL` stay conservative.
    let (diags_null, scope_null) = check_with_scope(
        "d1 <- data.frame(x = 1L, unused = NULL)\n\
         v1 <- d1$x\n\
         cond <- sample(c(TRUE, FALSE), 1L)\n\
         u <- if (cond) NULL else 2L\n\
         d2 <- data.frame(x = 1L, y = u)\n\
         v2 <- d2$x\n",
    );
    assert!(diags_null.is_empty(), "{diags_null:?}");
    assert_eq!(scope_null.get("d1").unwrap().length, Length::Known(1));
    assert_eq!(scope_null.get("v1").unwrap().mode, Mode::Integer);
    assert_eq!(scope_null.get("d2").unwrap().length, Length::Unknown);
    assert_eq!(scope_null.get("v2").unwrap().mode, Mode::Opaque);

    // 6. Classed atomic list elements are treated conservatively on list expansion.
    let (diags_classed, scope_classed) = check_with_scope(
        "d <- data.frame(list(a = structure(1L, class = \"foo\"), b = 2L))\n\
         v <- d$a.1\n",
    );
    assert!(diags_classed.is_empty(), "{diags_classed:?}");
    assert!(scope_classed.get("d").unwrap().columns.is_none());
    assert_eq!(scope_classed.get("v").unwrap().mode, Mode::Opaque);

    // 7. Decoded `Arg.name` is not double-stripped in NSE or `switch()`.
    let (diags_nse, scope_nse) = check_with_scope(
        "df <- data.frame(x = 1L, y = 2L)\n\
         m <- dplyr::mutate(df, '\"x\"' = \"s\")\n\
         mx <- m$x\n\
         mq <- m$'\"x\"'\n\
         r <- dplyr::rename(df, '\"x\"' = y)\n\
         rx <- r$x\n\
         rq <- r$'\"x\"'\n",
    );
    assert!(diags_nse.is_empty(), "{diags_nse:?}");
    assert_eq!(scope_nse.get("mx").unwrap().mode, Mode::Integer);
    assert_eq!(scope_nse.get("mq").unwrap().mode, Mode::Character);
    assert_eq!(scope_nse.get("rx").unwrap().mode, Mode::Integer);
    assert_eq!(scope_nse.get("rq").unwrap().mode, Mode::Integer);

    let (diags_sw, scope_sw) =
        check_with_scope("sw <- switch(\"a\", '\"a\"' = 1L, \"fallback\")\n");
    assert!(diags_sw.is_empty(), "{diags_sw:?}");
    assert_eq!(scope_sw.get("sw").unwrap().mode, Mode::Character);

    // 8. Decoded `$` member name is not double-stripped in R6 constructor lookup.
    let diags_r6_quoted = check(
        "Thing <- R6::R6Class(\"Thing\", public = list(initialize = function(x) x + 1L))\n\
         Thing$'\"new\"'()\n",
    );
    assert!(
        !diags_r6_quoted.iter().any(|d| d.code == "RY091"),
        "Thing$'\"new\"'() must not be treated as Thing$new(): {diags_r6_quoted:?}"
    );
    let diags_r6_plain = check(
        "Thing <- R6::R6Class(\"Thing\", public = list(initialize = function(x) x + 1L))\n\
         Thing$\"new\"()\n",
    );
    assert!(
        diags_r6_plain.iter().any(|d| d.code == "RY091"),
        "Thing$\"new\"() should still select Thing$new(): {diags_r6_plain:?}"
    );
}
