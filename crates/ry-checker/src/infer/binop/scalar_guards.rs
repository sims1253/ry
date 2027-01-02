use super::*;

/// Recognize the high-confidence parameter guard patterns found in package
/// code. Unknown length by itself is not actionable: scalar parameters are
/// common, and widening every `&&`/`||` would violate ry's silence-first bar.
/// These forms, however, explicitly test a possibly empty parameter and then
/// feed the un-scalarized value into a vectorized predicate.
impl Checker {
    /// The guarded parameter, when the guarded operand may be a vector.
    pub(super) fn short_circuit_parameter_vector(
        &self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        scope: &Scope,
    ) -> Option<UncheckedParameter> {
        fn direct_parameter<'a>(expr: &'a Expr, scope: &Scope) -> Option<&'a str> {
            match expr {
                Expr::Ident { name, .. } if scope.is_parameter(name) => Some(name),
                _ => None,
            }
        }

        fn call_on_parameter<'a>(expr: &'a Expr, names: &[&str], scope: &Scope) -> Option<&'a str> {
            let Expr::Call { func, args, .. } = expr else {
                return None;
            };
            let name = ident_name(func)?;
            let bare = crate::semantic_lists::bare_name(name);
            if !names.contains(&bare) {
                return None;
            }
            direct_parameter(&args.first()?.value, scope)
        }

        /// The parameter of a `length(x) == 1` guard. The RHS of
        /// `length(x) == 1 && ...` is reached only for a scalar x, so this
        /// guard is not evidence of an unchecked vector.
        fn equality_guard_parameter<'a>(
            checker: &Checker,
            expr: &'a Expr,
            scope: &Scope,
        ) -> Option<&'a str> {
            let Expr::BinOp {
                op: BinOpKind::Eq,
                lhs,
                rhs,
                ..
            } = expr
            else {
                return None;
            };
            let base_length = |value: &Expr| {
                let Expr::Call { func, .. } = value else {
                    return false;
                };
                // Lenient resolution: inside a package the bare symbol
                // resolves through the package search path before base,
                // and the package would have to define or import its own
                // `length` for the callee to leave base semantics (#372).
                ident_name(func)
                    .is_some_and(|name| checker.guard_callee_resolves_to_base(name, scope))
            };
            compared_with_one(lhs, rhs)
                .filter(|length_side| base_length(length_side))
                .and_then(|length_side| call_on_parameter(length_side, &["length"], scope))
        }

        fn length_guard_parameter<'a>(
            checker: &Checker,
            expr: &'a Expr,
            guarded_operand: &Expr,
            scope: &Scope,
        ) -> Option<&'a str> {
            if let Some(parameter) = call_on_parameter(expr, &["length"], scope) {
                return Some(parameter);
            }
            let Expr::BinOp { lhs, rhs, .. } = expr else {
                return None;
            };
            // The equality guard proves a scalar only when `length` cannot
            // dispatch to a lying S3 method for the guarded parameter and
            // the parameter is not reassigned before its guarded use
            // (docs/scalar-guards.md).
            if let Some(parameter) = equality_guard_parameter(checker, expr, scope)
                && checker.equality_length_guard_proves_scalar(parameter, guarded_operand, scope)
            {
                return None;
            }
            call_on_parameter(lhs, &["length"], scope)
                .or_else(|| call_on_parameter(rhs, &["length"], scope))
        }

        fn vector_predicate_parameter<'a>(expr: &'a Expr, scope: &Scope) -> Option<&'a str> {
            match expr {
                // Membership returns one logical per LHS element; the
                // lookup table on the RHS does not determine result length.
                Expr::BinOp {
                    op: BinOpKind::In,
                    lhs,
                    ..
                } => direct_parameter(lhs, scope),
                Expr::BinOp {
                    op:
                        BinOpKind::Lt
                        | BinOpKind::Le
                        | BinOpKind::Gt
                        | BinOpKind::Ge
                        | BinOpKind::Eq
                        | BinOpKind::Ne,
                    lhs,
                    rhs,
                    ..
                } => direct_parameter(lhs, scope).or_else(|| direct_parameter(rhs, scope)),
                Expr::UnaryOp {
                    op: UnaryOpKind::Not,
                    expr,
                    ..
                } => vector_predicate_parameter(expr, scope),
                Expr::Call { .. } => call_on_parameter(expr, &["is.na", "grepl", "nzchar"], scope),
                _ => None,
            }
        }

        let guarded = match op {
            BinOpKind::OrOr => call_on_parameter(lhs, &["is.null"], scope),
            BinOpKind::AndAnd => length_guard_parameter(self, lhs, rhs, scope),
            _ => None,
        };
        // Both `guarded` and `vector_predicate_parameter` resolve through
        // `direct_parameter`, which requires `scope.is_parameter`. So if the
        // parameter were reassigned (clearing its marker) neither would
        // return it, making the separate `is_parameter` check redundant.
        let parameter = guarded
            .filter(|parameter| vector_predicate_parameter(rhs, scope) == Some(*parameter))
            .filter(|parameter| !scope.is_scalar_asserted(parameter))?;
        let distrusted_guard = if op == BinOpKind::AndAnd
            && equality_guard_parameter(self, lhs, scope) == Some(parameter)
        {
            self.equality_length_guard(parameter, rhs, scope)
                .err()
                .flatten()
                .map(|method| (parameter.to_string(), method.clone()))
        } else {
            None
        };
        Some(UncheckedParameter { distrusted_guard })
    }

    /// A successful `stopifnot` may establish a scalar-length fact that a
    /// later short-circuit guard can reuse. Keep it separate from RType:
    /// `is.null(x) || ...` also admits NULL, which other rules must still see.
    pub(crate) fn mark_scalar_assertions(&self, args: &[Arg], scope: &mut Scope) {
        // An earlier call outside the safe set may already have replaced the
        // subject with an active binding or a promise.
        if scope.uncertainty.dynamic_bindings
            || stopifnot_evaluates_quoted(args)
            || !self.resolves_to_base_lenient("stopifnot", scope)
            || self.project_defines_scalar_proof_method()
        {
            return;
        }
        // Arguments run from left to right. A later argument can replace a
        // binding validated by an earlier one, including through `assign()`
        // or an arbitrary call that static assignment collection cannot see.
        // The final predicate is the only one whose fact cannot be spoiled
        // by another assertion argument after it.
        // `local` is a control, not a predicate; skip a trailing one. Other
        // named arguments are assertions just like positional ones.
        if let Some(index) = args.iter().rposition(stopifnot_predicate_arg) {
            let last = &args[index];
            let mut assigned = HashSet::new();
            for arg in &args[index..] {
                collect_condition_assignment_names(&arg.value, &mut assigned);
            }
            if let Some(name) = self.scalar_assertion_subject(&last.value, scope)
                && !assigned.contains(name.as_str())
            {
                scope.mark_scalar_asserted(&name);
            }
        }
    }

    /// A passed `if` condition was TRUE or FALSE: R errors on any other
    /// length and on NA. Where that pins its subject's length, the subject
    /// is NULL or scalar on every path after the condition. This is the fact
    /// a successful `stopifnot` records, under the same proof boundary (#702).
    pub(crate) fn mark_condition_scalar_fact(&self, cond: &Expr, scope: &mut Scope) {
        if scope.uncertainty.dynamic_bindings || self.project_defines_scalar_proof_method() {
            return;
        }
        let Some(name) = self.condition_scalar_subject(cond, scope) else {
            return;
        };
        let mut assigned = HashSet::new();
        collect_condition_assignment_names(cond, &mut assigned);
        if !assigned.contains(name)
            && self.scalar_assertion_subject_stable_on_force(scope)
            && !self.literal_bindings_may_be_shadowed_unassigned(["(", "`(`"], scope)
        {
            scope.mark_scalar_asserted(name);
        }
    }

    /// The binding a TRUE or FALSE value proves scalar. For `&&`/`||` only
    /// an evaluated tail must be TRUE or FALSE: an empty head is NA, and
    /// `character(0) == "" && FALSE` is FALSE.
    fn condition_scalar_subject<'a>(&self, expr: &'a Expr, scope: &Scope) -> Option<&'a str> {
        let not_rebound = |symbol: &str| !ops_chooser::operator_rebound(self, symbol, scope);
        match expr {
            Expr::UnaryOp {
                op: UnaryOpKind::Not,
                expr,
                ..
            } if not_rebound("!") => self.condition_scalar_subject(expr, scope),
            // The tail is skipped only for a NULL subject.
            Expr::BinOp {
                op: op @ (BinOpKind::OrOr | BinOpKind::AndAnd),
                lhs,
                rhs,
                ..
            } if not_rebound(op_symbol(*op)) => {
                let null_test = match (op, lhs.as_ref()) {
                    (BinOpKind::OrOr, test) => test,
                    (
                        BinOpKind::AndAnd,
                        Expr::UnaryOp {
                            op: UnaryOpKind::Not,
                            expr,
                            ..
                        },
                    ) if not_rebound("!") => expr.as_ref(),
                    _ => return None,
                };
                let subject = self.condition_scalar_subject(rhs, scope)?;
                (self.base_is_null_subject(null_test, scope) == Some(subject)).then_some(subject)
            }
            // A base comparison with a scalar literal has its subject's length.
            Expr::BinOp { op, lhs, rhs, .. }
                if is_comparison(*op) && not_rebound(op_symbol(*op)) =>
            {
                let name = match (lhs.as_ref(), rhs.as_ref()) {
                    (Expr::Ident { name, .. }, literal) if is_scalar_literal(literal) => name,
                    (literal, Expr::Ident { name, .. }) if is_scalar_literal(literal) => name,
                    _ => return None,
                };
                self.scalar_assertion_class_safe(name, scope, || {
                    self.project_defines_comparison_method()
                })
                .then_some(name.as_str())
            }
            // `x %in% table` has one element per element of `x`. Base
            // `match` compares a classed `x` through `mtfrm()`, which a
            // project method may shorten. Evaluating the table must not
            // replace the subject, so it is a plain value or literal `c()`.
            Expr::BinOp {
                op: BinOpKind::In,
                lhs,
                rhs,
                ..
            } if not_rebound("%in%") => {
                let Expr::Ident { name, .. } = lhs.as_ref() else {
                    return None;
                };
                let pure_table = match rhs.as_ref() {
                    Expr::Call { func, args, .. } => super::call::callee_name(func)
                        .is_some_and(|callee| self.literal_c_call(&callee, args, scope)),
                    table => self.scalar_assertion_pure_rhs(table, name, scope),
                };
                (pure_table
                    && self.scalar_assertion_class_safe(name, scope, || {
                        self.project_defines_method(|generic| generic == "mtfrm")
                    }))
                .then_some(name.as_str())
            }
            _ => None,
        }
    }

    /// The subject of a base `is.null(x)` test.
    fn base_is_null_subject<'a>(&self, expr: &'a Expr, scope: &Scope) -> Option<&'a str> {
        let Expr::Call { func, args, .. } = expr else {
            return None;
        };
        let name = ident_name(func)?;
        if crate::semantic_lists::bare_name(name) != "is.null"
            || !self.resolves_to_base_lenient(name, scope)
            || args.len() != 1
        {
            return None;
        }
        match &args[0].value {
            Expr::Ident { name, .. } => Some(name),
            _ => None,
        }
    }

    pub(crate) fn scalar_assertion_subject(&self, expr: &Expr, scope: &Scope) -> Option<String> {
        // Parentheses are calls in R. A local `(` can return TRUE without
        // evaluating the enclosed guard, whether this fact is consumed by
        // stopifnot or by a branch's ScalarThen narrowing.
        if self.literal_bindings_may_be_shadowed_unassigned(["(", "`(`"], scope) {
            return None;
        }
        match expr {
            Expr::BinOp {
                op: BinOpKind::OrOr,
                lhs,
                rhs,
                ..
            } => {
                if ops_chooser::operator_rebound(self, "||", scope) {
                    return None;
                }
                let subject = self.base_is_null_subject(lhs, scope)?;
                (self.scalar_assertion_subject(rhs, scope).as_deref() == Some(subject))
                    .then(|| subject.to_string())
            }
            Expr::BinOp {
                op: BinOpKind::AndAnd,
                lhs,
                rhs: assertion_rhs,
                ..
            } => {
                if ops_chooser::operator_rebound(self, "&&", scope) {
                    return None;
                }
                // R 4.3+ errors on a non-scalar LHS of `&&`. For
                // an unclassed value, a base comparison with a scalar
                // literal has that same length as its subject.
                let Expr::BinOp {
                    op,
                    lhs,
                    rhs: comparison_rhs,
                    ..
                } = lhs.as_ref()
                else {
                    return None;
                };
                if !matches!(
                    op,
                    BinOpKind::Lt | BinOpKind::Le | BinOpKind::Gt | BinOpKind::Ge
                ) || !is_numeric_literal(comparison_rhs)
                    || ops_chooser::operator_rebound(self, op_symbol(*op), scope)
                    || self.project_defines_comparison_method()
                {
                    return None;
                }
                let Expr::Ident { name, .. } = lhs.as_ref() else {
                    return None;
                };
                (self.scalar_assertion_subject_stable_on_force(scope)
                    && self.scalar_assertion_class_safe(name, scope, || {
                        self.project_defines_comparison_method()
                    })
                    && self.scalar_assertion_pure_rhs(assertion_rhs, name, scope))
                .then(|| name.clone())
            }
            Expr::BinOp {
                op: BinOpKind::Eq,
                lhs,
                rhs,
                ..
            } => {
                if ops_chooser::operator_rebound(self, "==", scope) {
                    return None;
                }
                let Expr::Call { func, args, .. } = compared_with_one(lhs, rhs)? else {
                    return None;
                };
                let callee = ident_name(func)?;
                if crate::semantic_lists::bare_name(callee) != "length"
                    || !self.resolves_to_base_lenient(callee, scope)
                    || args.len() != 1
                {
                    return None;
                }
                let Expr::Ident { name, .. } = &args[0].value else {
                    return None;
                };
                (self.scalar_assertion_subject_stable_on_force(scope)
                    && self.equality_length_guard_proves_scalar(name, expr, scope))
                .then(|| name.clone())
            }
            _ => None,
        }
    }

    /// A default is a lazy promise. Forcing it, by any later read, may
    /// replace the subject, as in `n = { x <- c(1L, 2L); 3L }`. Only when
    /// every enclosing formal has no default or a literal one can no forced
    /// default rebind the subject.
    fn scalar_assertion_subject_stable_on_force(&self, scope: &Scope) -> bool {
        !scope.uncertainty.effects
            && !scope.search_path_unknown
            && !scope.data_mask_unknown
            && self
                .enclosing_formals
                .iter()
                .all(|formals| formals.literal_defaults_only)
    }

    /// The first operand of `&&` proves its subject scalar only if evaluating
    /// the rest of that assertion cannot replace it. Admit ordinary literal
    /// and comparison expressions; a call, assignment, block, or overloaded
    /// comparison can run arbitrary R code before `stopifnot` returns.
    fn scalar_assertion_pure_rhs(&self, expr: &Expr, subject: &str, scope: &Scope) -> bool {
        match expr {
            Expr::Ident { name, .. } => {
                // The preceding predicate or comparison evaluated the
                // subject. Another formal can still hold an unevaluated default
                // whose first read reassigns the subject. A local value is
                // safe only while no unknown binding effect can replace it
                // with a delayed or active binding.
                name == subject
                    || (scope.get(name).is_some()
                        && !scope.is_parameter(name)
                        && !scope.search_path_unknown
                        && !scope.data_mask_unknown
                        && !scope.uncertainty.effects)
            }
            expr if is_scalar_literal(expr) => true,
            Expr::BinOp { op, lhs, rhs, .. }
                if is_comparison(*op)
                    && !ops_chooser::operator_rebound(self, op_symbol(*op), scope)
                    && !self.project_defines_comparison_method() =>
            {
                self.scalar_assertion_pure_rhs(lhs, subject, scope)
                    && self.scalar_assertion_pure_rhs(rhs, subject, scope)
            }
            _ => false,
        }
    }

    /// A known unclassed subject reaches no method; one of unknown class is
    /// safe unless the project defines a method the predicate dispatches.
    fn scalar_assertion_class_safe(
        &self,
        name: &str,
        scope: &Scope,
        project_defines_method: impl FnOnce() -> bool,
    ) -> bool {
        match scope
            .get(name)
            .map(|ty| (ty.class().known(), ty.class().len()))
        {
            Some((true, n)) if n > 0 => false,
            Some((true, 0)) if !scope.is_default_parameter(name) => true,
            _ => !project_defines_method(),
        }
    }

    /// Whether the `length(x) == 1` guard on `parameter` proves the value
    /// scalar for `guarded_operand`. The callee is already proven to be
    /// base `length` modulo search-path shadowing; the remaining two
    /// requirements are the ones recorded in docs/scalar-guards.md:
    /// dispatch facts (a `length.<class>` method can report a length that
    /// is not the storage length) and invalidation after effects (the
    /// operand must not be reassigned before its guarded use).
    pub(in crate::infer) fn equality_length_guard_proves_scalar(
        &self,
        parameter: &str,
        guarded_operand: &Expr,
        scope: &Scope,
    ) -> bool {
        self.equality_length_guard(parameter, guarded_operand, scope)
            .is_ok()
    }

    /// [`Self::equality_length_guard_proves_scalar`], naming the project
    /// `length` method when it is the only reason the guard fails.
    fn equality_length_guard(
        &self,
        parameter: &str,
        guarded_operand: &Expr,
        scope: &Scope,
    ) -> Result<(), Option<&LengthMethod>> {
        let mut assigned = HashSet::new();
        collect_condition_assignment_names(guarded_operand, &mut assigned);
        if assigned.contains(parameter) {
            return Err(None);
        }
        match scope
            .get(parameter)
            .map(|ty| (ty.class().known(), ty.class().len()))
        {
            // A nameable class: refuse outright. An attached package may
            // hold a `length.<class>` method, so the equality is not
            // proven to narrow anything.
            Some((true, n)) if n > 0 => Err(None),
            // Proven unclassed: `length` cannot dispatch. A parameter's
            // default describes only the omitted-argument call shape —
            // callers can still supply a classed value, the same reason
            // RY105 refuses `default_parameter_bindings` — so a defaulted
            // parameter falls through to the unknown-class arm instead.
            Some((true, 0)) if !scope.default_parameter_bindings.contains(parameter) => Ok(()),
            // Unknown class — the usual case for a parameter, whose value
            // comes from callers, or unclassed only by a default. The
            // search path could in principle supply a method for a class
            // ry cannot name; accept that risk only while neither this
            // project nor its imports define a `length.*` method that
            // may report a length other than the storage one, the same
            // line that `resolves_to_base_lenient` draws for the callee
            // itself.
            _ => self
                .method_screens()
                .length_s3
                .as_ref()
                .map_or(Ok(()), |method| Err(Some(method))),
        }
    }
}

/// A guarded `&&`/`||` operand that may still be a vector.
pub(super) struct UncheckedParameter {
    /// The parameter and the project `length` method that alone kept a
    /// `length(x) == 1` guard from proving it scalar (#701).
    pub(super) distrusted_guard: Option<(String, LengthMethod)>,
}
