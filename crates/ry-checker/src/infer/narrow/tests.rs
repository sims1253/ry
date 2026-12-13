use super::*;

#[test]
fn an_unnamed_tested_class_does_not_prove_the_class_test() {
    let scope = Scope::default();
    let date = RType::scalar(Mode::Double).with_class(ClassVector::single("Date"));
    let target = |class: ClassVector| RType::unknown().with_class(class);
    assert!(proven_class_guard(
        &scope,
        "x",
        &date,
        &target(ClassVector::single("Date"))
    ));
    let partial = ClassVector {
        names: [Some(Arc::from("Date")), None, None, None],
        len: 2,
        known: true,
        guarded: false,
        openness: ry_core::types::ClassOpenness::Exact,
        storage_proxy: false,
        s4_instance: None,
    };
    assert!(!proven_class_guard(&scope, "x", &date, &target(partial)));
}

#[test]
fn class_carrying_predicate_targets_do_not_degrade_the_rejected_branch() {
    // `is.data.frame` narrows to list + "data.frame": its false path
    // rejects the class claim, not the list mode, so the recorded type
    // must survive the rejected branch untouched even when the mode
    // alone would match.
    let mut scope = Scope::default();
    scope.insert_parameter_default("x", RType::scalar(Mode::List));
    apply_single_narrowing_branch(
        &mut scope,
        &Narrowing::Positive {
            var: "x".into(),
            target: RType::scalar(Mode::List).with_class(ClassVector::single("data.frame")),
        },
        NarrowingBranch::Else,
    );
    assert_eq!(
        scope.get("x"),
        Some(&RType::scalar(Mode::List)),
        "a classed predicate must not degrade the default-parameter type"
    );
}

#[test]
fn exactly_tested_family_covers_groups_but_not_mixed_unions() {
    let character = RType::scalar(Mode::Character);
    let numeric = RType::scalar(Mode::Integer).join(RType::scalar(Mode::Double));
    let mixed = RType::scalar(Mode::Character).join(RType::scalar(Mode::Integer));
    // Single-mode predicate over the same mode.
    assert!(type_is_exactly_tested_family(&character, &character));
    // Group predicate over both member modes.
    assert!(type_is_exactly_tested_family(&numeric, &numeric));
    assert!(type_is_exactly_tested_family(
        &RType::scalar(Mode::Integer),
        &numeric
    ));
    // A mixed union survives the false path of a single-mode or group
    // predicate, so it is not "exactly tested".
    assert!(!type_is_exactly_tested_family(&mixed, &character));
    assert!(!type_is_exactly_tested_family(&mixed, &numeric));
    // A mode outside the tested family is not excluded.
    assert!(!type_is_exactly_tested_family(
        &RType::scalar(Mode::List),
        &character
    ));
}

#[test]
fn positive_and_negated_guards_on_a_disjoint_union_give_unknown() {
    let original = RType::union(Arc::from([
        RType::scalar(Mode::Integer),
        RType::scalar(Mode::Character),
    ]));
    let mut positive = Scope::default();
    positive.insert("x", original.clone());
    let mut negative = positive.clone();
    let target = RType::scalar(Mode::Double);
    // No member is a double, so neither passing path keeps the stale
    // union or installs the tested type (#752).
    assert_eq!(
        apply_single_narrowing_branch(
            &mut positive,
            &Narrowing::Positive {
                var: "x".into(),
                target: target.clone(),
            },
            NarrowingBranch::Then,
        ),
        Some("x")
    );
    assert_eq!(positive.get("x"), Some(&RType::unknown()));
    assert_eq!(
        apply_single_narrowing_branch(
            &mut negative,
            &Narrowing::Negative {
                var: "x".into(),
                target: target.clone(),
            },
            NarrowingBranch::Else,
        ),
        Some("x")
    );
    assert_eq!(negative.get("x"), Some(&RType::unknown()));
}

#[test]
fn in_place_narrowing_preserves_parameter_and_scope_metadata() {
    let mut scope = Scope::default().with_unknown_data_mask();
    scope.mark_search_path_unknown();
    scope.insert_parameter_default("x", RType::scalar(Mode::Null));
    scope.mark_list_origin("x");
    scope.set_function_alias("x", "base::identity".into());
    scope.mark_lexical_function("x", Span::default());
    scope.insert_parameter("untouched", RType::scalar(Mode::Integer));
    scope.set_function_alias("untouched", "other".into());
    scope.mark_lexical_function("untouched", Span::default());
    scope.tidy_injection = Some(InjectionMode::Full);
    apply_single_narrowing_branch(
        &mut scope,
        &Narrowing::Positive {
            var: "x".into(),
            target: RType::scalar(Mode::Double),
        },
        NarrowingBranch::Then,
    );
    assert_eq!(scope.get("x").map(|ty| ty.mode), Some(Mode::Double));
    assert!(scope.is_parameter("x") && scope.is_default_parameter("x"));
    assert!(scope.has_list_origin("x") && scope.narrowed_bindings.contains("x"));
    assert!(scope.function_alias("x").is_none() && !scope.is_lexical_function("x"));
    assert_eq!(
        scope.get("untouched").map(|ty| ty.mode),
        Some(Mode::Integer)
    );
    assert!(scope.is_parameter("untouched") && scope.is_lexical_function("untouched"));
    assert_eq!(scope.function_alias("untouched"), Some("other"));
    assert!(scope.data_mask_unknown && scope.search_path_unknown);
    assert_eq!(scope.tidy_injection, Some(InjectionMode::Full));
    assert!(!scope.unreachable);
}

#[test]
fn selected_scalar_guard_distinguishes_null_locals_from_defaults() {
    for default_parameter in [false, true] {
        let mut scope = Scope::default();
        if default_parameter {
            scope.insert_parameter_default("x", RType::scalar(Mode::Null));
        } else {
            scope.insert("x", RType::scalar(Mode::Null));
        }
        let narrowing = Narrowing::ScalarElse {
            var: "x".into(),
            target: None,
        };
        assert_eq!(
            apply_single_narrowing_branch(&mut scope, &narrowing, NarrowingBranch::Then),
            None
        );
        assert!(!scope.unreachable);
        let changed = apply_single_narrowing_branch(&mut scope, &narrowing, NarrowingBranch::Else);
        assert_eq!(changed, default_parameter.then_some("x"));
        assert_eq!(scope.unreachable, !default_parameter);
        assert_eq!(
            scope.get("x").map(|ty| ty.mode),
            Some(if default_parameter {
                Mode::Opaque
            } else {
                Mode::Null
            })
        );
        if default_parameter {
            assert_eq!(scope.get("x").map(|ty| ty.length), Some(Length::One));
            assert!(scope.is_parameter("x") && scope.is_default_parameter("x"));
        }
    }
}
