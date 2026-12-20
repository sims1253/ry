use super::*;

/// Which pipe operator introduced the RHS. The two forms use different
/// placeholders: magrittr binds `.`, base R's native pipe binds `_`
/// (R 4.2+). A placeholder only resolves to the LHS in its own form;
/// in the other form it is an ordinary identifier reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PipeForm {
    /// `%>%`, `%T>%`, `%<>%`.
    Magrittr,
    /// `|>`.
    Native,
}

impl PipeForm {
    pub(crate) fn of(op: BinOpKind) -> Self {
        match op {
            BinOpKind::PipeNative => PipeForm::Native,
            _ => PipeForm::Magrittr,
        }
    }

    /// True if `e` is the placeholder belonging to this pipe form.
    fn is_placeholder(self, e: &Expr) -> bool {
        match self {
            PipeForm::Magrittr => matches!(e, Expr::Ident { name, .. } if name == "."),
            PipeForm::Native => matches!(e, Expr::Ident { name, .. } if name == "_"),
        }
    }
}

/// True if `e` is an extraction chain rooted at `form`'s placeholder,
/// e.g. `_$mpg`, `_[["mpg"]][2]` or `.$mpg[1]`.
fn is_placeholder_chain(e: &Expr, form: PipeForm) -> bool {
    match e {
        Expr::Index { base, .. } => form.is_placeholder(base) || is_placeholder_chain(base, form),
        _ => false,
    }
}

/// The expression injected as a pipe's first argument.
///
/// Past the first stage the LHS is itself a pipe chain, so its code
/// shape cannot matter: the call receives the value it produced, and
/// that value's type is already recorded under the LHS span. Cloning
/// the chain instead costs one node per earlier stage, so a 10,000-term
/// pipeline would clone about fifty million nodes (#842). Keep the span
/// so the type cache still answers for the injected argument. An
/// extraction around a chain (`(a %>% f)$col`) still clones once, which
/// is a single linear copy rather than a per-stage one.
///
/// The placeholder is deliberately `Expr::Unknown`: shape-based analyses
/// then treat the piped value as unknown code, which is accurate because
/// that value is not part of the call's syntax. Its type still comes from
/// `pipe_argument_types`.
fn piped_argument(lhs: &Expr) -> Expr {
    if let Expr::BinOp { op, .. } = lhs
        && is_pipe_operator(*op)
    {
        Expr::Unknown(span_of(lhs))
    } else {
        lhs.clone()
    }
}

/// True if `e` is a magrittr pipe chain whose leftmost operand is the bare
/// `.` pronoun — `. %>% f`, `. %T>% print`, `. %>% f %<>% g`. magrittr
/// builds a functional sequence from it: a function whose parameter is the
/// dot (?magrittr::`%>%`, "Using the dot-place-holder as lhs"), so the dot
/// is bound for the whole chain. The native pipe has no such form: `_` on
/// the left of `|>` stays an ordinary unbound name.
/// The `&mut Checker` only warms `leading_dot_chains`; the answer itself
/// depends on the immutable AST alone.
fn is_leading_dot_chain(checker: &mut Checker, e: &Expr) -> bool {
    // Iterative for the same reason as `lower_binary`: a pipe chain is as
    // deep as it is long (#842). Cache the answer for every stage on the
    // way down, so checking a pipeline walks its spine once, not once per
    // stage.
    let mut pending = Vec::new();
    let mut current = e;
    let result = loop {
        if let Some(known) = checker.leading_dot_chains.get(&span_of(current)) {
            break *known;
        }
        match current {
            Expr::Ident { name, .. } => break name == ".",
            Expr::BinOp { op, lhs, .. } if is_magrittr_pipe_operator(*op) => {
                pending.push(span_of(current));
                current = lhs;
            }
            _ => break false,
        }
    };
    for span in pending {
        checker.leading_dot_chains.insert(span, result);
    }
    result
}

/// Whether `op` is one of R's pipe operators.
fn is_pipe_operator(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::PipeNative | BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
    )
}

/// Whether `op` is a magrittr operator, the only ones that bind `.` as a
/// chain parameter. The native pipe leaves `.` an ordinary name.
fn is_magrittr_pipe_operator(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
    )
}

