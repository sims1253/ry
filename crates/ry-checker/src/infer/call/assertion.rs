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
        let bare = match crate::resolve::split_qualified(semantic_name) {
            None => semantic_argument_name(semantic_name),
            Some((package, member)) => {
                let package = semantic_argument_name(package);
                let member = semantic_argument_name(member);
                if package == "checkmate" && member == "assert_function" {
                    "assert_function"
                } else {
                    return None;
                }
            }
        };
        let target = assertion_call_target(bare)?;
        if let Some(Expr::Ident { name: var, .. }) = args.first().map(|a| &a.value) {
            scope.insert(var.clone(), target);
        }
        Some(RType::new(Mode::Null, Length::Zero))
    }

    /// The stub-driven assertion stage: a signature declaring an `assertion`
    /// narrows its subject binding, or proves the call unreachable with
    /// RY092 when the actual type is provably rejected. rlang's standalone
    /// helpers are package-local, so package sources need not have a literal
    /// `library(rlang)` call; a local function must carry the same
    /// fingerprint.
    pub(super) fn infer_stub_assertion_call(
        &mut self,
        name: &str,
        lookup_name: &str,
        resolution: &CallResolution,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        let locally_shadows_stub = resolution.locally_shadows_stub;
        let assertion_signature = resolution.head.signature().or_else(|| {
            (!name.contains("::")
                && (!locally_shadows_stub || resolution.head.user_function().is_some()))
            .then(|| self.package_typeshed("rlang"))
            .flatten()
            .and_then(|typeshed| typeshed.functions.get(lookup_name))
        });
        // The assertion path consults the argument match three times. Build it
        // once, and only for signatures that actually declare an assertion.
        let assertion_binding = assertion_signature
            .filter(|signature| signature.assertion.is_some())
            .map(|signature| (signature, match_params(&signature.params, args)));
        if (name.contains("::")
            || !locally_shadows_stub
            || resolution.head.user_function().is_some())
            && let Some((signature, bindings)) = assertion_binding
            && let Some(assertion) = signature.assertion.as_ref()
            && assertion_is_provenanced(signature, assertion)
            && resolution.head.user_function().is_none_or(|function| {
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
            })
            && let Some(subject_index) =
                bound_argument_index_matched(&signature.params, &bindings, &assertion.subject_param)
            && let Some(Expr::Ident { name: var, .. }) =
                args.get(subject_index).map(|arg| &arg.value)
        {
            let mut target = if assertion.target.class_openness.is_some() {
                json_rtype_to_rtype(&assertion.target)
            } else {
                guard_target(json_rtype_to_rtype(&assertion.target))
            };
            // Non-literal opt-ins are conservatively treated like TRUE.
            for (param, null_target) in [
                (
                    assertion.allow_null_param.as_deref(),
                    Some(RType::new(Mode::Null, Length::Zero)),
                ),
                (
                    assertion.allow_na_param.as_deref(),
                    Some(RType::scalar(Mode::Logical)),
                ),
            ] {
                if let (Some(param), Some(weakening)) = (param, null_target)
                    && bound_argument_index_matched(&signature.params, &bindings, param)
                        .is_some_and(|index| !matches!(args[index].value, Expr::Logical(false, _)))
                {
                    target = target.join(weakening);
                }
            }
            let params_degraded = signature.are_params_degraded();
            let return_degraded = signature.is_return_degraded();
            let actual = &resolution.arg_types[subject_index];
            if !scope.is_default_parameter(var)
                && standalone_check_provably_rejects(actual, &target)
            {
                // A stub degraded for version drift (#811) or trust threshold
                // (#994) keeps the assertion's control flow but does not report
                // its parameter target.
                if !params_degraded {
                    self.emit(
                        Severity::Error,
                        args[subject_index].span,
                        "RY092",
                        format!(
                            "argument `{var}` to `{lookup_name}` is `{actual}`, expected {}",
                            expected_type_label(&target)
                        ),
                    );
                }
                scope.unreachable = true;
            } else {
                scope.insert(var.clone(), target);
            }
            return Some(if return_degraded {
                RType::unknown()
            } else {
                RType::new(Mode::Null, Length::Zero)
            });
        }
        None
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
    matches!(
        assertion.provenance.kind,
        AssertionProvenanceKind::StandaloneTypesCheck
    ) && assertion.provenance.fingerprint_params == ["arg", "call"]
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
