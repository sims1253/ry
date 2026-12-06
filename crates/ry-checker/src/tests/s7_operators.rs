use super::*;

fn arithmetic_lines(diags: &[Diagnostic]) -> Vec<usize> {
    diags
        .iter()
        .filter(|d| d.code == "RY040")
        .map(|d| d.span.line)
        .collect()
}

#[test]
fn s7_operator_signatures_screen_only_matching_operands() {
    // S3 descriptor matches plain S3 objects; S7 new_class requires an S7
    // instance (carrying `S7_object` or created via the S7 constructor), never
    // a plain `structure(..., class = "widget")`.
    let cases = [
        ("new_S3_class", "structure('x', class = 'widget')"),
        (
            "new_class",
            "structure('x', class = c('widget', 'S7_object'))",
        ),
    ];
    for (constructor, instance) in cases {
        let source = format!(
            "class_widget <- S7::{constructor}('widget')\n\
             S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) identity\n\
             x <- {instance}\n\
             y <- structure('y', class = 'other')\n\
             result <- x + 1\n\
             empty <- x + NULL\n\
             x * 1\n\
             y + 1\n\
             'x' + 1\n\
             1 + x\n"
        );
        let (diags, scope) = check_with_scope(&source);
        assert_eq!(
            arithmetic_lines(&diags),
            [6, 7, 8, 9],
            "{constructor}: {diags:?}"
        );
        for binding in ["result", "empty"] {
            let ty = scope.get(binding).unwrap();
            assert!(ty.mode.is_unknown(), "{binding}: {ty:?}");
            assert!(
                !ty.value_facts.non_function,
                "S7 methods may return a function: {ty:?}"
            );
        }
    }

    // S1: `new_class("A")` must NOT suppress RY040 on plain S3 `structure("x", class = "A")`,
    // while a real S7 instance `class_a("x")` succeeds without RY040.
    let s7_vs_s3 = "class_a <- S7::new_class('A', parent = S7::class_character)\n\
                    S7::method(`+`, list(class_a, S7::class_any)) <- function(e1, e2) 1\n\
                    real <- class_a('x')\n\
                    real + 1\n\
                    structure('x', class = 'A') + 1\n";
    assert_eq!(arithmetic_lines(&check(s7_vs_s3)), [4]);
}

#[test]
fn s7_signature_checks_the_other_argument_and_operator() {
    let (diags, scope) = check_with_scope(
        "class_widget <- S7::new_S3_class('widget')\n\
         S7::method(`*`, list(S7::class_character, class_widget)) <- function(e1, e2) 42\n\
         x <- structure('x', class = 'widget')\n\
         result <- 'a' * x\n\
         1 * x\n\
         x * 'a'\n\
         'a' + x\n\
         structure('a', class = 'unrelated') * x\n",
    );
    assert_eq!(arithmetic_lines(&diags), [4, 5, 6, 7], "{diags:?}");
    assert!(scope.get("result").unwrap().mode.is_unknown());
}

#[test]
fn s7_any_does_not_make_classless_arithmetic_dispatch() {
    let diags = check(
        "S7::method(`+`, list(S7::class_any, S7::class_any)) <- function(e1, e2) 1\n\
         'x' + 1\n\
         NULL + 1\n\
         structure(new.env(), class = NULL) + 1\n\
         quote(x) + 1\n",
    );
    assert_eq!(arithmetic_lines(&diags), [1, 2, 3, 4], "{diags:?}");
}