impl Checker {
    /// Run `f` with magrittr's `.` bound to the piped value, restoring the
    /// previous binding (if any) afterwards. magrittr binds `.` across the
    /// whole RHS, so pronouns nested inside call arguments or subscripts
    /// (`df %>% .[.$mpg > 20, ]`) resolve to the piped value too. The
    /// native `_` is deliberately not bound: R accepts it only in specific
    /// positions, which are matched structurally instead.
    fn with_dot_bound<R>(
        &mut self,
        form: PipeForm,
        lhs_t: &RType,
        scope: &mut Scope,
        f: impl FnOnce(&mut Self, &mut Scope) -> R,
    ) -> R {
        let restore = matches!(form, PipeForm::Magrittr)
            .then(|| scope.replace_binding_only(".", Some(lhs_t.clone())));
        let result = f(self, scope);
        if let Some(previous) = restore {
            match previous {
                Some(t) => scope.replace_binding_only(".", Some(t)),
                None => scope.replace_binding_only(".", None),
            };
        }
        result
    }

    /// Infer an extraction chain rooted at a pipe placeholder by applying
    /// each index operation to `lhs_t` from the root outwards. Returns
    /// `None` if `e` is not such a chain.
    fn infer_placeholder_chain(
        &mut self,
        e: &Expr,
        lhs_t: RType,
        lhs_origin: Option<&crate::value_origin::ValueOrigin>,
        form: PipeForm,
        span: Span,
        scope: &mut Scope,
    ) -> Option<RType> {
        let Expr::Index {
            base, kind, args, ..
        } = e
        else {
            return None;
        };
        let base_t = if form.is_placeholder(base) {
            lhs_t
        } else {
            self.infer_placeholder_chain(base, lhs_t, lhs_origin, form, span_of(base), scope)?
        };
        Some(self.infer_index(base_t, *kind, args, span, false, lhs_origin, scope))
    }

    pub(crate) fn infer_pipe(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
        form: PipeForm,
        scope: &mut Scope,
    ) -> RType {
        // A leading-dot magrittr chain is a functional sequence: bind the
        // dot as the chain's parameter while the chain is inferred, then
        // type the chain as a function value. The recursion guard keeps
        // the inner walk (whose own lhs is the dot itself) on the ordinary
        // path, where the binding above resolves it.
        if matches!(form, PipeForm::Magrittr)
            && !self.in_leading_dot_chain
            && is_leading_dot_chain(self, lhs)
        {
            let previous = scope.replace_binding_only(".", Some(RType::unknown()));
            self.in_leading_dot_chain = true;
            let lhs_t = self.infer(lhs, scope);
            self.in_leading_dot_chain = false;
            let _ = self.infer_pipe_with_lhs_type(lhs, rhs, span, lhs_t, None, form, scope);
            scope.replace_binding_only(".", previous);
            self.tail_unseen_exit_nulls.clear();
            return RType::scalar(Mode::Function);
        }
        // Infer the LHS so diagnostics fire on it (e.g. unbound name).
        let lhs_origin = self.value_origin_for_expr(lhs, scope);
        let lhs_t = self.infer(lhs, scope);
        self.infer_pipe_with_lhs_type(lhs, rhs, span, lhs_t, lhs_origin.as_ref(), form, scope)
    }

