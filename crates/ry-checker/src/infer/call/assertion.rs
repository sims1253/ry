//! Assertion calls that refine their arguments' bindings.

use super::*;

impl Checker {
    /// The hardcoded `assert_*_scalar` narrowing stage. The stub-assertion
    /// stage below reads the same knowledge from a signature's `assertion`
    /// field. The two sites are duplicates by necessity: no stub declares
    /// the `assert_*_scalar` helpers yet. Folding them into the stubs is
    /// blocked on r-typeshed (issue #41); see `assertion_call_target`.
    pub(super) fn infer_assert_scalar_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        // Qualified `checkmate::assert_*` calls are handled by the provenanced
        // `CheckmateAssert` stage below with full `add`/`null.ok`/`na.ok` guards.
        if crate::resolve::split_qualified(semantic_name).is_some() {
            return None;
        }
        let bare = semantic_argument_name(semantic_name);
        let target = assertion_call_target(bare)?;
        if let Some(Expr::Ident { name: var, .. }) = args.first().map(|a| &a.value) {
            let preserved_origin = scope.value_origin(var).cloned();
            scope.insert(var.clone(), target);
            if let Some(origin) = preserved_origin {
                scope.set_value_origin(var.clone(), origin);
            }
        }
        Some(RType::new(Mode::Null, Length::Zero))
    }

    /// The stub-driven assertion stage: a signature declaring an `assertion`
    /// (or a recognized `checkmate` / `vctrs` assertion stub) narrows its
    /// subject binding, or proves the call unreachable with RY092 when the
    /// actual type is provably rejected. rlang's standalone helpers are
    /// package-local, so package sources need not have a literal `library(rlang)`
    /// call; a local function must carry the same fingerprint.
    pub(super) fn infer_stub_assertion_call(
        &mut self,
        name: &str,
        lookup_name: &str,
        resolution: &CallResolution,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        let locally_shadows_stub = resolution.locally_shadows_stub;
        let resolved_stub = resolution.head.signature();
        let assertion_signature = resolved_stub.or_else(|| {
            (!name.contains("::")
                && (!locally_shadows_stub || resolution.head.user_function().is_some()))
            .then(|| self.package_typeshed("rlang"))
            .flatten()
            .and_then(|typeshed| typeshed.functions.get(lookup_name))
        })?;
        let synthetic_spec: Option<AssertionSpec> = if assertion_signature.assertion.is_some() {
            None
        } else if resolved_stub.is_some() && resolution.head.user_function().is_none() {
            let owner_pkg = crate::resolve::split_qualified(name)
                .map(|(pkg, _)| semantic_argument_name(pkg).to_string())
                .or_else(|| {
                    self.resolve_typeshed_sig_with_package(name)
                        .and_then(|(_, pkg)| pkg.map(str::to_string))
                });
            owner_pkg
                .as_deref()
                .and_then(|pkg| builtin_package_assertion_spec(pkg, lookup_name))
        } else {
            None
        };
        let assertion = assertion_signature
            .assertion
            .as_ref()
            .or(synthetic_spec.as_ref())?;
        if !assertion_is_provenanced(assertion_signature, assertion) {
            return None;
        }
        let is_standalone = matches!(
            assertion.provenance.kind,
            AssertionProvenanceKind::StandaloneTypesCheck
        );
        if is_standalone {
            if !(name.contains("::")
                || !locally_shadows_stub
                || resolution.head.user_function().is_some())
            {
                return None;
            }
            if !resolution.head.user_function().is_none_or(|function| {
                assertion
                    .provenance
                    .fingerprint_params
                    .iter()
                    .all(|fingerprint| {
                        function
                            .params
                            .iter()
                            .any(|param| param.name == *fingerprint)
                    })
            }) {
                return None;
            }
        } else if resolved_stub.is_none() || resolution.head.user_function().is_some() {
            return None;
        }
        let bindings = match_params(&assertion_signature.params, args);
        // Forwarded `...` can supply control arguments (`add`, `null.ok`,
        // `na.ok`, `ptype`, `size`) that suppress throwing or widen the target.
        if !is_standalone && args.iter().any(|argument| self.is_forwarded_dots(argument)) {
            return Some(RType::unknown());
        }
        // Checkmate `add = AssertCollection` collects failures without throwing:
        // when supplied and not literal `NULL`, the call may return normally
        // even when the assertion fails (#1018).
        let collect_param = assertion.collect_param.as_deref().or_else(|| {
            matches!(
                assertion.provenance.kind,
                AssertionProvenanceKind::CheckmateAssert
            )
            .then_some("add")
        });
        if let Some(collect) = collect_param
            && bound_argument_index_matched(&assertion_signature.params, &bindings, collect)
                .is_some_and(|index| !matches!(args[index].value, Expr::Null(_)))
        {
            return Some(RType::unknown());
        }
        let subject_index = bound_argument_index_matched(
            &assertion_signature.params,
            &bindings,
            &assertion.subject_param,
        )?;
        let actual = &resolution.arg_types[subject_index];
        let mut target = if assertion.target.class_openness.is_some() {
            json_rtype_to_rtype(&assertion.target)
        } else {
            guard_target(json_rtype_to_rtype(&assertion.target))
        };
        // `vctrs::vec_assert(x, ptype = ...)`: derive target mode/class from `ptype`.
        if let Some(ptype_param) = assertion.ptype_param.as_deref()
            && let Some(ptype_index) =
                bound_argument_index_matched(&assertion_signature.params, &bindings, ptype_param)
            && !matches!(args[ptype_index].value, Expr::Null(_))
        {
            let ptype = &resolution.arg_types[ptype_index];
            if !ptype.mode.is_unknown() || ptype.class.has_known_class() {
                target = guard_target(RType {
                    length: Length::Unknown,
                    ..ptype.clone()
                });
            }
        }
        // `checkmate::assert_choice(x, choices = ...)`: closed string enum.
        if let Some(choices_param) = assertion.choices_param.as_deref()
            && let Some(choices_index) =
                bound_argument_index_matched(&assertion_signature.params, &bindings, choices_param)
        {
            let choices_ty = &resolution.arg_types[choices_index];
            if choices_ty.mode == Mode::Character {
                let mut choice_target = RType::new(Mode::Character, Length::One);
                if let Some(values) = choices_ty.string_values()
                    && !values.is_empty()
                {
                    choice_target =
                        choice_target.with_string_values(values.iter().map(std::sync::Arc::as_ref));
                }
                target = choice_target;
            }
        }
        // Length / size constraint (`len` in checkmate, `size` in vctrs).
        // In vctrs, `vec_size(x)` counts rows for data frames and first-axis
        // extent for arrays/matrices, so it equals R's `length(x)` only for
        // classless 1D vectors (or when `ptype` already proves one).
        let is_vctrs = matches!(
            assertion.provenance.kind,
            AssertionProvenanceKind::VctrsAssert
        );
        let vctrs_size_is_length = !is_vctrs
            || vctrs_size_equals_r_length(&target)
            || (target.mode.is_unknown()
                && !target.class.has_known_class()
                && vctrs_size_equals_r_length(actual));
        let mut explicit_size: Option<Length> = None;
        if let Some(length_param) = assertion.length_param.as_deref()
            && let Some(len_index) =
                bound_argument_index_matched(&assertion_signature.params, &bindings, length_param)
            && let Some(n) = literal_nonneg_len(&args[len_index].value)
            && vctrs_size_is_length
        {
            let len = match n {
                0 => Length::Zero,
                1 => Length::One,
                k => Length::Known(k),
            };
            explicit_size = Some(len);
            if target.mode.is_unknown() && !target.class.has_known_class() {
                target = RType {
                    length: len,
                    ..actual.clone()
                };
            } else {
                target.length = len;
            }
        } else if matches!(
            assertion.provenance.kind,
            AssertionProvenanceKind::CheckmateAssert
        ) && target.length == Length::Unknown
            && let Some(min_index) =
                bound_argument_index_matched(&assertion_signature.params, &bindings, "min.len")
            && let Some(n) = literal_nonneg_len(&args[min_index].value)
            && n >= 1
        {
            target.length = Length::lower_bound(n);
        }
        // Non-literal opt-ins are conservatively treated like TRUE.
        let mut allows_null = false;
        if let Some(param) = assertion.allow_null_param.as_deref()
            && bound_argument_index_matched(&assertion_signature.params, &bindings, param)
                .is_some_and(|index| !matches!(args[index].value, Expr::Logical(false, _)))
        {
            allows_null = true;
            target = target.join(RType::new(Mode::Null, Length::Zero));
        }
        let is_checkmate = matches!(
            assertion.provenance.kind,
            AssertionProvenanceKind::CheckmateAssert
        );
        let mut checkmate_allows_scalar_na = false;
        if let Some(param) = assertion.allow_na_param.as_deref()
            && bound_argument_index_matched(&assertion_signature.params, &bindings, param)
                .is_some_and(|index| !matches!(args[index].value, Expr::Logical(false, _)))
        {
            if is_checkmate {
                checkmate_allows_scalar_na = true;
            } else {
                target = target.join(RType::scalar(Mode::Logical));
            }
        }
        // Checkmate vector assertions default to `typed.missing = FALSE` and
        // `all.missing = TRUE`, so any all-missing atomic vector (e.g. `NA`,
        // `c(NA_real_, NA_real_)`) passes unless missingness is explicitly
        // disallowed or typed.
        let checkmate_allows_untyped_missing = is_checkmate
            && assertion_signature
                .params
                .iter()
                .any(|p| p.name == "typed.missing")
            && !bound_argument_index_matched(
                &assertion_signature.params,
                &bindings,
                "typed.missing",
            )
            .is_some_and(|index| matches!(args[index].value, Expr::Logical(true, _)))
            && !bound_argument_index_matched(&assertion_signature.params, &bindings, "all.missing")
                .is_some_and(|index| matches!(args[index].value, Expr::Logical(false, _)))
            && !bound_argument_index_matched(&assertion_signature.params, &bindings, "any.missing")
                .is_some_and(|index| matches!(args[index].value, Expr::Logical(false, _)));
        let checkmate_missing_weakens =
            checkmate_allows_untyped_missing || checkmate_allows_scalar_na;
        let actual_may_be_all_missing_atomic = matches!(
            actual.mode,
            Mode::Logical | Mode::Integer | Mode::Double | Mode::Complex | Mode::Character
        ) && !(actual.value_facts.all_values_known
            && !actual.value_facts.prior_na
            && actual.value_facts.new_na == ry_core::types::NewNaProvenance::None);
        let actual_may_be_scalar_na = actual_may_be_all_missing_atomic
            && !lengths_provably_disjoint(actual.length, Length::One);
        let has_constraint = !target.mode.is_unknown()
            || target.class.has_known_class()
            || target.length != Length::Unknown;
        let returns_null = is_standalone
            || (is_vctrs && lookup_name == "vec_check_size")
            || matches!(
                &assertion_signature.return_,
                ry_typeshed::ReturnSpec::Concrete(rt) if rt.mode == "null"
            );
        let params_degraded = assertion_signature.are_params_degraded();
        let return_degraded = assertion_signature.is_return_degraded();
        let var = match &args[subject_index].value {
            Expr::Ident { name: var, .. } => Some(var.as_str()),
            _ => None,
        };
        if is_standalone && var.is_none() {
            return None;
        }
        let mut narrowed_target = false;
        if has_constraint {
            let size_disjoint = explicit_size.is_some_and(|expected_len| {
                !allows_null && lengths_provably_disjoint(actual.length, expected_len)
            });
            let skip_reject_for_missing = (checkmate_allows_untyped_missing
                && actual_may_be_all_missing_atomic)
                || (checkmate_allows_scalar_na && actual_may_be_scalar_na);
            let provably_rejected = !skip_reject_for_missing
                && var.is_none_or(|v| !scope.is_default_parameter(v))
                && (standalone_check_provably_rejects(actual, &target) || size_disjoint);
            if provably_rejected {
                // A stub degraded for version drift (#811) or trust threshold
                // (#994) keeps the assertion's control flow but does not report
                // its parameter target.
                if !params_degraded {
                    let subject_label = var.unwrap_or(&assertion.subject_param);
                    let mut related = Vec::new();
                    if let Some(user_fn) = resolution.head.user_function()
                        && let Some(param_index) = user_fn
                            .params
                            .iter()
                            .position(|p| p.name == assertion.subject_param)
                    {
                        related.push(crate::value_origin::user_param_related(
                            user_fn,
                            param_index,
                            &assertion.subject_param,
                            lookup_name,
                        ));
                    }
                    if let Some(Some(origin)) = resolution.arg_origins.get(subject_index) {
                        origin.push_related(&mut related);
                    }
                    if size_disjoint && !standalone_check_provably_rejects(actual, &target) {
                        self.emit_related(
                            Severity::Error,
                            args[subject_index].span,
                            "RY092",
                            format!(
                                "argument `{subject_label}` to `{lookup_name}` has incompatible length (`{actual}`), expected length {}",
                                explicit_size.map_or("unknown".to_string(), |l| format!("{l:?}"))
                            ),
                            related,
                        );
                    } else {
                        self.emit_related(
                            Severity::Error,
                            args[subject_index].span,
                            "RY092",
                            format!(
                                "argument `{subject_label}` to `{lookup_name}` is `{actual}`, expected {}",
                                expected_type_label(&target)
                            ),
                            related,
                        );
                    }
                }
                scope.unreachable = true;
            } else if let Some(var) = var
                && !checkmate_missing_weakens
            {
                let preserved_origin = scope.value_origin(var).cloned();
                scope.insert(var.to_string(), target.clone());
                if let Some(origin) = preserved_origin {
                    scope.set_value_origin(var.to_string(), origin);
                }
                narrowed_target = true;
            }
        }
        let return_type = if return_degraded {
            RType::unknown()
        } else if returns_null {
            RType::new(Mode::Null, Length::Zero)
        } else if narrowed_target || (has_constraint && !checkmate_missing_weakens) {
            target
        } else {
            actual.clone()
        };
        Some(return_type)
    }

    /// The assertion-predicate stage: `stopifnot(...)` and `assert_that(...)`
    /// narrow the enclosing scope with each predicate's positive-path fact.
    pub(super) fn apply_assertion_predicates(
        &mut self,
        name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) {
        // A qualified call, or an alias such as `stopifnot <- base:::stopifnot`,
        // arrives with its qualified target name; `::` and `:::` agree.
        let name = match crate::resolve::split_qualified(name) {
            Some(("base", "stopifnot")) => "stopifnot",
            Some(("assertthat", "assert_that")) => "assert_that",
            _ => name,
        };
        let assertion_predicates = name == "stopifnot" || name == "assert_that";
        if assertion_predicates {
            for (index, argument) in args.iter().enumerate() {
                // `msg` and stopifnot's `local`/`exprs`/`exprObject` are
                // controls, not predicates.
                if (name.ends_with("assert_that") && argument.name.as_deref() == Some("msg"))
                    || (name == "stopifnot" && !stopifnot_predicate_arg(argument))
                {
                    continue;
                }
                // Arguments run left to right. A later argument that
                // assigns a name voids an earlier predicate's fact about it.
                let mut later_assigned = HashSet::new();
                for later in &args[index + 1..] {
                    binop::collect_condition_assignment_names(&later.value, &mut later_assigned);
                }
                let narrowing = self.extract_branch_narrowing(&argument.value, scope);
                if !narrowing.mentions_any(&later_assigned) {
                    apply_narrowing_branch(scope, &narrowing, NarrowingBranch::Then);
                }
            }
            if name == "stopifnot" {
                self.mark_scalar_assertions(args, scope);
            }
        }
    }
}