#[test]
fn bare_s7_method_requires_an_import_or_attachment() {
    let source = "class_widget <- S7::new_S3_class('widget')\n\
                  method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                  structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(source)), [2]);
    // Bare `method(...) <- ...` requires `method<-` (not the `method` getter).
    let getter_only = check_with(source, |checker| {
        checker.set_imported_from([("method".into(), "S7".into())].into());
    });
    assert_eq!(arithmetic_lines(&getter_only), [2], "{getter_only:?}");
    let imported = check_with(source, |checker| {
        checker.set_imported_from([("method<-".into(), "S7".into())].into());
    });
    assert!(arithmetic_lines(&imported).is_empty(), "{imported:?}");
    let namespace = check_with(source, |checker| {
        checker.set_package_facts(ry_workspace::PackageFacts {
            namespace_imports: Some([("S7".into(), Default::default())].into()),
            ..Default::default()
        });
    });
    assert!(arithmetic_lines(&namespace).is_empty(), "{namespace:?}");
    let configured = check_with(source, |checker| {
        checker.set_loaded(["S7".into()].into());
    });
    assert!(arithmetic_lines(&configured).is_empty(), "{configured:?}");
    let attached = check(&format!("library(S7)\n{source}"));
    assert!(arithmetic_lines(&attached).is_empty(), "{attached:?}");
    let masked = check_with(
        &format!("`method<-` <- function(...) NULL\n{source}"),
        |checker| {
            checker.set_imported_from([("method<-".into(), "S7".into())].into());
        },
    );
    assert_eq!(arithmetic_lines(&masked), [3], "{masked:?}");
    let excluded = check_with(source, |checker| {
        checker.set_package_facts(ry_workspace::PackageFacts {
            namespace_imports: Some([("S7".into(), ["method<-".into()].into())].into()),
            ..Default::default()
        });
    });
    assert_eq!(arithmetic_lines(&excluded), [2], "{excluded:?}");
}

#[test]
fn other_packages_and_quoted_s7_registrations_do_not_screen_arithmetic() {
    for registration in [
        "other::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1",
        "quote(S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1)",
    ] {
        let source = format!(
            "class_widget <- S7::new_S3_class('widget')\n{registration}\nstructure('x', class = 'widget') + 1\n"
        );
        assert_eq!(arithmetic_lines(&check(&source)), [2], "{registration}");
    }
}

#[test]
fn s7_unary_operator_registration_is_separate_from_binary_signature() {
    let (diags, scope) = check_with_scope(
        "class_widget <- S7::new_S3_class('widget')\n\
         S7::method(`-`, list(class_widget, S7::class_missing)) <- function(e1, e2) 1\n\
         x <- structure('x', class = 'widget')\n\
         result <- -x\n\
         x - 1\n",
    );
    assert!(scope.get("result").unwrap().mode.is_unknown());
    assert!(diags.iter().all(|d| d.code != "RY020"), "{diags:?}");
    assert_eq!(arithmetic_lines(&diags), [4], "{diags:?}");
}

#[test]
fn s7_registrations_cover_arithmetic_symbols_without_hiding_primitive_errors() {
    for operator in ["+", "-", "*", "/", "^", "%%", "%/%"] {
        let source = format!(
            "class_widget <- S7::new_S3_class('widget')\n\
             S7::method(`{operator}`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
             result <- structure('x', class = 'widget') {operator} 1\n\
             structure('x', class = 'other') {operator} 1\n\
             'x' {operator} 1\n"
        );
        let (diags, scope) = check_with_scope(&source);
        assert_eq!(arithmetic_lines(&diags), [3, 4], "{operator}: {diags:?}");
        assert!(scope.get("result").unwrap().mode.is_unknown());
    }
}

#[test]
fn s7_package_class_names_do_not_match_unqualified_s3_classes() {
    let (diags, scope) = check_with_scope(
        "class_widget <- S7::new_class('widget', package = 'fixture')\n\
         S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
         result <- structure('x', class = c('fixture::widget', 'S7_object')) + 1\n\
         structure('x', class = 'fixture::widget') + 1\n\
         structure('x', class = 'widget') + 1\n\
         structure('x', class = c('fixture::other', 'S7_object')) + 1\n",
    );
    assert!(scope.get("result").unwrap().mode.is_unknown());
    assert_eq!(arithmetic_lines(&diags), [3, 4, 5], "{diags:?}");
}

