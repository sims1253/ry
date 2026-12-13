/// Pins the traversal shape of [`superassignment_writes`]: statement and
/// expression positions both present the `SuperAssign` marker, nested
/// closure bodies contribute their targets (a closure defined inside
/// the body writes through the body's frame when it later runs) unless
/// an intervening frame's formal intercepts the write -- a prune only
/// plain-name targets earn -- and complex targets resolve to their
/// root name.
mod superassignment_writes_tests {
    use super::super::*;
    use std::collections::HashSet;

    fn writes_for(params_src: &str, body_src: &str) -> SuperassignmentWrites {
        let src = format!("outer <- function({params_src}) {{\n{body_src}\n}}\n");
        let file = crate::tests::parse_file("superassign_test.R", &src);
        let [
            Stmt::Assign {
                value: Expr::Function { params, body, .. },
                ..
            },
        ] = file.stmts.as_slice()
        else {
            panic!("test source must be a single `outer <- function()` assignment");
        };
        superassignment_writes(params, body)
    }

    fn names_in(body_src: &str) -> SuperassignmentWrites {
        writes_for("", body_src)
    }

    fn assert_names(body_src: &str, expected: &[&str]) {
        let writes = names_in(body_src);
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(writes.names, expected, "names from body `{body_src}`");
        assert!(!writes.opaque, "no opaque target expected for `{body_src}`");
    }

    /// Like [`assert_names`], but the walked function itself binds
    /// `params_src` as formals: its frame is the first one a depth-1
    /// write searches before the definition scope.
    fn assert_formal_names(params_src: &str, body_src: &str, expected: &[&str]) {
        let writes = writes_for(params_src, body_src);
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(
            writes.names, expected,
            "names from `function({params_src})` body `{body_src}`"
        );
        assert!(
            !writes.opaque,
            "no opaque target expected for `function({params_src})` body `{body_src}`"
        );
    }

    /// The issue's corpus shape: a nested closure mutates the enclosing
    /// binding only through `<<-`.
    #[test]
    fn records_targets_inside_nested_closure_bodies() {
        assert_names(
            "token <- NULL\nread <- function() token <<- 'EOF'\nwhile (token) break",
            &["token"],
        );
    }

    /// Both the statement form and expression position carry the marker,
    /// and the right-to-left spelling (`v ->> x`) lowers to the same
    /// wrapper.
    #[test]
    fn records_statement_expression_and_arrow_forms() {
        assert_names("x <<- 1", &["x"]);
        assert_names("y <- (x <<- 1)", &["x"]);
        assert_names("1 ->> x", &["x"]);
    }

    /// A complex target rebinds its root; a call-form target rebinds
    /// its first argument; a root that cannot be named makes the write
    /// opaque.
    #[test]
    fn resolves_complex_targets_to_their_root() {
        assert_names("state$key <<- 1", &["state"]);
        assert_names("class(x) <<- 1", &["x"]);
        let opaque = names_in("make()$key <<- 1");
        assert!(opaque.opaque, "call-rooted target must be opaque");
    }

    /// Negative control: plain assignment inside nested bodies targets
    /// nothing outside the writing frame.
    #[test]
    fn ignores_plain_assignment_in_nested_bodies() {
        assert_names("inner <- function() { local_x <- 1 }", &[]);
    }

