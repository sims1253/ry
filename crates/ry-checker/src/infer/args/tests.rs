mod argument_matching_tests {
    use super::super::*;

    fn argument(name: Option<&str>) -> Arg {
        Arg {
            name: name.map(str::to_string),
            value: Expr::Null(Span::default()),
            span: Span::default(),
        }
    }

    #[test]
    fn quoted_tags_and_formals_match_by_name() {
        // Decoded tags with literal quotes (e.g. `f('"x"' = 1)`) must not be
        // stripped a second time to match formal `x`.
        let literal_quotes = match_arguments(&["x"], &[argument(Some("\"x\""))]);
        assert_eq!(literal_quotes.param_for_arg, vec![None]);
        assert_eq!(literal_quotes.unmatched_named, vec![0]);

        let quoted_formal = match_arguments(&["`na.rm`"], &[argument(Some("na"))]);
        assert_eq!(quoted_formal.param_for_arg, vec![Some(0)]);

        let escaped_formal = match_arguments(&["`\\x61`"], &[argument(Some("a"))]);
        assert_eq!(escaped_formal.param_for_arg, vec![Some(0)]);
        assert!(escaped_formal.unmatched_named.is_empty());

        let escaped_formal_literal_quote =
            match_arguments(&["`\\x61`"], &[argument(Some("\"a\""))]);
        assert_eq!(escaped_formal_literal_quote.param_for_arg, vec![None]);
        assert_eq!(escaped_formal_literal_quote.unmatched_named, vec![0]);

        // An empty decoded tag is a prefix of every formal, so R's psmatch binds
        // it to a unique pre-dots formal. (R's parser rejects `"" = v`;
        // only constructed calls carry one.)
        let empty = match_arguments(&["x"], &[argument(Some(""))]);
        assert_eq!(empty.param_for_arg, vec![Some(0)]);
        assert!(empty.unmatched_named.is_empty());
    }

    #[test]
    fn exact_names_are_matched_before_positionals() {
        let args = [argument(Some("second")), argument(None)];
        let matched = match_arguments(&["first", "second"], &args);
        assert_eq!(matched.param_for_arg, vec![Some(1), Some(0)]);
        assert_eq!(matched.bound_params, vec![true, true]);
    }

    #[test]
    fn exact_match_is_removed_before_partial_matching() {
        let args = [argument(Some("alpha")), argument(Some("al"))];
        let matched = match_arguments(&["alpha", "alpine"], &args);
        assert_eq!(matched.param_for_arg, vec![Some(0), Some(1)]);
        assert!(matched.unmatched_named.is_empty());
    }

    #[test]
    fn unique_partial_name_matches() {
        let args = [argument(Some("alp"))];
        let matched = match_arguments(&["alpha", "beta"], &args);
        assert_eq!(matched.param_for_arg, vec![Some(0)]);
        assert!(matched.unmatched_named.is_empty());
    }

    #[test]
    fn ambiguous_partial_name_stays_unmatched() {
        let args = [argument(Some("al"))];
        let matched = match_arguments(&["alpha", "alpine"], &args);
        assert_eq!(matched.param_for_arg, vec![None]);
        assert_eq!(matched.unmatched_named, vec![0]);
    }

    #[test]
    fn dots_absorb_remaining_arguments_and_stop_positionals() {
        let args = [argument(None), argument(None), argument(Some("extra"))];
        let matched = match_arguments(&["x", "...", "after"], &args);
        assert_eq!(matched.param_for_arg, vec![Some(0), None, None]);
        assert_eq!(matched.unmatched_named, vec![2]);
        assert_eq!(matched.dots, Some(1));
    }

    #[test]
    fn formal_lookup_supports_positional_exact_and_partial_matching() {
        let params = ["file", "local", "..."]
            .into_iter()
            .map(|name| ParamSpec {
                name: name.to_string(),
                type_: None,
                required: false,
                default: None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            bound_argument_index(&params, &[argument(None), argument(None)], "local"),
            Some(1)
        );
        assert_eq!(
            bound_argument_index(
                &params,
                &[argument(Some("local")), argument(Some("file"))],
                "local"
            ),
            Some(0)
        );
        assert_eq!(
            bound_argument_index(&params, &[argument(Some("lo"))], "local"),
            Some(0)
        );
    }

    #[test]
    fn exact_name_after_dots_still_matches_but_partial_does_not() {
        let args = [argument(Some("after")), argument(Some("aft"))];
        let matched = match_arguments(&["x", "...", "after"], &args);
        assert_eq!(matched.param_for_arg, vec![Some(2), None]);
    }

    #[test]
    fn opaque_union_member_keeps_type_check_silent() {
        let actual = RType::union(Arc::from(vec![
            RType::unknown(),
            RType::scalar(Mode::Character),
        ]));
        let expected = RType::scalar(Mode::Double);
        assert!(!types_provably_incompatible(&actual, &expected));
    }

    #[test]
    fn closest_parameter_is_limited_to_edit_distance_two() {
        assert_eq!(
            closest_parameter("lenght", &["length", "x"]),
            Some("length")
        );
        assert_eq!(closest_parameter("unrelated", &["length", "x"]), None);
    }

    #[test]
    fn factor_character_coercion_and_union_dispatch_guard_stay_quiet() {
        let stub_json = r#"{
            "package": "demo",
            "version": "0.1.0",
            "functions": {
                "nullable_char": {
                    "params": [
                        {
                            "name": "x",
                            "type": { "mode": "union", "length": "unknown", "members": ["character", "null"] },
                            "required": false,
                            "default": true
                        }
                    ],
                    "return": { "mode": "character", "length": "1", "na": false }
                },
                "req_char": {
                    "params": [
                        {
                            "name": "x",
                            "type": { "mode": "character", "length": "unknown", "na": false },
                            "required": true
                        }
                    ],
                    "return": { "mode": "character", "length": "unknown", "na": false }
                }
            }
        }"#;
        let stub: ry_typeshed::Typeshed = serde_json::from_str(stub_json).expect("valid stub");
        let stubs = Arc::new(std::collections::BTreeMap::from([(
            "demo".to_string(),
            stub,
        )]));
        let run = |src: &str| {
            let file = crate::tests::parse_file("oopsla.R", src);
            let mut checker = Checker::new("oopsla.R");
            checker.set_user_stubs(Arc::clone(&stubs));
            checker.check(&file);
            checker.take_diagnostics()
        };
        // Nullable union stub param accepts NULL without RY092, still flags integer.
        assert!(
            run("demo::nullable_char(NULL)")
                .iter()
                .all(|d| d.code != "RY092"),
            "nullable union stub param must accept NULL"
        );
        assert!(
            run("demo::nullable_char(1L)")
                .iter()
                .any(|d| d.code == "RY092"),
            "nullable union stub param must still flag incompatible integer"
        );
        // Required character param rejects NULL and plain integer, accepts factor.
        assert!(
            run("demo::req_char(NULL)")
                .iter()
                .any(|d| d.code == "RY092"),
            "required character param must still flag NULL"
        );
        assert!(
            run("f <- factor(c('a', 'b'))\ndemo::req_char(f)")
                .iter()
                .all(|d| d.code != "RY092"),
            "factor passed to ordinary character param must stay quiet"
        );
        assert!(
            run("demo::req_char(1L)").iter().any(|d| d.code == "RY092"),
            "plain integer passed to character param must flag RY092"
        );
        // Generic dispatch guard also applies when NULL or a classed value sits inside a union.
        let union_null = RType::union(Arc::from(vec![
            RType::new(Mode::Null, Length::Zero),
            RType::scalar(Mode::Character),
        ]));
        let base_globals = Checker::new("oopsla.R").typeshed.globals.clone();
        assert!(generic_argument_may_dispatch(
            &base_globals,
            "mean",
            &union_null
        ));
    }
}