#[test]
fn s7_registration_matches_named_setter_arguments() {
    let (diags, scope) = check_with_scope(
        "S7::method(generic = `+`, signature = list(S7::new_S3_class('widget'), S7::class_any)) <- function(e1, e2) 1\n\
         result <- structure('x', class = 'widget') + 1\n\
         structure('x', class = 'other') + 1\n",
    );
    assert!(scope.get("result").unwrap().mode.is_unknown());
    assert_eq!(arithmetic_lines(&diags), [2], "{diags:?}");
}

#[test]
fn s7_builtin_signature_may_match_one_union_member() {
    let diags = check(
        "class_widget <- S7::new_S3_class('widget')\n\
         S7::method(`*`, list(S7::class_character, class_widget)) <- function(e1, e2) 1\n\
         f <- function(flag) {\n\
           left <- if (flag) 'x' else list(1)\n\
           left * structure('x', class = 'widget')\n\
         }\n",
    );
    assert!(arithmetic_lines(&diags).is_empty(), "{diags:?}");
}

#[test]
fn s7_uncalled_function_and_null_removal_do_not_screen_arithmetic() {
    // Uncalled function, quoted call, or call inside an uncalled wrapper does not execute.
    for dead_setup in [
        "unused <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }",
        "register_ops <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\nquote(register_ops())",
        "register_ops <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\nwrapper <- function() register_ops()",
    ] {
        let src = format!(
            "class_widget <- S7::new_S3_class('widget')\n{dead_setup}\nstructure('x', class = 'widget') + 1\n"
        );
        let expected_line = src.lines().count() - 1;
        assert_eq!(arithmetic_lines(&check(&src)), [expected_line], "{src}");
    }

    // Called helper (direct or transitive) runs at top level.
    for setup in [
        "register <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\nregister()",
        "register <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\nboot <- function() register()\nboot()",
    ] {
        let src = format!(
            "class_widget <- S7::new_S3_class('widget')\n{setup}\nstructure('x', class = 'widget') + 1\n"
        );
        assert!(arithmetic_lines(&check(&src)).is_empty(), "{src}");
    }

    // `.onLoad` runs after top-level source evaluation: function bodies see its
    // registration, while top-level arithmetic still reports RY040.
    let onload_src = "class_widget <- S7::new_S3_class('widget')\n\
                      .onLoad <- function(lib, pkg) { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
                      use_after_load <- function() structure('x', class = 'widget') + 1\n\
                      structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(onload_src)), [3]);

    // Unconditional removal with `<- NULL` applies only to uses after the removal.
    let removed_after_use = "class_widget <- S7::new_S3_class('widget')\n\
                             S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                             structure('x', class = 'widget') + 1\n\
                             S7::method(`+`, list(class_widget, S7::class_any)) <- NULL\n\
                             structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(removed_after_use)), [4]);

    // Removing one member of an expanded union signature keeps the remaining member active.
    let partial_remove = "class_widget <- S7::new_S3_class('widget')\n\
                          S7::method(`+`, list(class_widget, S7::class_numeric)) <- function(e1, e2) 1\n\
                          S7::method(`+`, list(class_widget, S7::class_integer)) <- NULL\n\
                          w <- structure('x', class = 'widget')\n\
                          w + 1L\n\
                          w + 1.5\n";
    assert_eq!(arithmetic_lines(&check(partial_remove)), [4]);

    // Self-referential union rebinding must not overflow the stack during add/remove.
    let self_union = "U <- S7::new_union(U, S7::class_double)\n\
                      S7::method(`+`, list(U, S7::class_any)) <- function(e1, e2) 1\n\
                      S7::method(`+`, list(U, S7::class_any)) <- NULL\n\
                      'a' + 1\n";
    assert_eq!(arithmetic_lines(&check(self_union)), [3]);

    // Conditional removal leaves the registration possibly active.
    let cond_removed = "class_widget <- S7::new_S3_class('widget')\n\
                        S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                        if (flag) S7::method(`+`, list(class_widget, S7::class_any)) <- NULL\n\
                        structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(cond_removed)).is_empty());
}