    /// Infer a pipe RHS after its LHS has already been inferred in `scope`.
    ///
    /// The pipe desugaring injects a clone of `lhs` as a call argument. Keep
    /// its type available only for the duration of that call so `infer` can
    /// reuse it instead of recursively re-inferencing the whole pipe chain.
    #[allow(clippy::too_many_arguments)]
    fn infer_pipe_with_lhs_type(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        span: Span,
        lhs_t: RType,
        lhs_origin: Option<&crate::value_origin::ValueOrigin>,
        form: PipeForm,
        scope: &mut Scope,
    ) -> RType {
        match rhs {
            // Pipe placeholder with nested access: magrittr's
            // `df %>% .$col`, `df %>% .[i]`, `df %>% .[[i]]` and base R's
            // extraction placeholder (R >= 4.3) `df |> _$col`,
            // `df |> _[["col"]]`. The placeholder at the root of the
            // extraction resolves to the piped LHS value, so we infer the
            // chain against `lhs_t` directly. Only the placeholder
            // belonging to this pipe form counts: `df |> .$col` reads an
            // ordinary (and here unbound) `.`, so it falls through to the
            // generic arm below and keeps its normal index inference.
            Expr::Index { .. } if is_placeholder_chain(rhs, form) => {
                let chain_t = lhs_t.clone();
                let result = self.with_dot_bound(form, &lhs_t, scope, |checker, scope| {
                    checker
                        .infer_placeholder_chain(rhs, chain_t, lhs_origin, form, span, scope)
                        .unwrap_or_else(RType::unknown)
                });
                self.tail_unseen_exit_nulls.clear();
                result
            }
            // A braced magrittr RHS is a unary lambda whose `.` pronoun is
            // bound to the LHS (`x %>% { .$field == value }`).
            Expr::Block { body, .. } => {
                let mut inner = scope.function_execution_scope();
                inner.insert(".", lhs_t);
                self.symbol_push_frame();
                self.symbol_mark_shadowed(".");
                let result = self.infer_block_expr(body, &mut inner);
                self.symbol_pop_frame();
                result
            }
            // Bare magrittr pronoun: `x %>% .` returns the LHS value
            // itself (the `.` refers to the LHS). This is distinct from
            // the general `Ident` arm below, which would treat `.` as a
            // function name and call `.(lhs)`.
            Expr::Ident { .. } if form.is_placeholder(rhs) => {
                self.tail_unseen_exit_nulls.clear();
                lhs_t
            }
            Expr::Call {
                func,
                args,
                span: call_span,
            } => {
                let mut new_args: Vec<Arg> = Vec::with_capacity(args.len() + 1);
                let mut placeholder_seen = false;
                for a in args {
                    // magrittr substitutes *every* `.` argument, so
                    // `x %>% paste(., ., sep = "-")` pipes `x` into both.
                    // The native pipe permits a single `_`, so only its
                    // first occurrence is substituted.
                    let substitute = form.is_placeholder(&a.value)
                        && (!placeholder_seen || matches!(form, PipeForm::Magrittr));
                    if substitute {
                        new_args.push(Arg {
                            name: a.name.clone(),
                            value: piped_argument(lhs),
                            span: a.span,
                        });
                        placeholder_seen = true;
                    } else {
                        new_args.push(a.clone());
                    }
                }
                if !placeholder_seen {
                    new_args.insert(
                        0,
                        Arg {
                            name: None,
                            value: piped_argument(lhs),
                            span,
                        },
                    );
                }
                // Nested pronouns resolve through the binding rather than
                // the substitution above: `x %>% sum(rev(.))` is
                // `sum(x, rev(x))`. Only a *top-level* `.` suppresses the
                // prepended LHS, which is why both mechanisms are needed.
                let call_t = lhs_t.clone();
                self.with_dot_bound(form, &lhs_t, scope, |checker, scope| {
                    checker.infer_pipe_call(func, &new_args, lhs, call_t, scope, *call_span)
                })
            }
            Expr::Ident { .. } => {
                let new_args = vec![Arg {
                    name: None,
                    value: piped_argument(lhs),
                    span,
                }];
                self.infer_pipe_call(rhs, &new_args, lhs, lhs_t.clone(), scope, span)
            }
            _ => {
                let _ = self.infer(rhs, scope);
                RType::unknown()
            }
        }
    }

    fn infer_pipe_call(
        &mut self,
        func: &Expr,
        args: &[Arg],
        lhs: &Expr,
        lhs_t: RType,
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        let lhs_span = span_of(lhs);
        let previous = self.pipe_argument_types.insert(lhs_span, lhs_t);
        let result = self.infer_call(func, args, scope, span);
        if let Some(previous) = previous {
            self.pipe_argument_types.insert(lhs_span, previous);
        } else {
            self.pipe_argument_types.remove(&lhs_span);
        }
        result
    }

    /// Tee pipe `%T>%`: run both sides for diagnostics, return the LHS type.
    /// The RHS side-effect (e.g. `print`, `plot`) is discarded at runtime;
    /// the value flows through as the LHS.
    pub(crate) fn infer_pipe_tee(&mut self, lhs: &Expr, rhs: &Expr, scope: &mut Scope) -> RType {
        // A leading-dot tee chain is a functional sequence like the other
        // magrittr forms (magrittr's lambda construction is kind-
        // independent), so the dot binds as the chain's parameter.
        if !self.in_leading_dot_chain && is_leading_dot_chain(self, lhs) {
            let previous = scope.replace_binding_only(".", Some(RType::unknown()));
            self.in_leading_dot_chain = true;
            let lhs_t = self.infer(lhs, scope);
            self.in_leading_dot_chain = false;
            let _ = self.infer_pipe_with_lhs_type(
                lhs,
                rhs,
                span_of(rhs),
                lhs_t,
                None,
                PipeForm::Magrittr,
                scope,
            );
            scope.replace_binding_only(".", previous);
            self.tail_unseen_exit_nulls.clear();
            return RType::scalar(Mode::Function);
        }
        let lhs_origin = self.value_origin_for_expr(lhs, scope);
        let lhs_t = self.infer(lhs, scope);
        let _ = self.infer_pipe_with_lhs_type(
            lhs,
            rhs,
            span_of(rhs),
            lhs_t.clone(),
            lhs_origin.as_ref(),
            PipeForm::Magrittr,
            scope,
        );
        lhs_t
    }