    /// A nested `<<-` whose name a frame between the writing closure and
    /// the definition scope binds as a formal never reaches the
    /// definition scope: the write lands in that frame (verified against
    /// R: `outer <- function(x) { inner <- function() x <<- TRUE };
    /// outer(NULL)()` rebinds `outer`'s formal and leaves the file-level
    /// `x` untouched), so the definition-scope binding keeps its type.
    #[test]
    fn excludes_targets_intercepted_by_intervening_formals() {
        // The walked function's own formal intercepts a depth-1 write.
        assert_formal_names("x", "inner <- function() x <<- TRUE", &[]);
        // A middle literal's formal intercepts a depth-2 write while the
        // walked function binds nothing.
        assert_names("mid <- function(x) { inner <- function() x <<- TRUE }", &[]);
        // An unrelated formal of the walked function intercepts nothing.
        assert_formal_names("y", "inner <- function() x <<- TRUE", &["x"]);
        // The writing literal's own formal does not intercept: `<<-`
        // skips the writing frame, so the write still targets the
        // definition scope (probe: `inner2 <- function(x) x <<- TRUE`
        // rebinds the file-level `x`).
        assert_names("inner <- function(x) x <<- TRUE", &["x"]);
        // A sibling literal's formal must not leak into a later write:
        // `a` and `b` are side by side, not nested.
        assert_names("a <- function(s) NULL\nb <- function() s <<- TRUE", &["s"]);
    }

    /// A complex target bypasses the intervening-formal rule: R's
    /// complex superassignment fetches the root through the intercepting
    /// formal and modifies it, so a reference-typed root shared with the
    /// definition scope is mutated in place (verified against R:
    /// `outer <- function(env) { inner <- function() env$key <<- TRUE
    /// }; outer(env)()` flips the file-level `env$key`, and the
    /// call-form `class(e2) <<- "foo"` through a formal retags the
    /// file-level environment). The root stays recorded even when a
    /// value-typed root (a list) would in fact only write the formal's
    /// copy -- the conservative side of the split.
    #[test]
    fn complex_targets_bypass_the_interception_rule() {
        assert_formal_names(
            "state",
            "inner <- function() state$key <<- TRUE",
            &["state"],
        );
        assert_formal_names(
            "other",
            "inner <- function() state$key <<- TRUE",
            &["state"],
        );
        assert_formal_names("e2", "inner <- function() class(e2) <<- 'foo'", &["e2"]);
    }

    /// The expression-position twin collects from the same shapes when
    /// the code arrives as one expression (a `local({...})` argument).
    #[test]
    fn collects_from_expression_position() {
        let src = "json <- local({\n  token <- NULL\n  read <- function() token <<- 'EOF'\n})\n";
        let file = crate::tests::parse_file("superassign_expr_test.R", src);
        let [Stmt::Assign { value, .. }] = file.stmts.as_slice() else {
            panic!("test source must be a single assignment");
        };
        let Expr::Call { args, .. } = value else {
            panic!("test source must assign a call");
        };
        let writes = superassignment_writes_in_expr(&args[0].value);
        let expected: HashSet<String> = ["token"].iter().map(|s| s.to_string()).collect();
        assert_eq!(writes.names, expected);
        assert!(!writes.opaque);
    }

    /// The expression-position twin prunes intercepted writes too: the
    /// block itself binds nothing, but a closure defined inside it whose
    /// formal shadows the target keeps the write in that closure's
    /// parent chain inside the block, never the caller's frame.
    #[test]
    fn expression_position_prunes_intercepted_writes() {
        let src = "json <- local({\n  outer <- function(token) {\n    inner <- function() token <<- 'EOF'\n  }\n})\n";
        let file = crate::tests::parse_file("superassign_expr_intercept_test.R", src);
        let [Stmt::Assign { value, .. }] = file.stmts.as_slice() else {
            panic!("test source must be a single assignment");
        };
        let Expr::Call { args, .. } = value else {
            panic!("test source must assign a call");
        };
        let writes = superassignment_writes_in_expr(&args[0].value);
        assert!(writes.names.is_empty(), "{:?}", writes.names);
        assert!(!writes.opaque);
    }
}

/// Pins the traversal shape of [`assigned_names_in_body`] to the
/// hand-rolled walker it replaced: names bound inside braced-block
/// values and `if`-expression branches are locals of the enclosing
/// body (closure-capture and loop-carried-binding candidates), while
/// control tests and unevaluated assignment targets stay pruned.
mod assigned_names_in_body_tests {
    use super::super::*;
    use std::collections::HashSet;