#[test]
fn s7_bridge_and_class_vector_do_not_admit_unbridged_s3_or_quote() {
    // Neither `'a'` nor `structure(1, class = 'unrelated')` has an S7 operator bridge.
    let unbridged = "S7::method(`+`, list(S7::class_character, S7::class_any)) <- function(e1, e2) 1\n\
                     'a' + structure(1, class = 'unrelated')\n\
                     'a' + structure(1, class = c('foo', 'S7_object'))\n";
    assert_eq!(arithmetic_lines(&check(unbridged)), [1]);

    // `S7::class_vector` includes `expression`, not `quote(y)` symbols/calls.
    let file = parse_file(
        "test.R",
        "class_widget <- S7::new_S3_class('widget')\n\
         S7::method(`+`, list(S7::class_vector, class_widget)) <- function(e1, e2) 1\n",
    );
    let mut checker = Checker::new("test.R");
    checker.collect_fns(&file.stmts);
    let widget = RType::scalar(Mode::Character).with_class(ClassVector::single("widget"));
    let sym = RType::scalar(Mode::Language);
    let expr_val = RType::unknown();
    let list_val = RType::new(Mode::List, Length::One);
    let after_registration = Span {
        start: usize::MAX,
        end: usize::MAX,
        line: 0,
        col: 0,
    };
    assert!(checker.s7_signature_contains_expression("+"));
    assert!(!checker.s7_operator_may_dispatch("+", &[&sym, &widget], after_registration));
    assert!(checker.s7_operator_may_dispatch("+", &[&expr_val, &widget], after_registration));
    assert!(checker.s7_operator_may_dispatch("+", &[&list_val, &widget], after_registration));
}

#[test]
fn s7_union_operand_checks_object_and_signature_on_same_member() {
    // Positive: classed `widget` branch satisfies both object check and signature.
    let positive = "class_widget <- S7::new_S3_class('widget')\n\
                    S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                    f <- function(flag) {\n\
                      x <- if (flag) structure('x', class = 'widget') else list()\n\
                      x + 1\n\
                    }\n";
    assert!(arithmetic_lines(&check(positive)).is_empty());

    // Negative: neither member satisfies both object eligibility and `class_character`.
    let negative = "S7::method(`+`, list(S7::class_character, S7::class_any)) <- function(e1, e2) 1\n\
                    f <- function(flag) {\n\
                      x <- if (flag) structure('x', class = 'other') else 'a'\n\
                      x + 1\n\
                    }\n";
    assert_eq!(arithmetic_lines(&check(negative)), [3]);
}

#[test]
fn s7_class_unions_and_builtin_unions_match_exact_members() {
    let inline_union = "class_widget <- S7::new_S3_class('widget')\n\
                        S7::method(`*`, list(S7::new_union(S7::class_character, S7::class_list), class_widget)) <- function(e1, e2) 1\n\
                        w <- structure('x', class = 'widget')\n\
                        'a' * w\n\
                        list(1) * w\n\
                        1 * w\n";
    assert_eq!(arithmetic_lines(&check(inline_union)), [5]);

    let numeric_union = "class_widget <- S7::new_S3_class('widget')\n\
                         S7::method(`+`, list(S7::class_numeric, class_widget)) <- function(e1, e2) 1\n\
                         w <- structure('x', class = 'widget')\n\
                         1L + w\n\
                         1.5 + w\n\
                         'a' + w\n";
    assert_eq!(arithmetic_lines(&check(numeric_union)), [5]);
}

#[test]
fn specific_s3_operator_method_takes_precedence_over_s7_bridge() {
    let src = "class_widget <- S7::new_S3_class('widget')\n\
               S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
               `+.widget` <- function(e1, e2) 'str'\n\
               x <- structure('x', class = 'widget')\n\
               (x + 1) + 1\n";
    assert_eq!(arithmetic_lines(&check(src)), [4]);
}