    /// Infer the type of an `if` expression `if (cond) then else else_`.
    /// The condition is inferred for diagnostics (RY001/RY002/RY003). Both
    /// branches are inferred; the result is the join of their types.
    /// When `else_` is absent, R returns NULL for the else branch, so
    /// we join with NULL's type.
    pub(crate) fn infer_if_expr(
        &mut self,
        cond: &Expr,
        then: &Expr,
        else_: &Option<Box<Expr>>,
        scope: &mut Scope,
    ) -> RType {
        self.infer_if_value(
            cond,
            IfArm::Expr(then),
            else_.as_deref().map(IfArm::Expr),
            scope,
        )
    }

    /// Infer the value of an `if` used as one: an `if` expression, or an
    /// `if` statement that ends a block. Its arms run in the enclosing
    /// frame, so their bindings merge back like the statement form's
    /// (issue #694).
    pub(super) fn infer_if_value(
        &mut self,
        cond: &Expr,
        then: IfArm<'_>,
        else_: Option<IfArm<'_>>,
        scope: &mut Scope,
    ) -> RType {
        // RY103: an `if` used in expression position still requires a
        // length-1 logical condition.
        self.infer_condition(cond, scope, ConditionContext::If);
        let narrowing = self.extract_branch_narrowing(cond, scope);
        let failed_ns = self.failed_namespace_guard(cond, scope);
        // The arm a literal condition never takes is inferred silently.
        let literal_cond = super::network::literal_logical(cond);
        self.walk_journal_if(
            scope,
            &narrowing,
            &failed_ns,
            literal_cond,
            then,
            else_,
            IfWalk::Value,
        )
        .unwrap_or_else(RType::unknown)
    }

    /// Infer the result type of `switch(EXPR, ...)`. Both forms are
    /// supported:
    ///   * Numeric: `switch(1, "first", "second", "third")` - selects
    ///     the Nth positional argument.
    ///   * Named: `switch(x, a = 1L, b = "two")` - selects by matching
    ///     `x` against the argument names.
    ///
    /// The result type is the join of all alternative types (since we
    /// can't know which branch will execute at runtime). Each
    /// alternative is also walked for diagnostics. The EXPR selector is
    /// a condition position: a provably non-length-1 selector (NULL
    /// unions included, issue #362) emits RY001 through
    /// [`Checker::emit_switch_expr_diagnostic`] from the inferred
    /// selector type, and a still-defaulted formal whose authored
    /// default is not length 1 emits it through
    /// [`Checker::check_switch_authored_default_selector`] from the
    /// default's type (issue #323).
    pub(crate) fn infer_switch_call(&mut self, args: &[Arg], scope: &mut Scope) -> RType {
        if let Some(first) = args.first() {
            let selector = self.infer(&first.value, scope);
            self.emit_switch_expr_diagnostic(span_of(&first.value), &selector);
            self.check_switch_authored_default_selector(&first.value, &selector, scope);
        }
        let mut alt_types: Vec<RType> = Vec::new();
        for a in args.iter().skip(1) {
            alt_types.push(self.infer(&a.value, scope));
        }
        if alt_types.is_empty() {
            return RType::unknown();
        }
        join_all(alt_types.into_iter())
    }