    /// The collection runs on a function body (its callers extract the
    /// body from the literal first), so wrap the test source in one.
    fn assigned(body_src: &str) -> HashSet<String> {
        let src = format!("f <- function() {{\n{body_src}\n}}\n");
        let file = crate::tests::parse_file("assigned_names_test.R", &src);
        let [
            Stmt::Assign {
                value: Expr::Function { body, .. },
                ..
            },
        ] = file.stmts.as_slice()
        else {
            panic!("test source must be a single `f <- function()` assignment");
        };
        assigned_names_in_body(body)
    }

    fn assert_exact(body_src: &str, expected: &[&str]) {
        let found = assigned(body_src);
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(found, expected, "names from body `{body_src}`");
    }

    /// A braced-block value carries statements, so `x` is assigned in
    /// the enclosing body. A wildcard `Expr(_) => Skip` callback arm
    /// pruned it -- the review blocker this pins.
    #[test]
    fn records_names_assigned_inside_braced_block_values() {
        assert_exact("out <- { x <- 1; out }", &["out", "x"]);
    }

    /// `if` in expression position evaluates both branches in the
    /// current environment, so bindings in either branch are locals.
    #[test]
    fn records_names_assigned_inside_if_expression_branches() {
        assert_exact("res <- if (c) a else { b <- 1 }", &["res", "b"]);
    }

    /// Negative controls: the `for` iterator is a control test and the
    /// `if`-expression condition is not walked, so assignments nested
    /// there are not recorded even though R evaluates the test.
    #[test]
    fn does_not_record_control_test_assignments() {
        assert_exact("for (i in g(a <- 1)) print(i)", &["i"]);
        assert_exact("res <- if (mk(w <- 1)) a else b", &["res"]);
    }

    /// Names bound through `<-`/`<<-` in expression position are
    /// recorded, but the left operand subtree is not walked (only the
    /// bound identifier is recorded, matching R's unevaluated target).
    #[test]
    fn records_expression_position_assignment_names_without_walking_lhs() {
        assert_exact("z <- (y <- f(x <- 1))", &["z", "y"]);
    }
}

mod operator_generic_tests {
    use super::super::is_operator_generic;

    /// The negative samples pin `is_operator_generic` to the Arith +
    /// Compare members of `semantic_lists::OPERATORS` (which the
    /// predicate reads directly, so the positive direction is a
    /// containment check against itself): Logic, assignment,
    /// sequence, and access operators are operator symbols for RY010
    /// suppression but never operator generics, `%in%` is a
    /// function-backed infix operator outside both dispatch groups,
    /// and a full method name like `+.foo` is split before this
    /// predicate runs. Reinstating a separate hardcoded symbol set
    /// here fails this test.
    #[test]
    fn non_dispatch_operators_are_not_operator_generics() {
        for non_generic in [
            "&", "|", "&&", "||", "!", ":", "<-", "<<-", "=", "~", "$", "@", "?", "%in%", "+.foo",
        ] {
            assert!(
                !is_operator_generic(non_generic),
                "{non_generic:?} is not an Arith/Compare operator and must not be recognized"
            );
        }
    }
}

mod method_lookup_tests {
    use super::super::*;

    #[test]
    fn an_unnamed_class_slot_may_have_a_method() {
        let checker = Checker::new("t.R");
        let scope = Scope::default();
        let partial = ClassVector {
            names: [Some(Arc::from("Date")), None, None, None],
            len: 2,
            known: true,
            guarded: false,
            openness: ry_core::types::ClassOpenness::Exact,
            storage_proxy: false,
            s4_instance: None,
        };
        assert!(checker.class_may_have_method("$", &partial, &scope));
        assert!(!checker.class_may_have_method("$", &ClassVector::single("Date"), &scope));
    }
}