#[test]
fn s7_direct_method_setter_and_base_qualified_generic_register_operator() {
    let src = "class_widget <- S7::new_S3_class('widget')\n\
               S7::`method<-`(base::`+`, list(class_widget, S7::class_any), function(e1, e2) 1)\n\
               structure('x', class = 'widget') + 1\n\
               structure('x', class = 'other') + 1\n";
    assert_eq!(arithmetic_lines(&check(src)), [3]);
}

#[test]
fn s7_r3_regressions_source_order_bridges_rebinding_unions_and_long_or_chains() {
    // S10: A 12,000-term `x | x | ...` assignment in a non-S7 file must not overflow the stack.
    let mut long_or = String::from("x <- TRUE\nanswer <- x");
    for _ in 0..12_000 {
        long_or.push_str(" | x");
    }
    long_or.push('\n');
    assert!(arithmetic_lines(&check(&long_or)).is_empty());

    // S2: Calling a wrapper that only returns a closure does not activate the registrar inside it.
    let returned_closure = "class_widget <- S7::new_S3_class('widget')\n\
                            register_ops <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
                            wrapper <- function() function() register_ops()\n\
                            wrapper()\n\
                            structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(returned_closure)), [4]);

    // S11: `register -> remove -> use -> re-register` flags the intervening use,
    // and top-level removal removes methods installed by an earlier registrar call.
    let reregister = "class_widget <- S7::new_S3_class('widget')\n\
                      S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                      structure('x', class = 'widget') + 1\n\
                      S7::method(`+`, list(class_widget, S7::class_any)) <- NULL\n\
                      structure('x', class = 'widget') + 1\n\
                      S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1\n\
                      structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(reregister)), [4]);

    let remove_called_registrar = "class_widget <- S7::new_S3_class('widget')\n\
         register_ops <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         register_ops()\n\
         structure('x', class = 'widget') + 1\n\
         S7::method(`+`, list(class_widget, S7::class_any)) <- NULL\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(remove_called_registrar)), [5]);

    // S12: Installing and removing `*` for an S3 class leaves its S7 Ops bridge installed in S7 1.0.0.
    let persisted_bridge = "S7::method(`*`, list(S7::new_S3_class('widget'), S7::class_any)) <- function(e1, e2) 1\n\
         S7::method(`*`, list(S7::new_S3_class('widget'), S7::class_any)) <- NULL\n\
         S7::method(`+`, list(S7::class_character, S7::class_any)) <- function(e1, e2) 1\n\
         'x' + structure(1, class = 'widget')\n\
         'x' + structure(1, class = 'unrelated')\n";
    assert_eq!(arithmetic_lines(&check(persisted_bridge)), [4]);

    // S13: Rebinding `U` after registration/removal must not defeat earlier union expansion.
    let rebind_after_remove = "W <- S7::new_S3_class('widget')\n\
         U <- S7::class_numeric\n\
         S7::method(`+`, list(W, U)) <- function(e1, e2) 1\n\
         S7::method(`+`, list(W, S7::class_integer)) <- NULL\n\
         U <- S7::class_vector\n\
         w <- structure('x', class = 'widget')\n\
         w + 1L\n\
         w + 1.5\n";
    assert_eq!(arithmetic_lines(&check(rebind_after_remove)), [6]);

    // S14: A union with 33 distinct classes must not silently drop member 33 during expansion.
    let mut union_33 = String::new();
    let mut names = Vec::new();
    for i in 1..=33 {
        union_33.push_str(&format!("c{i} <- S7::new_S3_class('cls_{i}')\n"));
        names.push(format!("c{i}"));
    }
    union_33.push_str(&format!("U <- S7::new_union({})\n", names.join(", ")));
    union_33.push_str("S7::method(`+`, list(U, S7::class_any)) <- function(e1, e2) 1\n");
    union_33.push_str("structure('x', class = 'cls_33') + 1\n");
    union_33.push_str("structure('x', class = 'cls_other') + 1\n");
    let expected_last_line = union_33.lines().count() - 1;
    assert_eq!(arithmetic_lines(&check(&union_33)), [expected_last_line]);
}