fn assertion_is_provenanced(signature: &FunctionSig, assertion: &AssertionSpec) -> bool {
    let valid_kind = match assertion.provenance.kind {
        AssertionProvenanceKind::StandaloneTypesCheck => {
            assertion.provenance.fingerprint_params == ["arg", "call"]
        }
        AssertionProvenanceKind::CheckmateAssert | AssertionProvenanceKind::VctrsAssert => true,
    };
    valid_kind
        && assertion
            .provenance
            .fingerprint_params
            .iter()
            .all(|fingerprint| {
                signature
                    .params
                    .iter()
                    .any(|param| param.name == *fingerprint)
            })
}

fn vctrs_size_equals_r_length(ty: &RType) -> bool {
    !ty.class.is_unknown()
        && !ty.class.has_known_class()
        && matches!(
            ty.mode,
            Mode::Logical
                | Mode::Integer
                | Mode::Double
                | Mode::Complex
                | Mode::Character
                | Mode::Raw
                | Mode::List
        )
}

fn literal_nonneg_len(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Integer(n, _) if *n >= 0 => usize::try_from(*n).ok(),
        Expr::Double(v, _) if v.is_finite() && *v >= 0.0 && v.fract() == 0.0 => {
            usize::try_from(*v as i64).ok()
        }
        _ => None,
    }
}