mod constant_shadowing_tests {
    use super::super::*;

    fn check(src: &str) -> Vec<Diagnostic> {
        let file = crate::tests::parse_file("shadowing.R", src);
        let mut checker = Checker::new("shadowing.R");
        checker.check(&file);
        checker.take_diagnostics()
    }

    fn fires(src: &str) -> bool {
        check(src).iter().any(|d| d.code == "RY111")
    }

    /// One site per shape: the haven founding fixture (dots coexist with
    /// the hardcoded constant), a required enclosing formal, a collected
    /// user callee, a base stub callee, FALSE against a TRUE-leaning
    /// default, and both pipe spellings plus qualification.
    #[test]
    fn fires_on_the_haven_and_adjacent_shapes() {
        assert!(fires(
            "vec_data <- function(x) x\nmedian.labelled <- function(x, na.rm = FALSE, ...) {\n  median(vec_data(x), na.rm = TRUE, ...)\n}\n"
        ));
        assert!(fires("f <- function(x, na.rm) median(x, na.rm = FALSE)\n"));
        assert!(fires(
            "my_sum <- function(x, na.rm = FALSE) sum(x)\nf <- function(x, na.rm = FALSE) my_sum(x, na.rm = TRUE)\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = FALSE) sum(x, na.rm = TRUE)\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = TRUE) median(x, na.rm = FALSE)\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = FALSE) x |> median(na.rm = TRUE)\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = FALSE) stats::median(x, na.rm = TRUE)\n"
        ));
    }