#[test]
fn s7_r4_regressions_return_closure_lexical_scope_operand_eval_aliases_and_union_removal() {
    // S16: `return(function() install())` only returns the closure; it does not call `install`.
    let explicit_return_closure = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         wrapper <- function() { return(function() install()) }\n\
         wrapper()\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(explicit_return_closure)), [4]);

    // S17: Nested lexical lookup finds sibling registrars and respects local shadowing.
    let sibling_registrar = "class_widget <- S7::new_S3_class('widget')\n\
         outer <- function() {\n\
           install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
           helper <- function() install()\n\
           helper()\n\
         }\n\
         outer()\n\
         structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(sibling_registrar)).is_empty());

    let shadowed_global = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         outer <- function() {\n\
           install <- function() NULL\n\
           install()\n\
         }\n\
         outer()\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(shadowed_global)), [7]);

    // S18: Registration inside an operand block runs before `+` dispatches.
    let operand_eval = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         structure('x', class = 'widget') + { install(); 1 }\n";
    assert!(arithmetic_lines(&check(operand_eval)).is_empty());

    // S19: Class aliases (`old <- W`) and deferred registrars capture the binding visible at registration.
    let alias_binding = "W <- S7::new_S3_class('widget')\n\
         old <- W\n\
         S7::method(`+`, list(old, S7::class_any)) <- function(e1, e2) 1\n\
         structure('x', class = 'widget') + 1\n\
         structure('x', class = 'other') + 1\n";
    assert_eq!(arithmetic_lines(&check(alias_binding)), [4]);

    let deferred_rebind = "W <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1 }\n\
         install()\n\
         S7::method(`+`, list(W, S7::class_any)) <- NULL\n\
         W <- S7::new_S3_class('other')\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(deferred_rebind)), [5]);

    // S20: Removing member 33 from an unexpanded 33-class union rejects cls_33 while keeping cls_32.
    let mut union_33_remove = String::new();
    let mut names = Vec::new();
    for i in 1..=33 {
        union_33_remove.push_str(&format!("c{i} <- S7::new_S3_class('cls_{i}')\n"));
        names.push(format!("c{i}"));
    }
    union_33_remove.push_str(&format!("U <- S7::new_union({})\n", names.join(", ")));
    union_33_remove.push_str("S7::method(`+`, list(U, S7::class_any)) <- function(e1, e2) 1\n");
    union_33_remove.push_str("S7::method(`+`, list(c33, S7::class_any)) <- NULL\n");
    union_33_remove.push_str("structure('x', class = 'cls_32') + 1\n");
    union_33_remove.push_str("structure('x', class = 'cls_33') + 1\n");
    let expected_removed_line = union_33_remove.lines().count() - 1;
    assert_eq!(
        arithmetic_lines(&check(&union_33_remove)),
        [expected_removed_line]
    );

    // S22: Repeated `U <- S7::new_union(U, S7::class_logical)` flattens instead of exceeding depth cap.
    let mut repeated = String::from("W <- S7::new_S3_class('widget')\nU <- S7::class_double\n");
    for _ in 0..12 {
        repeated.push_str("U <- S7::new_union(U, S7::class_logical)\n");
    }
    repeated.push_str("S7::method(`+`, list(W, U)) <- function(e1, e2) 1\n");
    repeated.push_str("w <- structure('x', class = 'widget')\n");
    repeated.push_str("w + TRUE\n");
    repeated.push_str("w + 'bad'\n");
    let expected_bad_line = repeated.lines().count() - 1;
    assert_eq!(arithmetic_lines(&check(&repeated)), [expected_bad_line]);
}