fn lengths_provably_disjoint(actual: Length, expected: Length) -> bool {
    match (actual, expected) {
        (Length::Zero, Length::One | Length::Nonempty) => true,
        (Length::Zero, Length::Known(n) | Length::AtLeast(n)) => n > 0,
        (Length::One, Length::Zero) => true,
        (Length::One, Length::Known(n)) => n != 1,
        (Length::One, Length::AtLeast(n)) => n > 1,
        (Length::Known(a), Length::Zero) => a != 0,
        (Length::Known(a), Length::One) => a != 1,
        (Length::Known(a), Length::Known(b)) => a != b,
        (Length::Known(a), Length::AtLeast(b)) => a < b,
        (Length::Known(0), Length::Nonempty) => true,
        (Length::Nonempty | Length::AtLeast(1..), Length::Zero) => true,
        (Length::AtLeast(a), Length::One) => a > 1,
        (Length::AtLeast(a), Length::Known(b)) => a > b,
        _ => false,
    }
}

fn json_rtype(mode: &str, length: &str, class: &[&str]) -> ry_typeshed::JsonRType {
    ry_typeshed::JsonRType {
        mode: mode.to_string(),
        length: length.to_string(),
        na: Some(true),
        class: class.iter().map(|s| (*s).to_string()).collect(),
        class_openness: None,
        enum_values: Vec::new(),
        columns: std::collections::BTreeMap::new(),
        note: None,
        members: Vec::new(),
    }
}

