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
    for constructor in ["new_class", "new_S3_class"] {
        let source = format!(
            "class_widget <- S7::{constructor}('widget')\n\
             S7::method(`+`, list(class_widget, S7::class_any)) <- function(e1, e2) identity\n\
             x <- structure('x', class = 'widget')\n\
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
    let imported = check_with(source, |checker| {
        checker.set_imported_from([("method".into(), "S7".into())].into());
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
            checker.set_imported_from([("method".into(), "S7".into())].into());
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
         result <- structure('x', class = 'fixture::widget') + 1\n\
         structure('x', class = 'widget') + 1\n\
         structure('x', class = 'fixture::other') + 1\n",
    );
    assert!(scope.get("result").unwrap().mode.is_unknown());
    assert_eq!(arithmetic_lines(&diags), [3, 4], "{diags:?}");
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