#[test]
fn s7_r5_regressions_execution_order_setter_eval_large_subset_and_multiclass_operands() {
    // S17: Execution-order shadowing and non-function assignments do not block outer registrars.
    let call_before_shadow = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         outer <- function() {\n\
           install()\n\
           install <- function() NULL\n\
         }\n\
         outer()\n\
         structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(call_before_shadow)).is_empty());

    let non_function_shadow = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         outer <- function() {\n\
           install <- NULL\n\
           install()\n\
         }\n\
         outer()\n\
         structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(non_function_shadow)).is_empty());

    // S25: Direct `method<-` activates only after its value block finishes evaluating.
    let eval_in_setter = "W <- S7::new_S3_class('widget')\n\
         w <- structure('x', class = 'widget')\n\
         S7::`method<-`(`+`, list(W, S7::class_any), { w + 1; function(e1, e2) 1 })\n\
         w + 1\n";
    assert_eq!(arithmetic_lines(&check(eval_in_setter)), [2]);

    // S20 + S27: Removing a 33-class union subset from a 34-class union rejects cls_33,
    // keeps cls_34 active, and lets multi-class c('cls_33', 'cls_34') dispatch via cls_34.
    let mut union_34 = String::new();
    let mut names_33 = Vec::new();
    let mut names_34 = Vec::new();
    for i in 1..=34 {
        union_34.push_str(&format!("c{i} <- S7::new_S3_class('cls_{i}')\n"));
        if i <= 33 {
            names_33.push(format!("c{i}"));
        }
        names_34.push(format!("c{i}"));
    }
    union_34.push_str(&format!("U33 <- S7::new_union({})\n", names_33.join(", ")));
    union_34.push_str(&format!("U34 <- S7::new_union({})\n", names_34.join(", ")));
    union_34.push_str("S7::method(`+`, list(U34, S7::class_any)) <- function(e1, e2) 1\n");
    union_34.push_str("S7::method(`+`, list(U33, S7::class_any)) <- NULL\n");
    union_34.push_str("structure('x', class = 'cls_34') + 1\n");
    union_34.push_str("structure('x', class = c('cls_33', 'cls_34')) + 1\n");
    union_34.push_str("structure('x', class = 'cls_33') + 1\n");
    let expected_rejected_line = union_34.lines().count() - 1;
    assert_eq!(
        arithmetic_lines(&check(&union_34)),
        [expected_rejected_line]
    );

    // S28: A user-defined `invisible <- function(f) f()` invokes its closure argument.
    let custom_invisible = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         invisible <- function(f) f()\n\
         invisible(function() install())\n\
         structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(custom_invisible)).is_empty());

    // S24: Many `v <- lhs | rhs` + `print(v)` calls in a non-S7 script stay fast and small.
    let mut non_s7 = String::from("a <- TRUE\nb <- FALSE\n");
    for i in 0..500 {
        non_s7.push_str(&format!("v{i} <- a | b\nprint(v{i})\n"));
    }
    assert!(arithmetic_lines(&check(&non_s7)).is_empty());

    // S17: Overwriting a local registrar with `NULL` removes it from `defined_fns` too.
    let overwritten_local_registrar = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() NULL\n\
         outer <- function() {\n\
           install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
           install <- NULL\n\
           install()\n\
         }\n\
         outer()\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(overwritten_local_registrar)), [8]);

    // S28: A later `invisible <- function(f) f()` does not affect an earlier base `invisible()` call.
    let later_invisible_shadow = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1 }\n\
         wrapper <- function() {\n\
           res <- invisible(function() install())\n\
           invisible <- function(f) f()\n\
           res\n\
         }\n\
         wrapper()\n\
         structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(later_invisible_shadow)), [8]);

    // S30: `w + install()` shares its end offset with `install()`, which runs before `+` dispatches.
    let shared_end_operand_call = "class_widget <- S7::new_S3_class('widget')\n\
         install <- function() { S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) 1; 1 }\n\
         w <- structure('x', class = 'widget')\n\
         w + install()\n";
    assert!(arithmetic_lines(&check(shared_end_operand_call)).is_empty());
}

