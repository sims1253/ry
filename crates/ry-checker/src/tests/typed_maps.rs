use super::*;

#[test]
fn simplify_false_keeps_sapply_and_mapply_results_as_lists() {
    for source in [
        "a <- sapply(1L, function(v) 1L, simplify = FALSE); a$field",
        "a <- sapply(simplify = FALSE, FUN = function(v) 1L, X = 1L); a$field",
        "b <- mapply(SIMPLIFY = FALSE, FUN = function(x) 1L, x = 1L); b$field",
        "b <- mapply(FUN = function(x) 1L, x = 1L, SIMPLIFY = FALSE); b$field",
        "c <- tapply(1L, 1L, function(v) 1L, simplify = FALSE); c$field",
        "wrapper <- function(...) sapply(1L, function(v) 1L, simplify = FALSE, ...); wrapper(USE.NAMES = FALSE)$field",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn unknown_simplify_controls_do_not_prove_atomic_results() {
    for source in [
        "control <- identity(FALSE); a <- sapply(1L, function(v) 1L, simplify = control); a$field",
        "control <- identity(FALSE); b <- mapply(FUN = function(x) 1L, x = 1L, SIMPLIFY = control); b$field",
        "library(dplyr); c <- sapply(1L, function(v) 1L, simplify = FALSE); c$field",
        "wrapper <- function(...) sapply(1L, function(v) 1L, ...); wrapper(simplify = FALSE)$field",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn non_base_simplify_signatures_keep_their_existing_contract() {
    let stub = r#"{
        "schema_version": "2",
        "package": "custom",
        "version": "test",
        "functions": {
            "sapply": {
                "params": [
                    {"name": "X", "required": true},
                    {"name": "FUN", "required": true},
                    {"name": "simplify", "default": true}
                ],
                "higher_order": {
                    "callback_param": "FUN",
                    "callback_position": 1,
                    "callback_args": ["element_of_arg0"],
                    "result": {"kind": "simplify", "length_arg": 0}
                },
                "return": {"mode": "opaque", "length": "unknown"}
            }
        }
    }"#;
    let base_stub = stub.replace("\"package\": \"custom\"", "\"package\": \"base\"");
    for (source, file, contents) in [
        (
            "a <- custom::sapply(1L, function(v) 1L, simplify = FALSE); a$field",
            "custom.json",
            stub,
        ),
        (
            "a <- sapply(1L, function(v) 1L, simplify = FALSE); a$field",
            "base.json",
            base_stub.as_str(),
        ),
    ] {
        let diagnostics = check_with_stubs(source, &[(file, contents)]).0;
        assert!(
            diagnostics.iter().any(|d| d.code == "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn unknown_higher_order_input_length_does_not_prove_simplification() {
    for source in [
        "x <- integer(1L - 1L); a <- sapply(x, function(v) 1L, USE.NAMES = FALSE); a$field",
        "x <- integer(1L - 1L); b <- mapply(function(v) 1L, x, USE.NAMES = FALSE); b$field",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn known_nonempty_scalar_simplification_still_reports_atomic_dollar() {
    for source in [
        "a <- sapply(1L, function(v) 1L, simplify = TRUE); a$field",
        "b <- mapply(FUN = function(x) 1L, x = 1L, SIMPLIFY = TRUE); b$field",
        "c <- tapply(1L, 1L, function(v) 1L, simplify = TRUE); c$field",
        "wrapper <- function(...) sapply(1L, function(v) 1L, simplify = TRUE, ...); wrapper(USE.NAMES = FALSE)$field",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn simplify_false_does_not_skip_callback_diagnostics() {
    for source in [
        "sapply(1L, function(v) v + 'bad', simplify = FALSE)",
        "mapply(function(x) x + 'bad', x = 1L, SIMPLIFY = FALSE)",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY040"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn regmatches_callbacks_do_not_assume_scalar_elements() {
    for source in [
        "x <- c('ab','z'); matches <- regmatches(x,regexec('(a)(b)',x)); Filter(function(z) length(z)>0L,matches)",
        "x <- c('aa','z'); matches <- regmatches(x,gregexpr('a',x)); lapply(matches,function(z) { if(length(z)==0L) return(z); toupper(z) })",
        "matches <- regmatches('ab',regexpr('a','ab'),invert=TRUE); lapply(matches,function(z) { if(length(z)==0L) return(z); z })",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY105"),
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn ordinary_character_callback_elements_still_have_scalar_length() {
    let diags = check("Filter(function(z) length(z)>0L,c('', 'ab'))");
    assert!(diags.iter().any(|d| d.code == "RY105"), "{diags:?}");
}

#[test]
fn nullable_callback_inputs_have_no_null_elements() {
    // Every iteration path reads elements through `RType::element`, and a
    // NULL input never reaches the callback or loop body.
    for source in [
        "f <- function(x) lapply(names(x), function(col) if (col == 'a') 1)",
        "f <- function(x) sapply(names(x), function(col) if (col == 'a') 1)",
        "f <- function(x) vapply(names(x), function(col) if (col == 'a') 1 else 0, numeric(1))",
        "f <- function(x, y) Map(function(a, b) if (a == b) 1, names(x), names(y))",
        "f <- function(x) mapply(function(a) if (a == 'a') 1, names(x))",
        "f <- function(x) Filter(function(col) if (col == 'a') TRUE else FALSE, names(x))",
        "f <- function(x) Reduce(function(acc, col) if (col == 'a') acc else acc + 1, names(x), 0)",
        "f <- function(x) purrr::map(names(x), function(col) if (col == 'a') 1)",
        "f <- function(x) lapply(colnames(x), function(col) if (col == 'a') 1)",
        "f <- function(x) for (col in names(x)) if (col == 'a') 1",
        "for (v in NULL) if (v) 1",
    ] {
        let diags = check(source);
        assert!(
            diags.iter().all(|d| d.code != "RY001"),
            "{source}: {diags:?}"
        );
    }

    let diags = check("f <- function(x) Filter(function(col) length(col) > 0L, names(x))");
    assert!(diags.iter().any(|d| d.code == "RY105"), "{diags:?}");
}

#[test]
fn indexed_sort_does_not_borrow_input_vector_shape() {
    for function in ["sort.int", "sort"] {
        let source = format!("x <- {function}(c(2,1),method='quick',index.return=TRUE); x$ix; x$x");
        let diags = check(&source);
        assert!(
            diags.iter().all(|d| d.code != "RY061"),
            "{source}: {diags:?}"
        );
    }
}

#[test]
fn typed_callback_contract_is_independent_of_result_length() {
    for call in [
        "map_dbl(1, function(x) 'x')",
        "map2_dbl(1, 2, function(x, y) 'x')",
        "pmap_dbl(list(1, 2), function(x, y) 'x')",
        "map_int(1, function(x) c(1L, 2L))",
        "map_lgl(1, function(x) NULL)",
        "map_lgl(1, ~ NULL)",
        "map_lgl(list(list()), list('owners', 1, 'me'))",
        "map_lgl(list(list()), base::list('owners', 1, 'me'))",
    ] {
        for source in [format!("purrr::{call}"), format!("library(purrr)\n{call}")] {
            let diags = check(&source);
            assert_eq!(diags.len(), 1, "{source}: {diags:?}");
            assert_eq!(
                (diags[0].code, diags[0].severity),
                ("RY080", Severity::Error)
            );
        }
    }
}

#[test]
fn empty_maps_and_compatible_callbacks_stay_silent() {
    for call in [
        "pmap_dbl(list(), function(...) 'x')",
        "map_dbl(numeric(0), function(x) 'x')",
        "map2_dbl(numeric(0), numeric(0), function(x, y) 'x')",
        "pmap_dbl(list(numeric(0), numeric(0)), function(x, y) 'x')",
        "map_dbl(1, function(x) TRUE)",
        "map_int(1, function(x) 1)",
        "map_lgl(1, function(x) TRUE)",
        "map_chr(1, function(x) 'x')",
        "map_dbl(1, function(x, extra) 'x', extra = NULL)",
    ] {
        let diags = check(&format!("purrr::{call}"));
        if call.contains("extra") {
            assert_eq!(
                diags.iter().filter(|d| d.code == "RY080").count(),
                1,
                "{diags:?}"
            );
        } else {
            assert!(diags.is_empty(), "{call}: {diags:?}");
        }
    }
    assert!(check("Position(function(x) TRUE, 1:3)").is_empty());
}

#[test]
fn pmap_binds_each_component_to_the_corresponding_callback_parameter() {
    let (_, scope) =
        check_with_scope("x <- purrr::pmap_dbl(list(1, 'x'), function(number, text) number)");
    assert_eq!(scope.get("x").map(|t| t.mode), Some(Mode::Double));
    let diags = check("purrr::pmap_dbl(list(1, 'x'), function(number, text) text)");
    assert_eq!(
        diags.iter().filter(|d| d.code == "RY080").count(),
        1,
        "{diags:?}"
    );
}

#[test]
fn conditional_maps_and_accumulations_do_not_claim_one_callback_shape() {
    let source = "x <- purrr::map_if(list(1, 2), c(FALSE, TRUE), function(x) 'text')\nx[[1]] + 1\ny <- purrr::accumulate(1:3, function(x, y) x + y)";
    let (diags, scope) = check_with_scope(source);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(scope.get("y").unwrap().length(), Length::Unknown);
}

#[test]
fn recursive_apply_matches_how_and_keeps_unlisted_shapes_unknown() {
    for call in [
        "rapply(list(a = 1L), function(x) 1L, 'ANY', NULL, 'replace')",
        "rapply(list(a = 1L), function(x) 1L, ho = 'replace')",
        "rapply(list(a = 1L), function(x) 1L, how = 'rep')",
        "rapply(f = function(x) 1L, how = 'replace', object = list(a = 1L))",
    ] {
        let source = format!("result <- {call}; result$a");
        let diagnostics = check(&source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
    for source in [
        "result <- rapply(list(1L), identity)",
        "result <- rapply(list(1L), identity, how = 'unlist')",
        "result <- rapply(list(1L), identity, how = 'u')",
        "result <- rapply(list(1L), function(x) NULL)",
        "how <- getOption('rapply_mode', 'unlist'); result <- rapply(list(1L), function(x) NULL, how = how)",
        "result <- rapply(list(1L), function(x) list())",
        "result <- rapply(list(list(1L, 2L)), function(x) c(x, x))",
        "result <- rapply(expression(1L), identity, how = 'replace')",
    ] {
        let (diagnostics, scope) = check_with_scope(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        let result = scope.get("result").unwrap();
        assert_eq!(
            (result.mode, result.length()),
            (Mode::Opaque, Length::Unknown),
            "{source}: {result:?}"
        );
    }
}

#[test]
fn recursive_apply_literal_list_modes_preserve_top_level_length() {
    for how in ["list", "replace", "l", "r"] {
        let source =
            format!("result <- rapply(list(1L, 2L), function(x) c(1L, 2L), how = '{how}')");
        let (diagnostics, scope) = check_with_scope(&source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
        let result = scope.get("result").unwrap();
        assert_eq!(
            (result.mode, result.length()),
            (Mode::List, Length::Known(2)),
            "{source}: {result:?}"
        );
    }
}

#[test]
fn recursive_apply_replace_preserves_outer_class_without_element_claims() {
    let (diagnostics, scope) = check_with_scope(
        "`+.widget` <- function(e1, e2) 7L; input <- structure(list(a = 1L), class = 'widget'); result <- rapply(input, identity, how = 'replace'); result + 1L",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let result = scope.get("result").unwrap();
    assert!(result.class().contains("widget"));
    assert!(result.columns().is_none());
}

#[test]
fn purrr_formula_callbacks_bind_pronouns_and_check_result_shapes() {
    for call in [
        "map_dbl(1:3, ~ 'text')",
        "map_lgl(1:3, ~ NULL)",
        "map_int(1:3, ~ c(.x, .x))",
        "map_dbl('text', ~ .x)",
        "map_dbl('text', ~ .)",
        "map_dbl('text', ~ ..1)",
        "map_dbl('text', ~ ..01)",
        "map_dbl('text', ~ `..1`)",
        r"map_lgl('bad', ~ `\x2e\x2e1`)",
        "map_dbl(1, ~ ..2, 'text')",
        "map_dbl(1, ~ .y, 'text')",
        "map2_dbl(1, 'text', ~ .y)",
        "map2_dbl(1, 'text', ~ ..2)",
        "pmap_dbl(list(1, 2, 'text'), ~ ..3)",
        "pmap_dbl(list(.x = 'text', number = 1), ~ .x)",
        "map_lgl(1, ~ { answer <- NULL; answer })",
    ] {
        let source = format!("purrr::{call}");
        let diagnostics = check(&source);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
        assert_eq!(diagnostics[0].code, "RY080", "{source}: {diagnostics:?}");
    }
    for source in [
        "purrr::map_int(1:3, ~ .x + 1L)",
        "purrr::map_int(1:3, ~ . + 1L)",
        "purrr::map_int(1:3, ~ ..1 + 1L)",
        "purrr::map2_dbl(1, 2, ~ .x + .y)",
        "purrr::map_dbl(numeric(0), ~ 'text')",
        "f <- function(x) purrr::map_lgl(x, ~ .x$me)",
        "purrr::map_dbl(1, ~ NA)",
        "purrr::map_chr(NA, ~ .x)",
        "purrr::map_dbl(1, ~ ..2, 2)",
        "purrr::pmap_dbl(list(. = 1, text = 'text'), ~ .)",
        "purrr::pmap_dbl(list(.y = 1, text = 'text'), ~ .y)",
        "purrr::pmap_dbl(list(.x = 'text', number = 1), ~ ..1)",
        "f <- function(...) purrr::map_dbl(1, ~ ..2, ...)",
        "f <- function(xs) purrr::pmap_dbl(xs, ~ ..2, 'bad')",
        "f <- function(...) { ..1 <- 'bad'; ..1 + 1 }",
        "purrr::map_dbl('bad', ~ (function(...) ..1)(1))",
        "`[[.widget` <- function(...) TRUE; purrr::map_lgl(structure('bad', class = 'widget'), ~ .x)",
        "purrr::map_lgl(1, base::`~`(foo))",
        "lapply(1, ~ 'text')",
        "formula <- ~ name_resolved_later",
        "`~` <- function(...) identity; purrr::map_dbl(1, ~ 'text')",
    ] {
        let diagnostics = check(source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
    let diagnostics = check("purrr::map_int(1, ~ unbound_formula_name)");
    assert_eq!(
        diagnostics.iter().filter(|d| d.code == "RY010").count(),
        1,
        "{diagnostics:?}"
    );
    let (_, scope) = check_with_scope("result <- purrr::map(1:3, ~ .x + 1L)");
    assert_eq!(scope.get("result").unwrap().element().mode, Mode::Integer);
}

#[test]
fn purrr_pluck_callbacks_check_proven_paths_and_defaults() {
    for call in [
        "map_lgl(list(list(owners = list(list(me = NULL)))), list('owners', 1, 'me'))",
        "map_lgl(list(list(owners = list(list(me = 'yes')))), list('owners', 1, 'me'))",
        "map_lgl(list(list(other = TRUE)), 'me')",
        "map_lgl(list(list(me = TRUE), list()), 'me')",
        "map_lgl(list(list(me = TRUE), list(me = 'text')), 'me')",
        "map_lgl(list(list(TRUE)), 2L)",
        "map_lgl(list(list(TRUE)), 2)",
        "map_lgl(list(list(me = c(TRUE, FALSE))), 'me')",
        "map_lgl(list(list(me = logical(0))), 'me', .default = FALSE)",
        "map_dbl(list(list(me = 'text')), 'me', .default = 0)",
        "map_lgl(list(list()), 'me', .default = 'text')",
        "map_lgl(list(list()), 'me', .default = NULL)",
        "map_lgl(list(list()), 'me', .default = logical(0))",
        "map_lgl(list(list()), 'me', .default = c(TRUE, FALSE))",
        "map_lgl(list(list(a = list(me = NULL))), c('a', 'me'))",
        "map_lgl(list(list(list(NULL))), c(1L, 1L))",
    ] {
        let source = format!("purrr::{call}");
        let diagnostics = check(&source);
        assert_eq!(diagnostics.len(), 1, "{source}: {diagnostics:?}");
        assert_eq!(diagnostics[0].code, "RY080", "{source}: {diagnostics:?}");
    }
    for call in [
        "map_lgl(list(), 'me')",
        "map_lgl(list(list()), list('owners', 1, 'me'), .default = FALSE)",
        "map_lgl(list(list(owners = list(list(me = TRUE)))), list('owners', 1, 'me'))",
        "map_lgl(list(list(me = TRUE)), 'me')",
        "map_lgl(list(list(me = NULL)), 'me', .default = FALSE)",
        "map_lgl(list(c(TRUE, FALSE)), 2L)",
        "map_lgl(list(list(me = TRUE), list(me = FALSE)), 'me')",
        "map_lgl(list(list(me = TRUE), list(me = FALSE)), 1L)",
        "map_dbl(list(list(me = 1L)), 'me')",
        "map_lgl(list(list(me = NA)), 'me')",
        "map_lgl(list(list(me = TRUE)), 'me', .default = 'unused')",
        "map_lgl(list(list()), 'me', .null = FALSE)",
        "map_lgl(list(structure(list(), class = 'custom')), 'me')",
        "map_lgl(list(list()), -1L)",
    ] {
        let source = format!("purrr::{call}");
        let diagnostics = check(&source);
        assert!(diagnostics.is_empty(), "{source}: {diagnostics:?}");
    }
    for source in [
        "f <- function(x) purrr::map_lgl(x, list('owners', 1, 'me'))",
        "f <- function(x) purrr::map_lgl(x, 'me')",
        "f <- function(x) purrr::map_lgl(x, 1L)",
        "f <- function(x, default) purrr::map_lgl(x, 'me', .default = default)",
        "f <- function(...) purrr::map_lgl(list(list()), 'me', ...)",
        "f <- function(index) purrr::map_lgl(list(list()), list(index))",
        "identity <- 'me'; purrr::map_lgl(list(list(me = TRUE)), identity)",
        "identity <- list('me'); purrr::map_lgl(list(list(me = TRUE)), identity)",
        "f <- function(list) purrr::map_lgl(1, list('me'))",
        "f <- function() { list <- getOption('constructor'); purrr::map_lgl(base::list(base::list()), list('me')) }",
        "x <- purrr::map(1:3, function(x) list(me = TRUE)); purrr::map_lgl(x, 'me')",
        "f <- function(xs) { x <- purrr::map(xs, function(x) list(me = TRUE)); purrr::map_lgl(x, 'unmodeled') }",
        "f <- function(...) purrr::map_lgl(list(list(...)), 'me')",
        "purrr::map_lgl(list(list(`[[1]]` = TRUE)), '[[1]]')",
        "purrr::map_lgl(list(setNames(list(TRUE), 'a')), 'a')",
        "purrr::map_lgl(list(rep(list(TRUE), 2)), 2L)",
        "purrr::map_lgl(purrr::keep(list(list(a = 'bad'), list(a = TRUE)), function(v) is.logical(v$a)), 'a')",
        "`[[.widget` <- function(...) TRUE; purrr::map_lgl(structure('bad', class = 'widget'), 1L)",
        "purrr::map_lgl(list(list(a = 'bad')), 'a', x = list(a = TRUE))",
        "purrr::pmap_lgl(list(list(list(a = 'bad')), x = list(list(a = TRUE))), 'a')",
        "purrr::pmap_lgl(list(other = list(list(a = 'bad')), list(list(a = TRUE))), 'a')",
        "purrr::map_lgl(list(list(TRUE)), c(1L, recursive = 2L))",
        "l <- list(a = list('bad')); l$a[[1]] <- TRUE; purrr::map_lgl(list(l), list('a', 1L))",
        "l <- list(a = 'bad', b = 'bad'); l[c('a', 'b')] <- c(TRUE, FALSE); purrr::map_lgl(list(l), 'a')",
        "l <- list(a = list(b = 'bad', c = TRUE)); l$a$b <- NULL; purrr::map_lgl(list(l), list('a', 1L))",
        "purrr::pmap_lgl(list(`[[1]]` = list(list(a = 'bad')), list(list(a = TRUE))), 'a')",
        "f <- function(...) purrr::map_dbl(1, ~ ..3, `...`, 'bad'); f(2, 3)",
        "l <- list(a = 'TRUE'); mode(l$a) <- 'logical'; purrr::map_lgl(list(l), 'a')",
        "`[<-` <- function(x, ..., value) list(a = TRUE); l <- list(a = 'bad'); l['a'] <- 'bad'; purrr::map_lgl(list(l), 'a')",
        "`$<-` <- function(x, name, value) list(a = value, b = TRUE); l <- list(a = list(1L), b = 'bad'); l$a[[1L]] <- 2L; purrr::map_lgl(list(l), 'b')",
        "l <- list(TRUE, 'bad'); l[['[[1]]']] <- NULL; purrr::map_lgl(list(l), 1L)",
        "l <- list(a = TRUE); names(l)[1] <- 'b'; purrr::map_lgl(list(l), 'b')",
        "l <- list(a = 'bad', b = 'bad'); l[c('a', paste0('b'))] <- TRUE; purrr::map_lgl(list(l), 'b')",
        "c <- function(...) 'b'; l <- list(a = 'bad', b = 'bad'); l[c('a')] <- TRUE; purrr::map_lgl(list(l), 'b')",
        "purrr::map_chr(list(c(NA, NA)), 1L)",
        "purrr::map_chr(list(c(as.logical('bad'), TRUE)), 1L)",
        "l <- list(a = 'x', b = 'y'); l[c('a', 'b')] <- c(NA, NA); purrr::map_chr(list(l), 'a')",
        "l <- list(); l$a$b <- NULL; purrr::map_lgl(list(l$a), list(), .default = TRUE)",
        "l <- list(a = NULL); l$a$b <- NULL; purrr::map_lgl(l, ~ 'bad')",
        "l <- list('[[1]]' = 'bad', TRUE); l[['[[1]]']] <- NULL; purrr::map_lgl(list(l[[1L]]), list())",
        "d <- data.frame(`[[2]]` = TRUE, check.names = FALSE); d['[[1]]'] <- 'bad'; purrr::map_lgl(list(d[[1L]]), list())",
        "l <- list(); l$a[[1L]] <- TRUE; purrr::map_lgl(l, ~ is.null(.x$b))",
        "x <- 'bad'; l <- list(a = list()); l$a[[{ x <- TRUE; 1L }]] <- TRUE; purrr::map_lgl(list(x), list())",
        "`[<-.foo` <- function(x, i, value) x; x <- TRUE; l <- structure(list(1), class = 'foo'); l[{ x <- 'bad'; 1L }] <- TRUE; purrr::map_lgl(list(x), list())",
        "x <- 'bad'; l <- list(); l[c('a', { x <- TRUE; 'b' })] <- TRUE; purrr::map_lgl(list(x), list())",
        "purrr::map_lgl(list(structure(list(TRUE), dim = 1L, dimnames = list('a'))), 'a')",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics
                .iter()
                .all(|d| d.code != "RY080" && d.code != "RY061"),
            "{source}: {diagnostics:?}"
        );
    }
    for source in [
        "l <- list(); l$a$b <- TRUE; purrr::map_lgl(l, ~ 'bad')",
        "l <- list(); l$a[[1L]] <- TRUE; purrr::map_lgl(l, ~ 'bad')",
        "f <- function(x) purrr::map_lgl(list(x, list()), 'a')",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY080"),
            "{source}: {diagnostics:?}"
        );
    }
    // Nested complex replacements also invalidate non-list roots (data frames, atomics).
    let df_mode = check("df <- data.frame(a = 'TRUE'); mode(df$a) <- 'logical'; df$a + 1");
    assert!(
        df_mode.iter().all(|d| d.code != "RY040"),
        "mode(df$a) <- 'logical' invalidates df schema: {df_mode:?}"
    );
    let (_, atomic_scope) = check_with_scope("v <- 1:2; mode(v$a) <- 'logical'");
    assert!(atomic_scope.get("v").unwrap().mode.is_unknown());
    // Pass-2 formula inference unwraps `in_parallel(~ ...)` just like pass 3.
    let (_, parallel_scope) = check_with_scope(
        "f <- function() purrr::map(1:3, purrr::in_parallel(~ .x + 1L))\nres <- f()\n",
    );
    assert_eq!(
        parallel_scope.get("res").unwrap().element().mode,
        Mode::Integer
    );
    // CodeRabbit regressions:
    for source in [
        // Forwarded `...` may supply an empty iteration input.
        "f <- function(...) purrr::map_lgl(.f = ~ 'bad', ...)",
        // Masked `in_parallel` is not unwrapped into a formula callback.
        "library(purrr); in_parallel <- function(.f) function(x) TRUE; purrr::map_lgl(1L, in_parallel(~ 'bad'))",
        // Dispatchable child setter (`$<-.drop`) may return NULL and empty the outer list.
        "`$<-.drop` <- function(x, name, value) NULL; l <- list(a = structure(list(b = TRUE), class = 'drop')); l$a$b <- TRUE; purrr::map_lgl(list(l), 'a')",
        // Dispatchable `[[<-.foo` may return NULL and remove `a` so slot 1 becomes `b`.
        "`[[<-.foo` <- function(x, i, value) NULL; l <- list(a = structure(list(TRUE), class = 'foo'), b = TRUE); l$a[[1L]] <- TRUE; purrr::map_lgl(list(l), 1L)",
        // Multi-subscript dispatchable `[<-.foo` may force only `i`, leaving `x` logical.
        "`[<-.foo` <- function(x, i, j, value) { force(i); x }; x <- 'bad'; l <- structure(list(1), class = 'foo'); l[{ x <- TRUE; 1L }, { x <- 'bad'; 1L }] <- TRUE; purrr::map_lgl(list(x), list())",
        // Plain-list `$<- NULL` removes only the first matching duplicate name.
        "l <- list(p = list(a = FALSE, a = TRUE)); l$p$a <- NULL; purrr::map_lgl(1, ~ l$p$a)",
        // `rep` padding a zero-length logical vector with `length.out` introduces NA.
        "purrr::map_int(1L, ~ rep(rep(c(TRUE), times = 0), length.out = 1))",
        // Escaped `...` formal clears outer formula `numbered_dots`.
        "purrr::map_chr(1, ~ (function(`\\x2e..`) ..1)('ok'))",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().all(|d| d.code != "RY080"),
            "{source}: {diagnostics:?}"
        );
    }
    let (_, drop_scope) = check_with_scope(
        "`$<-.drop` <- function(x, name, value) NULL\nl <- list(a = structure(list(b = TRUE), class = 'drop'))\nl$a$b <- TRUE\n",
    );
    let dropped_l = drop_scope.get("l").unwrap();
    assert_eq!(dropped_l.length(), Length::Unknown);
    assert!(dropped_l.columns().is_none());
    // Positive controls for forwarded dots (explicit non-empty input) and non-empty `rep`.
    for source in [
        "f <- function(...) purrr::map_lgl(1:3, ~ 'bad', ...)",
        "purrr::map_chr(1L, ~ rep(c(TRUE), length.out = 1))",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == "RY080"),
            "{source}: {diagnostics:?}"
        );
    }
}

#[test]
fn mixed_provenance_coercion_does_not_claim_proven_overflow() {
    let cast_diags = check("as.integer(c(TRUE, 1e10))");
    assert!(
        cast_diags.iter().all(|d| d.code != "RY002"),
        "c(TRUE, 1e10) must not claim ProvenOnly integer overflow: {cast_diags:?}"
    );
}

#[test]
fn na_pass_preserves_list_schema() {
    let diagnostics = check("x <- na.pass(list(a = 'bad')); x$a + 1");
    assert!(
        diagnostics.iter().any(|d| d.code == "RY040"),
        "na.pass preserves list schema: {diagnostics:?}"
    );
}

#[test]
fn in_parallel_package_ownership_and_masking() {
    let check_pkg = |pkg: &str, files: &[(&str, &str)]| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("DESCRIPTION"), format!("Package: {pkg}\n")).unwrap();
        let mut parsed_files = Vec::new();
        for (rel, src) in files {
            let full = dir.path().join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, src).unwrap();
            let path = full.to_string_lossy().to_string();
            parsed_files.push((path.clone(), parse_file(&path, src)));
        }
        let stubs = Default::default();
        let ws = ry_workspace::resolve_workspace_context(
            dir.path(),
            &ry_config::Config::default(),
            parsed_files.iter().map(|(_, f)| f).collect(),
            &stubs,
        )
        .unwrap();
        let mut project = Project::new();
        for (path, parsed) in parsed_files {
            project.add_file(path, parsed);
        }
        crate::frontend::set_workspace_context(&mut project, ws);
        project.check()
    };

    // Inside purrr itself, R/parallelization.R's definition of `in_parallel`
    // is the wrapper rather than a masking user function, while a local
    // rebinding inside a test still masks it.
    let purrr_diags = check_pkg(
        "purrr",
        &[
            (
                "R/parallelization.R",
                "in_parallel <- function(.f, ...) .f\n",
            ),
            (
                "tests/testthat/test-parallel.R",
                "map2_int(1, 1, in_parallel(~ 'x'))\npmap_int(list(1), in_parallel(~ 1:2))\nlocal({\n  in_parallel <- function(.f) function(x) 1L\n  map_int(1L, in_parallel(~ 'x'))\n})\n",
            ),
        ],
    );
    let test_diags: Vec<_> = purrr_diags
        .iter()
        .find(|(path, _)| path.ends_with("test-parallel.R"))
        .map(|(_, diags)| diags.iter().filter(|d| d.code == "RY080").collect())
        .unwrap();
    assert_eq!(
        test_diags.len(),
        2,
        "expected RY080 on the two unmasked in_parallel calls in purrr tests, got {test_diags:?}"
    );

    // Another package defining `in_parallel` in R/ masks purrr::in_parallel.
    let other_diags = check_pkg(
        "otherpkg",
        &[
            (
                "R/helpers.R",
                "in_parallel <- function(.f) function(x) TRUE\n",
            ),
            (
                "R/caller.R",
                "f <- function() purrr::map_lgl(1L, in_parallel(~ 'bad'))\n",
            ),
        ],
    );
    let caller_ry080: Vec<_> = other_diags
        .iter()
        .find(|(path, _)| path.ends_with("caller.R"))
        .map(|(_, diags)| diags.iter().filter(|d| d.code == "RY080").collect())
        .unwrap();
    assert!(
        caller_ry080.is_empty(),
        "project-level in_parallel in another package must mask purrr::in_parallel: {caller_ry080:?}"
    );

    // Named `.f` unwraps; unrelated named argument does not.
    assert!(
        check("purrr::map_lgl(1L, purrr::in_parallel(x = 1, .f = ~ 'bad'))")
            .iter()
            .any(|d| d.code == "RY080")
    );
    assert!(
        check("purrr::map_lgl(1L, purrr::in_parallel(other = ~ 'bad'))")
            .iter()
            .all(|d| d.code != "RY080")
    );
}