/// Built-in assertion contracts for vendored `checkmate` and `vctrs` stubs
/// until `r-typeshed` emits explicit `assertion` metadata (#1018).
fn builtin_package_assertion_spec(package: &str, function: &str) -> Option<AssertionSpec> {
    let checkmate_scalar = |mode: &str, na_ok: bool| AssertionSpec {
        subject_param: "x".to_string(),
        target: json_rtype(mode, "1", &[]),
        allow_null_param: Some("null.ok".to_string()),
        allow_na_param: na_ok.then(|| "na.ok".to_string()),
        collect_param: Some("add".to_string()),
        length_param: None,
        allow_missing_param: None,
        ptype_param: None,
        choices_param: None,
        provenance: ry_typeshed::AssertionProvenance {
            kind: AssertionProvenanceKind::CheckmateAssert,
            fingerprint_params: vec!["add".to_string()],
        },
    };
    let checkmate_vec = |mode: &str, class: &[&str], has_len: bool| AssertionSpec {
        subject_param: "x".to_string(),
        target: json_rtype(mode, "unknown", class),
        allow_null_param: Some("null.ok".to_string()),
        allow_na_param: None,
        collect_param: Some("add".to_string()),
        length_param: has_len.then(|| "len".to_string()),
        allow_missing_param: Some("any.missing".to_string()),
        ptype_param: None,
        choices_param: None,
        provenance: ry_typeshed::AssertionProvenance {
            kind: AssertionProvenanceKind::CheckmateAssert,
            fingerprint_params: vec!["add".to_string()],
        },
    };
    match (package, function) {
        ("checkmate", "assert_string") => Some(checkmate_scalar("character", true)),
        ("checkmate", "assert_flag") => Some(checkmate_scalar("logical", true)),
        ("checkmate", "assert_int" | "assert_count" | "assert_number") => {
            Some(checkmate_scalar("numeric", true))
        }
        ("checkmate", "assert_character") => Some(checkmate_vec("character", &[], true)),
        ("checkmate", "assert_logical") => Some(checkmate_vec("logical", &[], true)),
        ("checkmate", "assert_numeric") => Some(checkmate_vec("numeric", &[], true)),
        ("checkmate", "assert_integer") => Some(checkmate_vec("integer", &[], true)),
        ("checkmate", "assert_double") => Some(checkmate_vec("double", &[], true)),
        ("checkmate", "assert_list") => Some(checkmate_vec("list", &[], true)),
        ("checkmate", "assert_data_frame") => Some(checkmate_vec("list", &["data.frame"], false)),
        ("checkmate", "assert_environment") => Some(AssertionSpec {
            subject_param: "x".to_string(),
            target: json_rtype("environment", "unknown", &[]),
            allow_null_param: Some("null.ok".to_string()),
            allow_na_param: None,
            collect_param: Some("add".to_string()),
            length_param: None,
            allow_missing_param: None,
            ptype_param: None,
            choices_param: None,
            provenance: ry_typeshed::AssertionProvenance {
                kind: AssertionProvenanceKind::CheckmateAssert,
                fingerprint_params: vec!["add".to_string()],
            },
        }),
        ("checkmate", "assert_function") => Some(AssertionSpec {
            subject_param: "x".to_string(),
            target: json_rtype("function", "unknown", &[]),
            allow_null_param: Some("null.ok".to_string()),
            allow_na_param: None,
            collect_param: Some("add".to_string()),
            length_param: None,
            allow_missing_param: None,
            ptype_param: None,
            choices_param: None,
            provenance: ry_typeshed::AssertionProvenance {
                kind: AssertionProvenanceKind::CheckmateAssert,
                fingerprint_params: vec!["add".to_string()],
            },
        }),
        ("checkmate", "assert_choice") => Some(AssertionSpec {
            subject_param: "x".to_string(),
            target: json_rtype("opaque", "unknown", &[]),
            allow_null_param: Some("null.ok".to_string()),
            allow_na_param: None,
            collect_param: Some("add".to_string()),
            length_param: None,
            allow_missing_param: None,
            ptype_param: None,
            choices_param: Some("choices".to_string()),
            provenance: ry_typeshed::AssertionProvenance {
                kind: AssertionProvenanceKind::CheckmateAssert,
                fingerprint_params: vec!["add".to_string()],
            },
        }),
        ("vctrs", "vec_assert") => Some(AssertionSpec {
            subject_param: "x".to_string(),
            target: json_rtype("opaque", "unknown", &[]),
            allow_null_param: None,
            allow_na_param: None,
            collect_param: None,
            length_param: Some("size".to_string()),
            allow_missing_param: None,
            ptype_param: Some("ptype".to_string()),
            choices_param: None,
            provenance: ry_typeshed::AssertionProvenance {
                kind: AssertionProvenanceKind::VctrsAssert,
                fingerprint_params: vec!["arg".to_string(), "call".to_string()],
            },
        }),
        ("vctrs", "vec_check_size") => Some(AssertionSpec {
            subject_param: "x".to_string(),
            target: json_rtype("opaque", "unknown", &[]),
            allow_null_param: None,
            allow_na_param: None,
            collect_param: None,
            length_param: Some("size".to_string()),
            allow_missing_param: None,
            ptype_param: None,
            choices_param: None,
            provenance: ry_typeshed::AssertionProvenance {
                kind: AssertionProvenanceKind::VctrsAssert,
                fingerprint_params: vec!["arg".to_string(), "call".to_string()],
            },
        }),
        _ => None,
    }
}