#[test]
fn s7_coderabbit_regressions_dispatch_facts_helpers_returns_and_scoping() {
    // 1. Binary `+` S7 registration must not suppress non-function fact (RY070) for unary `+mu`.
    let unary_non_fn = "W <- S7::new_S3_class('widget')\n\
                        S7::method(`+`, list(W, S7::class_double)) <- function(e1, e2) identity\n\
                        g <- function(mu) { v <- +mu; v(mu) }\n";
    let diags = check(unary_non_fn);
    assert!(
        diags.iter().any(|d| d.code == "RY070"),
        "expected RY070 for non-matching unary `+`, got {diags:?}"
    );

    // 2. Unary S7 method on a data.frame subclass takes precedence over Ops.data.frame.
    let df_subclass_unary = "W <- S7::new_S3_class('widget')\n\
                             S7::method(`-`, list(W, S7::class_missing)) <- function(e1, e2) 'str'\n\
                             df <- structure(data.frame(a = 1), class = c('widget', 'data.frame'))\n\
                             out <- -df\n";
    let (_, scope) = check_with_scope(df_subclass_unary);
    assert!(scope.get("out").unwrap().mode.is_unknown());

    // 3. A later top-level removal must not suppress dispatch inside an earlier function call.
    let call_before_remove = "W <- S7::new_S3_class('widget')\n\
                              S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n\
                              f <- function(x) x + 1\n\
                              f(structure('x', class = 'widget'))\n\
                              S7::method(`+`, list(W, S7::class_any)) <- NULL\n";
    assert!(arithmetic_lines(&check(call_before_remove)).is_empty());

    // 4. `base::identity(1)` does not activate a local `identity` registrar.
    let qualified_other_pkg = "W <- S7::new_S3_class('widget')\n\
                               identity <- function(x) { S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1; x }\n\
                               base::identity(1)\n\
                               structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(qualified_other_pkg)), [3]);

    // 5. Unconditional removal inside a called helper replays at the call site; uncalled does not.
    let helper_uninstall = "W <- S7::new_S3_class('widget')\n\
                            S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n\
                            uninstall <- function() { S7::method(`+`, list(W, S7::class_any)) <- NULL }\n\
                            uninstall()\n\
                            structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(helper_uninstall)), [4]);

    let uncalled_uninstall = "W <- S7::new_S3_class('widget')\n\
                              S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n\
                              uninstall <- function() { S7::method(`+`, list(W, S7::class_any)) <- NULL }\n\
                              structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(uncalled_uninstall)).is_empty());

    // 6. Registrations after an unconditional `base::return(NULL)` are unreachable.
    let after_return = "W <- S7::new_S3_class('widget')\n\
                        install <- function() {\n\
                          base::return(NULL)\n\
                          S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n\
                        }\n\
                        install()\n\
                        structure('x', class = 'widget') + 1\n";
    assert_eq!(arithmetic_lines(&check(after_return)), [6]);

    // 7. A registrar's local class binding shadows the global class binding of the same name.
    let local_class_shadow = "W <- S7::new_S3_class('other')\n\
                              install <- function() {\n\
                                W <- S7::new_S3_class('widget')\n\
                                S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1\n\
                              }\n\
                              install()\n\
                              structure('x', class = 'widget') + 1\n\
                              structure('x', class = 'other') + 1\n";
    assert_eq!(arithmetic_lines(&check(local_class_shadow)), [7]);

    // 8. A conditional non-function overwrite preserves the nested registrar.
    let cond_non_fn_overwrite = "W <- S7::new_S3_class('widget')\n\
                                 run <- function() {\n\
                                   install <- function() { S7::method(`+`, list(W, S7::class_any)) <- function(e1, e2) 1 }\n\
                                   if (FALSE) install <- NULL\n\
                                   install()\n\
                                 }\n\
                                 run()\n\
                                 structure('x', class = 'widget') + 1\n";
    assert!(arithmetic_lines(&check(cond_non_fn_overwrite)).is_empty());
}