    /// The enclosing frame may be an outer one: a closure without its own
    /// `na.rm` formal captures the enclosing binding, so the constant
    /// still orphans that function's callers. A closure with its own
    /// identically-named formal is judged by its own frame instead.
    #[test]
    fn resolves_enclosing_frames_innermost_first() {
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  sapply(x, function(y) median(y, na.rm = TRUE))\n}\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  g <- function(y, na.rm = TRUE) median(y, na.rm = TRUE)\n  g(x)\n}\n"
        ));
        // The inner formal is forwarded, not shadowed: silent.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  g <- function(y, na.rm = TRUE) median(y, na.rm = na.rm)\n  g(x)\n}\n"
        ));
    }

    /// Gate 1 (identical name) and gate 2 (enclosing formal exists):
    /// renaming idioms, partial tags, and formal-less scopes stay quiet.
    #[test]
    fn stays_silent_without_the_identical_enclosing_formal() {
        // The renaming-and-defaulting idiom: the enclosing formal has a
        // different name, so the constant is the documented behavior.
        assert!(!fires(
            "f <- function(x, remove_na = FALSE) median(x, na.rm = TRUE)\n"
        ));
        // A partial tag is not the exact spelling.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) median(x, na.r = TRUE)\n"
        ));
        // No enclosing function at all, or none with the formal.
        assert!(!fires("median(1:3, na.rm = TRUE)\n"));
        assert!(!fires("f <- function(x) median(x, na.rm = TRUE)\n"));
        // A dots-only enclosing frame binds no such name.
        assert!(!fires(
            "f <- function(...) median(list(...)[[1]], na.rm = TRUE)\n"
        ));
    }

    /// Gate 3 (reserved-word literal): forwarding, computed values, the
    /// rebindable T/F spellings, NA, and non-logical constants stay
    /// quiet.
    #[test]
    fn stays_silent_for_non_literal_values() {
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) median(x, na.rm = na.rm)\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) median(x, na.rm = as.logical(na.rm))\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) median(x, na.rm = T)\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) median(x, na.rm = NA)\n"
        ));
        // Numeric and string constants: the divergent-default idiom.
        assert!(!fires("f <- function(x, times = 3) rep(x, times = 3)\n"));
        assert!(!fires(
            "f <- function(x, sep = \",\") paste0(x, sep = \"\")\n"
        ));
    }

    /// Gate 4 (callee formal known): a `...`-only callee forwards the
    /// literal into dots, and an unknown callee has no formals to match.
    #[test]
    fn stays_silent_without_a_resolvable_callee_formal() {
        assert!(!fires(
            "variadic <- function(x, ...) list(x, ...)\nf <- function(x, na.rm = FALSE) variadic(x, na.rm = TRUE)\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) not_collected_anywhere(x, na.rm = TRUE)\n"
        ));
        // A lexical callable shadows the tables; its formals are unknown.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  inner <- function(y, na.rm) NULL\n  inner(x, na.rm = TRUE)\n}\n"
        ));
    }

    /// The dead-formal gate: a body that reads the formal anywhere (an
    /// `if (p)` guard, a validation call, a by-name forward at another
    /// site, a `missing(p)` test, or a nested closure's captured read)
    /// demonstrably handles the caller's value, so the per-site constant
    /// is chosen child semantics. These are the corpus's deliberate
    /// idioms: stringr's guarded `ignore_case`, dbplyr's forwarded
    /// `subquery`, tibble's forwarded `quiet`, dplyr's guarded
    /// `recursive`, rvest's `env_has(env, nm, inherit = inherit)`.
    #[test]
    fn stays_silent_when_the_body_reads_the_formal() {
        // stringr detect: the early-return guard consumes the flag
        // before the fixed child call.
        assert!(!fires(
            "f <- function(x, ignore_case = FALSE) {\n  if (ignore_case) return(x)\n  median(x, ignore_case = FALSE)\n}\n"
        ));
        // tibble set_tidy_names: forwarded by name at the user-facing
        // call, pinned at the internal one.
        assert!(!fires(
            "final <- function(x, quiet = FALSE) x\nf <- function(x, quiet = FALSE) {\n  a <- median(x, quiet = TRUE)\n  final(a, quiet = quiet)\n}\n"
        ));
        // A validation read counts: check_bool(na.rm) handles the value.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  check_bool(na.rm)\n  median(x, na.rm = TRUE)\n}\ncheck_bool <- function(x) TRUE\n"
        ));
        // dplyr's group_split: the documented-ignored warning reads the
        // formal through missing().
        assert!(!fires(
            "f <- function(x, keep = FALSE) {\n  if (!missing(keep)) warn(\"ignored\")\n  median(x, keep = TRUE)\n}\nwarn <- function(...) NULL\n"
        ));
        // A nested closure's captured read is a read in the owning
        // body's nested AST.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  g <- function(y) if (na.rm) y else y\n  g(x)\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // The read may sit after the constant in source order.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  a <- median(x, na.rm = TRUE)\n  if (na.rm) x else a\n}\n"
        ));
    }

    /// The dead-formal index's scoping rules (review-driven, PR #543):
    /// a nested closure redeclaring the name shadows the outer formal
    /// for its subtree (innermost-owner attribution); a plain-identifier
    /// assignment target is a write, not a read; a read inside a
    /// `return(...)` value counts; and a formal default naming a
    /// sibling formal (`force = na.rm`) consumes the caller's value.
    #[test]
    fn dead_formal_index_respects_scoping_writes_and_defaults() {
        // The nested closure reads ITS OWN na.rm; the outer formal stays
        // dead and the later hardcode fires (innermost attribution).
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  g <- function(y, na.rm) median(y, na.rm = na.rm)\n  g(x)\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // Replacing the promise is a write, not a read: the caller's
        // value is never consumed, plain and subassigned alike.
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  na.rm <- FALSE\n  median(x, na.rm = TRUE)\n}\n"
        ));
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  na.rm[1] <- TRUE\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // A read inside a return value is a read.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  return(if (na.rm) x else x)\n}\n"
        ));
        // A default naming a sibling formal consumes the caller's value,
        // in the function's own signature and in a nested closure's.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE, force = na.rm) {\n  median(x, na.rm = TRUE)\n}\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE, k = 2 * na.rm) {\n  median(x, na.rm = TRUE)\n}\n"
        ));
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  g <- function(y, keep = na.rm) NULL\n  median(x, na.rm = TRUE)\n}\n"
        ));
    }

    /// The dead-formal index's loop-variable rule (review-driven, PR
    /// #543): `for (p in iter)` binds `p` for its body subtree exactly
    /// like a closure redeclaring the formal, so a read of the loop
    /// variable inside the body is not a read of the caller's value --
    /// while the iterated expression evaluates *before* the binding and
    /// still counts.
    #[test]
    fn dead_formal_index_respects_loop_variable_shadowing() {
        // Reading the loop variable inside the body does not consume the
        // caller's promise: the formal stays dead and the hardcode fires.
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  for (na.rm in x) print(na.rm)\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // The review probe shape: the body never reads the name at all
        // (the call's tag is not an identifier read), so the gate fires.
        assert!(fires(
            "g <- function(x, name = TRUE) x\nf <- function(x, name = FALSE) {\n  for (name in c(1, 2)) g(x, name = TRUE)\n}\n"
        ));
        // A closure inside the loop body captures the loop variable, not
        // the enclosing formal (innermost-owner attribution).
        assert!(fires(
            "f <- function(x, na.rm = FALSE) {\n  for (na.rm in x) {\n    g <- function() print(na.rm)\n    g()\n  }\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // The iterated expression is evaluated before the binding, so
        // `for (p in p)` forces the promise: a genuine read that
        // discharges.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  for (na.rm in na.rm) print(na.rm)\n  median(x, na.rm = TRUE)\n}\n"
        ));
        // A loop over a different variable shadows nothing: body reads
        // of the formal still discharge the gate.
        assert!(!fires(
            "f <- function(x, na.rm = FALSE) {\n  for (v in x) print(v)\n  if (na.rm) x else x\n}\n"
        ));
    }

    /// The diagnostic names the callee, the constant, and the fix, and
    /// points at the constant's own span.
    #[test]
    fn message_names_the_constant_and_the_fix() {
        let diagnostics = check("f <- function(x, na.rm = FALSE) median(x, na.rm = TRUE)\n");
        let hits: Vec<_> = diagnostics.iter().filter(|d| d.code == "RY111").collect();
        assert_eq!(hits.len(), 1, "diagnostics: {diagnostics:?}");
        assert_eq!(hits[0].severity, Severity::Warning);
        assert!(
            hits[0].message.contains("`median`"),
            "message must name the callee: {}",
            hits[0].message
        );
        assert!(
            hits[0].message.contains("`na.rm = TRUE`"),
            "message must name the constant: {}",
            hits[0].message
        );
        assert!(
            hits[0].message.contains("`na.rm = na.rm`"),
            "message must name the fix: {}",
            hits[0].message
        );
    }

    /// `NULL` and string pins fire only when one call pins two or more
    /// dead formals: insight 1.7.0's `get_predicted.gamlss` copied its
    /// signature into the call and dropped `data`, `predict` and `ci`
    /// (#974). A lone pin is often a deliberate single-value method.
    #[test]
    fn null_and_string_pins_fire_only_for_a_copied_signature() {
        let inner = "inner <- function(x, data = NULL, predict = \"expectation\", ci = NULL, verbose = TRUE) x\n";
        let count = |src: &str| {
            check(&format!("{inner}{src}"))
                .iter()
                .filter(|d| d.code == "RY111")
                .count()
        };
        // gamlss: three NULL/string pins plus the logical one.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, predict = \"expectation\", ci = NULL, verbose = TRUE) inner(x, data = NULL, predict = \"expectation\", ci = NULL, verbose = FALSE)\n"
            ),
            4
        );
        // Without the logical pin the three still form a copied signature.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, predict = \"expectation\", ci = NULL, verbose = TRUE) inner(x, data = NULL, predict = \"expectation\", ci = NULL, verbose = verbose)\n"
            ),
            3
        );
        // One logical pin makes a lone NULL pin a pair.
        assert_eq!(
            count(
                "outer <- function(x, ci = NULL, verbose = TRUE) inner(x, ci = NULL, verbose = FALSE)\n"
            ),
            2
        );
        // A lone NULL or string pin stays silent.
        assert_eq!(
            count("outer <- function(x, ci = NULL) inner(x, ci = NULL)\n"),
            0
        );
        assert_eq!(
            count("outer <- function(x, predict = \"link\") inner(x, predict = \"response\")\n"),
            0
        );
        // A read formal is not dead, so it neither fires nor counts.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL) { if (!is.null(data)) x; inner(x, data = NULL, ci = NULL) }\n"
            ),
            0
        );
        // A pin the callee does not declare does not count either.
        assert_eq!(
            count(
                "outer <- function(x, ci = NULL, level = NULL) inner(x, ci = NULL, level = NULL)\n"
            ),
            0
        );
        // A repeated tag pins one formal, not two.
        assert_eq!(
            count("outer <- function(x, ci = NULL) inner(x, ci = NULL, ci = NULL)\n"),
            0
        );
        // Reflective forwarding reads every formal: nothing is dead.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL) { args <- as.list(match.call())[-1L]; inner(x, data = NULL, ci = NULL) }\n"
            ),
            0
        );
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL, verbose = TRUE) { e <- environment(); inner(x, verbose = FALSE) }\n"
            ),
            0
        );
        // `environment(f)` and `mget(x, envir = e)` reach another frame.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL) { e <- environment(inner); v <- mget(\"a\", envir = e); inner(x, data = NULL, ci = NULL) }\n"
            ),
            2
        );
        // `mget(..., envir = environment())` reads the current frame.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL) { v <- mget(c(\"data\", \"ci\"), envir = environment()); inner(x, data = NULL, ci = NULL) }\n"
            ),
            0
        );
        // `parent.frame()` reaches the caller's frame, not the arguments.
        assert_eq!(
            count(
                "outer <- function(x, data = NULL, ci = NULL, env = parent.frame()) inner(x, data = NULL, ci = NULL)\n"
            ),
            2
        );
        // The message quotes the string as written.
        let escaped = check(&format!(
            "{inner}outer <- function(x, data = NULL, predict = \"a\") inner(x, data = NULL, predict = \"\\x41\\n\")\n"
        ));
        assert!(
            escaped
                .iter()
                .any(|d| d.code == "RY111" && d.message.contains("`predict = \"\\x41\\n\"`")),
            "{escaped:?}"
        );
        let diagnostics = check(&format!(
            "{inner}outer <- function(x, data = NULL, predict = \"expectation\") inner(x, data = NULL, predict = \"expectation\")\n"
        ));
        let messages: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.code == "RY111")
            .map(|d| d.message.as_str())
            .collect();
        assert!(messages[0].contains("`data = NULL`"), "{messages:?}");
        assert!(
            messages[1].contains("`predict = \"expectation\"`"),
            "{messages:?}"
        );
    }

    /// One finding per constant argument, not per enclosing frame or per
    /// pass.
    #[test]
    fn fires_once_per_site() {
        let diagnostics = check(
            "f <- function(x, na.rm = FALSE, drop = TRUE) {\n  a <- median(x, na.rm = TRUE)\n  b <- median(x, na.rm = TRUE)\n}\n",
        );
        assert_eq!(
            diagnostics.iter().filter(|d| d.code == "RY111").count(),
            2,
            "diagnostics: {diagnostics:?}"
        );
    }

    #[test]
    fn stub_enum_parameter_flags_provably_invalid_string_literals_and_joins() {
        let stub: ry_typeshed::Typeshed = serde_json::from_str(
            r#"{
                "schema_version": "2",
                "package": "myenum",
                "version": "0.1.0",
                "functions": {
                    "align": {
                        "params": [
                            {
                                "name": "side",
                                "required": true,
                                "type": {
                                    "mode": "character",
                                    "length": "1",
                                    "enum": ["left", "right"]
                                }
                            }
                        ],
                        "return": {"mode": "character", "length": "1"}
                    }
                }
            }"#,
        )
        .unwrap();
        let stubs = std::sync::Arc::new(std::collections::BTreeMap::from([(
            "myenum".to_string(),
            stub,
        )]));
        let run = |src: &str| {
            let file = crate::tests::parse_file("enum_test.R", src);
            let mut c = crate::Checker::new("enum_test.R");
            c.set_user_stubs(std::sync::Arc::clone(&stubs));
            c.check(&file);
            c.take_diagnostics()
        };
        // Valid literal and valid branch join stay quiet.
        assert!(
            run("myenum::align(\"left\")\n")
                .iter()
                .all(|d| d.code != "RY092")
        );
        assert!(
            run("f <- function(p) { s <- if (p) \"left\" else \"right\"; myenum::align(s) }\n")
                .iter()
                .all(|d| d.code != "RY092")
        );
        // Mixed valid/invalid join and unconstrained character stay quiet.
        assert!(
            run("f <- function(p) { s <- if (p) \"left\" else \"top\"; myenum::align(s) }\n")
                .iter()
                .all(|d| d.code != "RY092")
        );
        assert!(
            run("f <- function(x) { if (is.character(x)) myenum::align(x) }\n")
                .iter()
                .all(|d| d.code != "RY092")
        );
        // Provably invalid literal and all-invalid branch join emit RY092.
        let bad = run("myenum::align(\"top\")\n");
        assert!(
            bad.iter()
                .any(|d| d.code == "RY092" && d.message.contains("not one of the allowed values")),
            "{bad:?}"
        );
        let bad_join =
            run("f <- function(p) { s <- if (p) \"top\" else \"bottom\"; myenum::align(s) }\n");
        assert!(
            bad_join
                .iter()
                .any(|d| d.code == "RY092" && d.message.contains("not one of the allowed values")),
            "{bad_join:?}"
        );
        // Possibly-empty vector (`"top"[FALSE]`) stays quiet on elementwise enum checks.
        assert!(
            run("myenum::align(\"top\"[FALSE])\n")
                .iter()
                .all(|d| d.code != "RY092")
        );
        // Nested subassignment into a data-frame column clears stale literal string_values.
        let df_subassign = run("df <- data.frame(side = \"top\")\n\
             df$side[1] <- \"left\"\n\
             myenum::align(df$side)\n");
        assert!(
            df_subassign.iter().all(|d| d.code != "RY092"),
            "nested df$col[1] <- valid must clear stale string_values: {df_subassign:?}"
        );
        for (label, src) in [
            (
                "positional table write df[1, 1] <-",
                "df <- data.frame(side = \"top\")\n\
                 df[1, 1] <- \"left\"\n\
                 myenum::align(df$side)\n",
            ),
            (
                "positional double-bracket df[[1]] <-",
                "df <- data.frame(side = \"top\")\n\
                 df[[1]] <- \"left\"\n\
                 myenum::align(df$side)\n",
            ),
            (
                "nested positional chain df[[1]][[1]] <-",
                "df <- data.frame(side = \"top\")\n\
                 df[[1]][[1]] <- \"left\"\n\
                 myenum::align(df$side)\n",
            ),
        ] {
            let diags = run(src);
            assert!(
                diags.iter().all(|d| d.code != "RY092"),
                "{label} must clear stale string_values: {diags:?}"
            );
        }
    }

    #[test]
    fn explicit_exact_assertion_target_rejects_subclass_tibble() {
        let stub: ry_typeshed::Typeshed = serde_json::from_str(
            r#"{
                "schema_version": "2",
                "package": "myassert",
                "version": "0.1.0",
                "functions": {
                    "check_exact_df": {
                        "params": ["x", "arg", "call"],
                        "return": {"mode": "null", "length": "0"},
                        "assertion": {
                            "subject_param": "x",
                            "target": {
                                "mode": "list",
                                "length": "unknown",
                                "class": ["data.frame"],
                                "class_openness": "exact"
                            },
                            "provenance": {
                                "kind": "standalone_types_check",
                                "fingerprint_params": ["arg", "call"]
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let stubs = std::sync::Arc::new(std::collections::BTreeMap::from([(
            "myassert".to_string(),
            stub,
        )]));
        let run = |src: &str| {
            let file = crate::tests::parse_file("exact_assert.R", src);
            let mut c = crate::Checker::new("exact_assert.R");
            c.set_user_stubs(std::sync::Arc::clone(&stubs));
            c.check(&file);
            c.take_diagnostics()
        };
        let reject = run(
            "x <- structure(list(a = 1L), class = c(\"tbl_df\", \"tbl\", \"data.frame\"))\n\
             myassert::check_exact_df(x)\n",
        );
        assert!(reject.iter().any(|d| d.code == "RY092"), "{reject:?}");
        let accept = run("x <- data.frame(a = 1L)\n\
             myassert::check_exact_df(x)\n");
        assert!(accept.iter().all(|d| d.code != "RY092"), "{accept:?}");
    }

    #[test]
    fn omitted_openness_multi_class_assertion_preserves_any_name_matching() {
        let stub: ry_typeshed::Typeshed = serde_json::from_str(
            r#"{
                "schema_version": "2",
                "package": "myassert",
                "version": "0.1.0",
                "functions": {
                    "check_legacy_any": {
                        "params": ["x", "arg", "call"],
                        "return": {"mode": "null", "length": "0"},
                        "assertion": {
                            "subject_param": "x",
                            "target": {
                                "mode": "list",
                                "length": "unknown",
                                "class": ["foo", "bar"]
                            },
                            "provenance": {
                                "kind": "standalone_types_check",
                                "fingerprint_params": ["arg", "call"]
                            }
                        }
                    },
                    "check_explicit_all": {
                        "params": ["x", "arg", "call"],
                        "return": {"mode": "null", "length": "0"},
                        "assertion": {
                            "subject_param": "x",
                            "target": {
                                "mode": "list",
                                "length": "unknown",
                                "class": ["foo", "bar"],
                                "class_openness": "contains"
                            },
                            "provenance": {
                                "kind": "standalone_types_check",
                                "fingerprint_params": ["arg", "call"]
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();
        let stubs = std::sync::Arc::new(std::collections::BTreeMap::from([(
            "myassert".to_string(),
            stub,
        )]));
        let run = |src: &str| {
            let file = crate::tests::parse_file("openness_assert.R", src);
            let mut c = crate::Checker::new("openness_assert.R");
            c.set_user_stubs(std::sync::Arc::clone(&stubs));
            c.check(&file);
            c.take_diagnostics()
        };
        let legacy_accept = run("x <- structure(list(), class = \"foo\")\n\
             myassert::check_legacy_any(x)\n");
        assert!(
            legacy_accept.iter().all(|d| d.code != "RY092"),
            "{legacy_accept:?}"
        );
        let contains_reject = run("x <- structure(list(), class = \"foo\")\n\
             myassert::check_explicit_all(x)\n");
        assert!(
            contains_reject.iter().any(|d| d.code == "RY092"),
            "{contains_reject:?}"
        );
        let contains_accept = run("x <- structure(list(), class = c(\"foo\", \"bar\"))\n\
             myassert::check_explicit_all(x)\n");
        assert!(
            contains_accept.iter().all(|d| d.code != "RY092"),
            "{contains_accept:?}"
        );
    }
}