    /// Infer the result type of `tryCatch(expr, ..., finally)`. Arguments
    /// match as in R, so `tryCatch(error = h, { ... })` and
    /// `tryCatch(e = x, error = h)` both bind `expr`. Named arguments
    /// absorbed by `...` are condition handlers (`error = function(e) ...`,
    /// `warning = function(w) ...`, etc.); `finally`'s value is discarded.
    ///
    /// The result type is the join of the main expression's type and
    /// all handler return types. Each handler is a function literal
    /// (or named function); we infer its return type via
    /// `callback_return_type` with the condition object as the
    /// callback's argument (opaque, since we don't model the
    /// condition object).
    pub(crate) fn infer_trycatch_call(&mut self, args: &[Arg], scope: &mut Scope) -> RType {
        let matched = match_arguments(&["expr", "...", "finally"], args);
        let expr_index = matched.arg_for_param(0);
        // RY123: an `error` handler deliberately probes failure, so a
        // proven-failed namespace access inside `expr` is the caught
        // error, not a missed fallback. A `condition` handler catches
        // errors too (the parent class). Without either handler the
        // error still propagates and the fact stays live. Only base
        // `tryCatch` installs handlers; a user function of that name
        // catches nothing. (A positional unnamed handler is not one:
        // R errors "condition handlers must be specified with a
        // condition class"; a literal non-function handler errors as
        // "attempt to apply non-function" and catches nothing.)
        let has_error_handler = self.resolves_to_base("tryCatch", scope)
            && args.iter().enumerate().any(|(i, a)| {
                matches!(a.name.as_deref(), Some("error" | "condition"))
                    && matched.param_for_arg[i].is_none()
                    && !matches!(
                        a.value,
                        Expr::Missing(_)
                            | Expr::Null(_)
                            | Expr::Na(..)
                            | Expr::Logical(..)
                            | Expr::Integer(..)
                            | Expr::Double(..)
                            | Expr::String(..)
                    )
                    // An identifier bound to a proven non-function
                    // value is the same non-handler as a literal one.
                    && !matches!(&a.value, Expr::Ident { name, .. }
                        if scope.get(name).is_some_and(|ty| {
                            !ty.mode.may_be_function()
                        }))
            });
        let mut types: Vec<RType> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if Some(i) == expr_index {
                // Only `expr` is protected by the handler; `finally` and
                // handler bodies keep the surrounding fact (function
                // bodies discard it on entry regardless). Probe depth,
                // not fact removal, so guards installed inside `expr`
                // are covered too.
                if has_error_handler {
                    types.push(self.infer_caught_namespace_probe(&a.value, scope));
                } else {
                    types.push(self.infer(&a.value, scope));
                }
            } else if a.name.is_some() && matched.param_for_arg[i].is_none() {
                if let Some(rt) = self.callback_return_type(&a.value, &[RType::unknown()], scope) {
                    types.push(rt);
                } else {
                    let _ = self.infer(&a.value, scope);
                }
            } else {
                let _ = self.infer(&a.value, scope);
            }
        }
        if types.is_empty() {
            return RType::unknown();
        }
        join_all(types.into_iter())
    }
}

#[cfg(test)]
mod if_expression_scope_tests {
    use super::*;
    use ry_core::RParser;

    fn infer_expression(source: &str, scope: &mut Scope) -> RType {
        let file = RParser::new().unwrap().parse("test.R", source).unwrap();
        let Stmt::Assign { value, .. } = &file.stmts[0] else {
            panic!("expected an expression assignment");
        };
        let Expr::If {
            cond, then, else_, ..
        } = value
        else {
            panic!("expected an if expression");
        };
        Checker::new("test.R").infer_if_expr(cond, then, else_, scope)
    }

    #[test]
    fn sibling_expression_arms_share_the_original_binding() {
        let mut scope = Scope::default();
        scope.insert("x", RType::scalar(Mode::Integer));
        let ty = infer_expression("result <- if (TRUE) (x <- 'changed') else x", &mut scope);
        assert_eq!(ty.mode, Mode::Union);
        let members = ty.members.unwrap();
        assert!(members.iter().any(|ty| ty.mode == Mode::Integer));
        assert!(members.iter().any(|ty| ty.mode == Mode::Character));
        // The arm's assignment reaches the enclosing frame (issue #694), so
        // the continuation joins the rebinding with the original.
        let after = scope.get("x").unwrap().members.clone().unwrap();
        assert!(after.iter().any(|ty| ty.mode == Mode::Integer));
        assert!(after.iter().any(|ty| ty.mode == Mode::Character));
    }

    #[test]
    fn absent_else_joins_null_and_keeps_existing_effects() {
        for effects_unknown in [false, true] {
            let mut scope = Scope {
                uncertainty: Uncertainty {
                    effects: effects_unknown,
                    ops_environment: effects_unknown,
                    ..Uncertainty::default()
                },
                ..Scope::default()
            };
            let ty = infer_expression("result <- if (TRUE) 1L", &mut scope);
            assert_eq!(ty.mode, Mode::Union);
            let members = ty.members.unwrap();
            assert!(members.iter().any(|ty| ty.mode == Mode::Integer));
            assert!(members.iter().any(|ty| ty.mode == Mode::Null));
            assert_eq!(scope.uncertainty.effects, effects_unknown);
            assert_eq!(scope.uncertainty.ops_environment, effects_unknown);
        }
    }

    #[test]
    fn effects_from_either_expression_arm_reach_the_parent() {
        for source in [
            "result <- if (TRUE) unknown_call()",
            "result <- if (TRUE) unknown_call() else 1L",
            "result <- if (TRUE) 1L else unknown_call()",
        ] {
            let mut scope = Scope::default();
            infer_expression(source, &mut scope);
            assert!(scope.uncertainty.ops_environment, "{source}");
        }
    }
}
