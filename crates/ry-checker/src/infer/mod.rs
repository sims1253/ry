pub(crate) mod ops_chooser;
use super::*;
use crate::semantic_lists::{has_double_colon, has_triple_colon};
pub(crate) use args::*;
pub(crate) use branch::*;
pub(crate) use callee::ResolvedCallee;
pub(crate) use condition::*;
pub(crate) use contract::CallContract;
use divergence::*;
pub(crate) use function::*;
pub(crate) use index::*;
pub(crate) use narrow::*;
pub(crate) use pipe::PipeForm;
pub(crate) use quoting::*;
pub(crate) use types::*;
mod args;
mod assign;
pub(crate) mod binop;
mod branch;
pub(crate) mod call;
mod call_effect;
mod callee;
#[cfg(test)]
mod cloned_scope_reference;
mod condition;
pub(crate) mod construct;
mod contract;
pub(crate) mod custom_operator;
mod divergence;
pub(crate) mod dynamic_closure;
mod frame_writes;
mod function;
pub(crate) mod ifelse;
pub(crate) mod index;
pub(crate) mod loops;
mod narrow;
pub(crate) mod network;
pub(crate) mod pipe;
pub(crate) mod quoting;
pub(crate) mod recall;
mod s4_slots;
pub(crate) mod supply;
mod switch;
mod types;
pub(crate) mod vacuous;
mod value_kinds;

/// Parse an R numbered-dot symbol (`..1`, `` `..1` ``, `..01`, `` `\x2e\x2e1` ``,
/// etc.) to its 1-based position (or `Some(0)` for `..0`, which still resolves
/// through `...` rather than ordinary bindings).
pub(crate) fn numbered_dot_index(name: &str) -> Option<usize> {
    let decoded;
    let semantic = if name.starts_with('`') && name.ends_with('`') && name.contains('\\') {
        decoded = ry_core::parser::decode_r_quoted_name(name)?;
        decoded.as_str()
    } else {
        semantic_argument_name(name)
    };
    let digits = semantic.strip_prefix("..")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

/// Join an entire collection of types into one: the lattice join of every
/// element, with `unknown` for an empty collection (no branch contributes
/// a type). The fold seeds from the first element because `RType::join`
/// is absorbing for opaque: seeding with `unknown()` would collapse every
/// collection. Shared by the return-collection sites that used to
/// hand-roll `iter.next().unwrap_or(...) + fold`.
pub(crate) fn join_all(mut types: impl Iterator<Item = RType>) -> RType {
    let first = types.next().unwrap_or(RType::unknown());
    types.fold(first, RType::join)
}

/// Only these exact names bind controls after `...` in base `stopifnot`.
/// Other named arguments are assertions; R reports their names on failure.
pub(crate) fn stopifnot_predicate_arg(arg: &Arg) -> bool {
    !matches!(arg.name.as_deref(), Some("local" | "exprs" | "exprObject"))
}

/// `exprs` and `exprObject` make base `stopifnot` evaluate quoted code.
pub(crate) fn stopifnot_evaluates_quoted(args: &[Arg]) -> bool {
    args.iter()
        .any(|arg| matches!(arg.name.as_deref(), Some("exprs" | "exprObject")))
}

/// RY119 for `name <- as.integer(...)` when the block's next statement
/// subassigns `name`. The warning waits for that statement: when it is
/// the NA repair `name[is.na(name)] <- value`, the cast's new NA is
/// handled where it was introduced and the warning is dropped.
pub(crate) struct HeldCast {
    /// The `as.integer()` call.
    span: Span,
    /// The next statement's subassignment target. Only that target can
    /// repair the cast; an assignment nested in its value or subscript,
    /// including a quoted one that never runs, cannot.
    repair: Span,
    /// The cast proved an out-of-range input.
    warned: bool,
}

fn held_cast_site(statement: &Stmt, next: Option<&Stmt>) -> Option<HeldCast> {
    let Stmt::Assign {
        target: Expr::Ident { name, .. },
        value: Expr::Call { func, span, .. },
        ..
    } = statement
    else {
        return None;
    };
    let Some(Stmt::Assign {
        target:
            Expr::Index {
                base,
                kind: IndexKind::Single,
                span: repair,
                ..
            },
        ..
    }) = next
    else {
        return None;
    };
    let cast = call::callee_name(func)
        .is_some_and(|callee| callee == "as.integer" || callee == "base::as.integer");
    (cast && matches!(base.as_ref(), Expr::Ident { name: repaired, .. } if repaired == name))
        .then_some(HeldCast {
            span: *span,
            repair: *repair,
            warned: false,
        })
}

/// A non-negative whole-number literal as a count (`2`, `2L`, `2.0`),
/// shared by the length-guard and negative-exclusion proofs.
/// Fractional, negative, and non-finite literals prove no count here;
/// doubles are capped at 2^53, the largest integer R represents
/// exactly, above which a fractional-part test says nothing.
pub(crate) fn whole_number_literal(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Integer(n, _) => usize::try_from(*n).ok(),
        Expr::Double(n, _) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => {
            const MAX_EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
            (*n <= MAX_EXACT).then_some(*n as usize)
        }
        _ => None,
    }
}

/// Whether every possible mode of the value is a list — a plain list or a
/// union whose members are all lists (the join of two differently-shaped
/// list branches).
fn every_mode_is_list(ty: &RType) -> bool {
    match ty.mode {
        Mode::List => true,
        Mode::Union => ty
            .members
            .as_ref()
            .is_some_and(|members| members.iter().all(every_mode_is_list)),
        _ => false,
    }
}

/// Whether the expression reads a binding already marked with list
/// origin. Call values are not covered here: the caller checks the
/// value's inferred `Mode::List` — broader than the stubs' `mode: list`
/// declarations, since a user-defined list-returning function marks
/// its binding too.
fn expression_has_list_origin(expression: &Expr, scope: &Scope) -> bool {
    match expression {
        Expr::Index {
            base,
            kind: IndexKind::Single,
            ..
        } => matches!(base.as_ref(), Expr::Ident { name, .. } if scope.has_list_origin(name)),
        Expr::Ident { name, .. } => scope.has_list_origin(name),
        _ => false,
    }
}

fn discarded_value_expression(expression: &Expr) -> bool {
    match expression {
        Expr::BinOp { op, .. } => op.is_arithmetic(),
        Expr::Call { func, .. } => ident_name(func).is_some_and(|name| {
            let bare = crate::semantic_lists::bare_name(name);
            matches!(bare, "paste" | "paste0" | "sprintf")
                || bare.starts_with("read_")
                || bare.starts_with("read.")
        }),
        _ => false,
    }
}

/// Only a live formal binding proves that a value read cannot be an active or
/// delayed external binding. The AST preserves backticks in identifier names,
/// while R treats `q` and q as the same binding. Keep this equivalence local to
/// the declaration proof: ordinary scope lookup continues to use raw keys.
fn proven_parameter_read(scope: &Scope, raw_name: &str) -> bool {
    if scope.parameter_bindings.is_empty() {
        return false;
    }
    let semantic_name = semantic_argument_name(raw_name);
    if !scope
        .parameter_bindings
        .iter()
        .any(|name| semantic_argument_name(name) == semantic_name)
    {
        return false;
    }
    // A differently spelled assignment can replace that same R binding.
    // Raw-key scope inference cannot order the two spellings, so decline the
    // proof when any equivalent current binding has lost its formal marker.
    !scope
        .bindings
        .keys()
        .any(|name| semantic_argument_name(name) == semantic_name && !scope.is_parameter(name))
}

impl Checker {
    /// The unified statement walker. Handles both diagnostic emission
    /// (gated by `self.discarding`) and return-type collection (when
    /// `returns` is `Some`).
    ///
    /// Callers:
    ///   * `walk_block` from `check` (pass 3): discarding=false, returns=None.
    ///   * `refine_fn_return` (pass 2 fixpoint): discarding=true (set by
    ///     caller), returns=Some.
    ///   * `build_function_signature` (closure literals, both passes):
    ///     discarding=true (set by caller), returns=Some.
    ///
    /// Approximations:
    ///   * `if` branches use `apply_narrowing` + separate child scopes
    ///     (then/else); bindings leak into subsequent statements.
    ///   * Loop bodies are walked once (not to fixpoint).
    ///   * Indexed assignment (`x[i] <- v`) does not update the scope.
    ///
    /// Returns the value of a bare expression statement other than an
    /// exit call, so a body's trailing expression need not be inferred
    /// twice (#896). The caller checks `scope.unreachable` for an
    /// expression that cannot finish.
    pub(crate) fn walk_stmt(
        &mut self,
        s: &Stmt,
        scope: &mut Scope,
        returns: Option<&mut Vec<RType>>,
    ) -> Option<RType> {
        // Statement and expression walks recurse once per `else if` arm
        // and per nesting level.
        let depth = self.walk_depth;
        self.walk_depth = depth + 1;
        let result = ry_core::stack::grow_depth(depth, || self.walk_stmt_inner(s, scope, returns));
        self.walk_depth = depth;
        if !self.tail_unseen_exit_nulls.is_empty()
            && !matches!(s, Stmt::Expr(_) | Stmt::Assign { .. } | Stmt::If { .. })
        {
            self.tail_unseen_exit_nulls.clear();
        }
        result
    }

    fn walk_stmt_inner(
        &mut self,
        s: &Stmt,
        scope: &mut Scope,
        mut returns: Option<&mut Vec<RType>>,
    ) -> Option<RType> {
        if scope.unreachable {
            // Function bodies remain independent analysis units even when
            // their definition is textually located in dead code. Walk the
            // definition with reachability restored, then keep the enclosing
            // block unreachable.
            if matches!(
                s,
                Stmt::FunctionDef { .. }
                    | Stmt::Assign {
                        value: Expr::Function { .. },
                        ..
                    }
            ) {
                scope.unreachable = false;
                self.walk_stmt(s, scope, returns);
                scope.unreachable = true;
            }
            return None;
        }
        match s {
            Stmt::Assign {
                target,
                value,
                span: stmt_span,
            } => {
                self.drop_scalar_facts_for_complex_assignment(target, value, scope);
                if !scope.uncertainty.ops_environment
                    && !ops_chooser::ordinary_assignment(self, target, value)
                {
                    scope.invalidate_ops_environment();
                }
                let reference_type_known =
                    self.capture_references && self.reference_value_known(value, scope);
                let scope_marked_origin = expression_has_list_origin(value, scope);
                let class_write = self.prepare_class_attribute(target, value, scope);
                let deferred_fn = match value {
                    Expr::Function { span, .. } if !self.discarding => Some(*span),
                    _ => None,
                };
                let pre_slot_receiver_origin = self.slot_write_receiver_origin(target, scope);
                let prev_deferred =
                    deferred_fn.map(|span| self.symbol_set_deferred_fn_span(Some(span)));
                let rhs_value_origin = if self.tracking_value_origins()
                    && binding_name(target).is_some()
                    && !crate::symbols::is_super_assign_stmt(*stmt_span, value)
                {
                    self.binding_via_origin(value, scope)
                } else {
                    None
                };
                let vt = if let Expr::Function { params, body, span } = value
                    && !self.discarding
                    && !scope.uncertainty.effects
                    && self.pipe_argument_types.is_empty()
                {
                    if self.dead_fn_sig_spans.contains(span) {
                        self.tail_unseen_exit_nulls.clear();
                        self.apply_superassignment_updates(params, body, scope);
                        RType::scalar(Mode::Function)
                    } else if let Some(reused) =
                        self.try_reuse_pass2_function_value(target, params, *span, scope)
                    {
                        self.tail_unseen_exit_nulls.clear();
                        self.apply_superassignment_updates(params, body, scope);
                        reused
                    } else {
                        self.infer(value, scope)
                    }
                } else {
                    self.infer(value, scope)
                };
                if let Some(prev) = prev_deferred {
                    self.symbol_set_deferred_fn_span(prev);
                }
                let rhs_unseen = std::mem::take(&mut self.tail_unseen_exit_nulls);
                // The value keeps list origin whenever its inferred mode
                // is `List` — broader than the stubs' `mode: list`
                // declarations, since a user-defined list-returning
                // function marks its binding too.
                let value_has_list_origin = scope_marked_origin || every_mode_is_list(&vt);
                let known_string = condition_string_literal(value, scope)
                    .filter(|_| !scope.uncertainty.literal_values && !scope.uncertainty.effects)
                    .filter(|_| ops_chooser::base_assignment(self, target, value, scope))
                    .map(Arc::<str>::from);
                // `has_x <- !is.null(x)` lets `if (has_x)` narrow like the
                // predicate until either name is written.
                let condition_alias = matches!(target, Expr::Ident { .. })
                    && !matches!(extract_builtin_type_narrowing(value), Narrowing::None)
                    && ops_chooser::base_assignment(self, target, value, scope);
                let function_alias = self.function_alias_target(value, scope);
                // A plain identifier assignment copies the current value,
                // including a proven vector alternative retained after a
                // loop join. Capture this before assigning the target:
                // Scope::insert correctly clears the target's old facts.
                let loop_vector_alias = matches!(value, Expr::Ident { name, .. }
                    if scope.loop_vector_bindings.contains(name))
                    && ops_chooser::base_assignment(self, target, value, scope);
                let declaration_alias_definition = function_alias.as_ref().and_then(|alias| {
                    let span = scope.lexical_definition(alias)?;
                    self.fn_table
                        .functions
                        .get(&FunctionId::new(&self.path, span))
                        .map(|_| span)
                });
                let literal_function = ops_chooser::literal_function(self, value, scope);
                let plain_vector = ops_chooser::plain_vector(self, value, scope);
                // A rebound name no longer carries any armed
                // vacuous-all guard (RY110): later demands receive the
                // new value, not the guarded one. Complex targets
                // (`x[1] <- v`, `x$a <- v`) invalidate the root the same
                // way -- a coercing subassign changes the whole vector's
                // mode -- and superassignment conservatively counts too.
                // A rebind also voids `map`-family guard-helper
                // provenance over the name (issue #479).
                if let Some(root) = vacuous::assignment_root_name(target) {
                    self.note_vacuous_guard_rebind(root);
                    self.note_vacuous_map_rebind(root);
                }
                // A fresh `result <- map(data, helper)` verdict binding
                // records its provenance for the `all(result)` hooks.
                self.note_vacuous_map_result(target, value, scope);
                let slot_receiver_origin = self.resolve_slot_write_receiver_origin(
                    pre_slot_receiver_origin,
                    target,
                    scope,
                );
                if self.try_assign_value(
                    target,
                    vt,
                    class_write,
                    slot_receiver_origin.as_ref(),
                    scope,
                ) && let Some(name) = binding_name(target)
                {
                    if !crate::symbols::is_super_assign_stmt(*stmt_span, value) {
                        let fn_literal_span = crate::symbols::unwrap_fn_literal_span(value);
                        self.record_symbol_binding(name, span_of(target), fn_literal_span);
                        if self.tracking_value_origins() && matches!(target, Expr::Ident { .. }) {
                            scope.set_value_origin(
                                name.to_string(),
                                crate::value_origin::ValueOrigin::binding(
                                    &self.path,
                                    *stmt_span,
                                    name,
                                    rhs_value_origin,
                                ),
                            );
                        }
                    }
                    // Preserve ordinary raw-key scope inference. Only the
                    // opt-in declaration identity uses the decoded spelling
                    // of an unescaped backtick identifier.
                    let binding = if !self.discarding
                        && self.declarations.has_contracts()
                        && matches!(target, Expr::Ident { .. })
                        && !name.contains('\\')
                    {
                        semantic_argument_name(name)
                    } else {
                        name
                    };
                    if let Some(value) = known_string {
                        scope.set_known_string(name, value);
                    }
                    if condition_alias {
                        scope.set_condition_alias(name, value);
                    }
                    if self.capture_references {
                        self.install_reference_definition(
                            scope,
                            name,
                            span_of(target),
                            reference_type_known,
                        );
                    }
                    if value_has_list_origin {
                        scope.mark_list_origin(name.to_string());
                    }
                    if loop_vector_alias {
                        scope.mark_loop_vector(name);
                    }
                    if let Expr::Function { span, .. } = value {
                        // Only the file frame resolves calls through the
                        // collected function table. A literal bound in any
                        // child frame shadows a same-named stub for later
                        // calls there, even when no enclosing formals were
                        // pushed (`local()`, R6 members; issue #718).
                        if self.enclosing_formals.is_empty() && scope.is_file_frame() {
                            scope.mark_bound_function_definition(binding.to_string(), *span);
                        } else {
                            scope.mark_lexical_function(binding.to_string(), *span);
                        }
                    } else if binding != name {
                        // A quoted write to a former literal erases its
                        // exact identity, even though the ordinary scope
                        // still retains its parser spelling.
                        scope.forget_lexical_definition(binding);
                        scope.mark_lexical_callable(binding.to_string());
                    }
                    if plain_vector {
                        scope.mark_plain_ops_vector(semantic_argument_name(name).to_string());
                    }
                    if let Some(function) = literal_function {
                        scope.set_literal_function(
                            semantic_argument_name(name).to_string(),
                            function,
                        );
                    }
                    if let Some(alias) = function_alias {
                        scope.set_function_alias(name.to_string(), alias);
                        if let Some(definition) = declaration_alias_definition {
                            scope.mark_bound_function_definition(binding.to_string(), definition);
                        }
                    }
                }
                if matches!(target, Expr::Ident { name, .. } if name.contains('\\')) {
                    // The parser retains the escaped spelling. Capture
                    // inventory already treats its decoded target as
                    // unknown, so an eager write must also decline exact
                    // declaration identities instead of keeping a stale
                    // decoded `f` definition under another scope key.
                    self.invalidate_declaration_identities(scope);
                }
                // Named function bodies (`f <- function(...) body`) must
                // be walked for diagnostics. The function-value inference
                // path (`Expr::Function` -> `function_value_from_literal`)
                // runs in discarding mode and emits nothing on its own, so
                // without this walk almost all real R code would go
                // unchecked.
                // A discarding walk (signature or fixpoint inference) emits
                // nothing, and the body walk cannot change this scope.
                if let Expr::Function { params, body, span } = value
                    && !self.discarding
                {
                    self.enter_function_body(
                        binding_name(target),
                        true,
                        params,
                        body,
                        *span,
                        scope,
                    );
                }
                self.tail_unseen_exit_nulls = rhs_unseen;
            }
            Stmt::Expr(e) => {
                if let Expr::Call { func, args, .. } = e
                    && args.len() == 2
                    && let Some(op @ ("%<-%" | "%->%")) = ident_name(func)
                    && self.destructuring_operator_in_scope()
                {
                    let (pattern, value) = match op {
                        "%<-%" => (&args[0].value, &args[1].value),
                        _ => (&args[1].value, &args[0].value),
                    };
                    self.infer(value, scope);
                    bind_destructure_pattern(pattern, scope);
                    return None;
                }
                // Detect `return(...)` / `invisible(...)` calls and collect
                // the argument type (the function's return type). The
                // `base::`-qualified forms are recognized through
                // `bare_name` the same way `expr_diverges` recognizes
                // them, so `scope.unreachable` and the collected return
                // type stay consistent with the divergence view:
                // `base::return(...)` exits in R just like the bare
                // keyword, while `base::invisible(...)` (like bare
                // `invisible(...)`) returns a value and does not.
                if let Some(value) = self.try_walk_statement_exit(e, scope, returns, true) {
                    return value;
                }
                // RY110: a `stopifnot(...)` argument is a validation
                // guard whose accepted path is the continuation, and a
                // two-argument `assign("x", v)` statement rebinds a local
                // like `x <- v` does (guard kill).
                self.check_vacuous_all_stopifnot(e, scope);
                self.note_vacuous_guard_assign_rebind(e, scope);
                return Some(self.infer(e, scope));
            }
            Stmt::If {
                cond, then, else_, ..
            } => {
                // RY103: an `if` condition is a length-1 logical context.
                self.infer_condition(cond, scope, ConditionContext::If);
                // RY110: arm the vacuous-all guard before the branches
                // walk, so accepted-path demands see it.
                self.check_vacuous_all_guard_stmt(
                    cond,
                    then,
                    else_.as_deref(),
                    vacuous::stmt_span(s),
                    scope,
                );
                let narrowing = self.extract_branch_narrowing(cond, scope);
                let failed_ns = self.failed_namespace_guard(cond, scope);
                let literal_cond = network::literal_logical(cond);
                #[cfg(test)]
                if !self.journal_branches {
                    return self.walk_cloned_if(
                        scope,
                        &narrowing,
                        &failed_ns,
                        literal_cond,
                        then,
                        else_.as_deref(),
                        returns,
                    );
                }
                return self.walk_journal_if(
                    scope,
                    &narrowing,
                    &failed_ns,
                    literal_cond,
                    IfArm::Statements(then),
                    else_.as_deref().map(IfArm::Statements),
                    IfWalk::Statement(returns),
                );
            }
            Stmt::For {
                name,
                name_span,
                iter,
                body,
                ..
            } => {
                let iter_t = self.infer(iter, scope);
                self.record_symbol_binding(name, *name_span, None);
                let mut inner = scope.clone();
                // `element()` drops NULL: the body never runs over it.
                let element = iter_t.element();
                // The loop variable is a real assignment, not the
                // loop-carried widening below. Its exact old identity is
                // gone, but an uncertain/function value can shadow a flat
                // same-spelled function table entry at a call site.
                let may_be_function = element.mode.may_be_function();
                inner.insert(name.clone(), element);
                if self.tracking_value_origins() {
                    inner.set_value_origin(
                        name.clone(),
                        crate::value_origin::ValueOrigin::binding(
                            &self.path, *name_span, name, None,
                        ),
                    );
                }
                if may_be_function {
                    inner.mark_lexical_callable(name.clone());
                }
                // The loop variable rebinds `name` for the whole body and
                // holds the final iterated value afterwards, so an armed
                // vacuous-all guard over the same name no longer
                // describes what a later demand receives (RY110).
                self.note_vacuous_guard_rebind(name);
                self.note_vacuous_map_rebind(name);
                self.insert_loop_carried_bindings(body, &mut inner);
                self.begin_loop(&mut inner);
                self.walk_block(body, &mut inner, returns.as_deref_mut());
                let entered = !iter_t.length.may_be_empty();
                if !entered {
                    // Over an empty sequence R skips the body and binds
                    // the loop variable to NULL, replacing any earlier
                    // value. That NULL appears nowhere in the source and
                    // needs an empty input, which ry does not report on,
                    // so the variable is unknown rather than a NULL union
                    // that `if (i == n)` after the loop would flag.
                    scope.insert(name.clone(), RType::unknown());
                }
                self.finish_loop(scope, inner, false, entered);
            }
            Stmt::While { cond, body, .. } => {
                // RY103: a loop condition is a length-1 logical context.
                self.infer_condition(cond, scope, ConditionContext::Loop);
                let mut inner = scope.clone();
                self.insert_loop_carried_bindings(body, &mut inner);
                self.begin_loop(&mut inner);
                // A literal-FALSE body never runs: walk it for its
                // bindings under the same dead-arm silence as `if`.
                let outer_dead = self.in_dead_arm;
                self.in_dead_arm |= network::literal_logical(cond) == Some(false);
                self.walk_block(body, &mut inner, returns.as_deref_mut());
                self.in_dead_arm = outer_dead;
                let always_true = matches!(cond, Expr::Logical(true, _));
                self.finish_loop(scope, inner, always_true, always_true);
            }
            Stmt::FunctionDef { params, body, span } => {
                self.enter_function_body(None, false, params, body, *span, scope);
                // The bare statement literal never flows through
                // `infer`'s `Expr::Function` arm, so its superassignment
                // targets are applied here (issue #374).
                self.apply_superassignment_updates(params, body, scope);
                if returns.is_some() {
                    return Some(self.function_value_from_literal(
                        params,
                        body,
                        scope,
                        self.closure_signature_depth,
                    ));
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    let t = self.infer(v, scope);
                    if let Some(r) = returns
                        && !scope.unreachable
                    {
                        r.push(t);
                    }
                } else if let Some(r) = returns {
                    r.push(RType::new(Mode::Null, Length::Zero));
                }
                self.record_return_path(scope);
                scope.unreachable = true;
            }
        }
        None
    }

    /// Model the enclosing-scope type updates a function definition's
    /// body may perform through superassignment (issue #374): every
    /// `<<-` target in the body that can reach the definition scope
    /// becomes unknown-typed there, and a target whose root cannot be
    /// named discards all value facts. A plain-name write nested in a
    /// closure defined inside the body reaches the definition scope
    /// only when no frame between that closure and this scope binds the
    /// name as a formal; such intercepted writes are not applied.
    /// Complex targets (subscripted or call-form) are always applied:
    /// they fetch the root through any intercepting frame and modify
    /// it, which mutates a shared reference-typed root in place.
    ///
    /// Called once per definition site as the literal's value is
    /// inferred, so the update lands at the definition's position in
    /// the sequential walk: reads before the definition keep the prior
    /// type (a `<<-`-writing closure defined after the read cannot have
    /// run before it, so a provably-invalid earlier condition stays
    /// flagged), reads after it see `unknown`. Whether the closure has
    /// actually run before a given read needs call-graph evidence the
    /// checker does not have, and joining the written type would keep
    /// the stale initial branch (the `token <- NULL`) in the union -- a
    /// zero-length member R rejects as a condition still flags the
    /// whole union, so the RY001/RY010 family would keep firing;
    /// unknown is the conservative silence.
    fn apply_superassignment_updates(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        scope: &mut Scope,
    ) {
        let writes = index::superassignment_writes(params, body);
        // The existing value analysis widens an outward binding as soon as a
        // closure that *could later* write it is constructed. That does not
        // mean the closure has run. Preserve an adopted literal's source
        // identity for eager calls until an actual call performs the write;
        // keep the widened value type and all unannotated behavior intact.
        let declaration_identities =
            if !self.discarding && self.declarations.has_contracts() && !writes.opaque {
                writes
                    .names
                    .iter()
                    .filter_map(|name| {
                        let span = scope.lexical_definition(name)?;
                        self.declarations
                            .target(&self.path, span)
                            .is_some_and(|decision| decision.signature.is_some())
                            .then(|| (name.clone(), span))
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
        writes.apply(scope);
        for (name, span) in declaration_identities {
            scope.mark_bound_function_definition(name, span);
        }
    }

    /// Diagnose a value-producing one-arm `if` whose result is thrown away by
    /// a following statement. The narrow producer allowlist avoids treating
    /// intentional side-effect calls as bugs while covering common missing
    /// assignment mistakes (`paste0(x, ...)`, `read_*()`, and arithmetic).
    fn check_discarded_branch_results(&mut self, body: &[Stmt]) {
        ry_core::stack::grow(|| self.check_discarded_branch_results_inner(body))
    }

    fn check_discarded_branch_results_inner(&mut self, body: &[Stmt]) {
        for (index, statement) in body.iter().enumerate() {
            if index + 1 < body.len()
                && let Stmt::If {
                    cond,
                    then,
                    else_: None,
                    ..
                } = statement
                && !matches!(cond, Expr::Logical(false, _))
                && let [Stmt::Expr(expression)] = then.as_slice()
                && discarded_value_expression(expression)
            {
                self.emit(
                    Severity::Warning,
                    span_of(expression),
                    "RY099",
                    "value produced by this conditional expression is discarded; assign it or return it explicitly",
                );
            }
            match statement {
                // R never evaluates the arm a literal condition skips.
                Stmt::If {
                    cond, then, else_, ..
                } => {
                    if !matches!(cond, Expr::Logical(false, _)) {
                        self.check_discarded_branch_results(then);
                    }
                    if let Some(else_) = else_
                        && !matches!(cond, Expr::Logical(true, _))
                    {
                        self.check_discarded_branch_results(else_);
                    }
                }
                Stmt::For { body, .. } | Stmt::While { body, .. } => {
                    self.check_discarded_branch_results(body);
                }
                _ => {}
            }
        }
    }

    /// A replacement or subassignment (`x[i] <-`, `length(x) <-`, any
    /// `f(x) <-`), a superassignment, or a masked `<-`/`=` runs R code that
    /// may rebind any name, so it drops scalar facts like an unsafe call.
    fn drop_scalar_facts_for_complex_assignment(
        &self,
        target: &Expr,
        value: &Expr,
        scope: &mut Scope,
    ) {
        if scope.uncertainty.dynamic_bindings && scope.uncertainty.unseen_rebinds {
            return;
        }
        let complex = binding_name(target).is_none()
            || !ops_chooser::base_assignment(self, target, value, scope);
        scope.uncertainty.unseen_rebinds |= complex;
        if !scope.uncertainty.dynamic_bindings && complex {
            scope.invalidate_scalar_assertions();
        }
    }

    /// Bind names assigned by a loop body before walking it. A binding may
    /// have been established by a previous iteration, even when its first
    /// assignment is textually later than its use in the body.
    fn insert_loop_carried_bindings(&self, body: &[Stmt], scope: &mut Scope) {
        for name in self.reachable_loop_assignments(body, scope) {
            let vector_path = !scope.is_scalar_asserted(&name)
                && (scope.loop_vector_bindings.contains(&name)
                    || scope.get(&name).is_some_and(loops::known_unclassed_vector));
            // The pre-loop value need not survive a later iteration.
            // Widening is not an executed assignment at the current source
            // position. A previous/current iteration may still hold a
            // lexical function here, so preserve possible shadowing while
            // dropping its exact declaration identity.
            scope.insert(name.clone(), RType::unknown());
            if vector_path {
                scope.mark_loop_vector(&name);
            }
            scope.mark_lexical_callable(name);
        }
        // A call late in the body runs before an earlier assertion on the
        // next iteration, so such a call taints the whole repeated body.
        // The related-location evidence (#672) uses the narrower rule: only
        // an audited base call proves that no binding was rebound.
        let unseen = !(scope.uncertainty.dynamic_bindings && scope.uncertainty.unseen_rebinds)
            && self.loop_body_may_replace_bindings(body, |func, args| {
                self.call_proves_no_rebind(func, args, scope)
            });
        let taints = !scope.uncertainty.dynamic_bindings
            && self.loop_body_may_replace_bindings(body, |func, args| {
                self.call_effect(func, args, scope).keeps_scalar_facts()
            });
        scope.uncertainty.unseen_rebinds |= unseen;
        if taints {
            scope.invalidate_scalar_assertions();
        }
    }

    /// Run `infer` with emission suppressed so callers needing only the
    /// type share the full resolution ladder with the diagnostic walk.
    pub(crate) fn infer_discarding(&mut self, e: &Expr, scope: &mut Scope) -> RType {
        let prev = self.discarding;
        self.discarding = true;
        let t = self.infer(e, scope);
        self.discarding = prev;
        t
    }

    /// Walk a block's statements in order.
    pub(crate) fn walk_block(
        &mut self,
        statements: &[Stmt],
        scope: &mut Scope,
        mut returns: Option<&mut Vec<RType>>,
    ) {
        #[cfg(test)]
        {
            self.block_walks += 1;
        }
        self.walk_block_with(statements, |checker, statement, _| {
            checker.walk_stmt(statement, scope, returns.as_deref_mut());
        });
    }

    /// Walk each statement with `walk`, which also learns whether it is the
    /// block's last, and settle RY119 for casts the block holds.
    fn walk_block_with(
        &mut self,
        statements: &[Stmt],
        mut walk: impl FnMut(&mut Self, &Stmt, bool),
    ) {
        if self.walk_depth == 0 {
            ry_core::stack::grow(|| {
                self.walk_depth = 1;
                self.walk_block_with_inner(statements, &mut walk);
                self.walk_depth = 0;
            });
        } else {
            self.walk_block_with_inner(statements, &mut walk);
        }
    }

    fn walk_block_with_inner(
        &mut self,
        statements: &[Stmt],
        walk: &mut impl FnMut(&mut Self, &Stmt, bool),
    ) {
        if statements.is_empty() {
            self.tail_unseen_exit_nulls.clear();
        }
        // A cast held by an enclosing block waits on that block's next
        // statement, not on statements nested inside the current one.
        let enclosing = self.held_cast.take();
        for (index, statement) in statements.iter().enumerate() {
            let next = statements.get(index + 1);
            // A held cast is present here only when this statement may be
            // its repair: the previous statement held it for this one.
            let repair_candidate = self.held_cast.is_some();
            if !repair_candidate {
                self.held_cast = held_cast_site(statement, next);
            }
            walk(self, statement, next.is_none());
            match self.held_cast.take() {
                Some(held) if repair_candidate => self.emit_integer_range_loss(held.span),
                Some(held) if held.warned => self.held_cast = Some(held),
                _ => {}
            }
        }
        self.held_cast = enclosing;
    }

    pub(crate) fn emit_integer_range_loss(&mut self, span: Span) {
        self.emit(
            Severity::Warning,
            span,
            "RY119",
            "`as.integer()` converts a proven out-of-range value to `NA_integer_`",
        );
    }

    /// Infer the value of a `{ ... }` block. A block holding only `{ name }`
    /// is rlang's embrace, which reads `name` from the data mask.
    fn infer_braced(&mut self, body: &[Stmt], scope: &mut Scope) -> RType {
        let Some((name, span)) = embraced_symbol(body) else {
            return self.infer_block_expr(body, scope);
        };
        let bound = match &scope.data_mask {
            Some(frame) => frame.env.contains_key(name),
            None => scope.get(name).is_some(),
        };
        if !bound {
            self.emit(
                Severity::Warning,
                span,
                "RY010",
                format!("variable `{name}` is not bound in this scope"),
            );
        }
        self.tail_unseen_exit_nulls.clear();
        RType::unknown()
    }

    pub(crate) fn infer_block_expr(&mut self, body: &[Stmt], scope: &mut Scope) -> RType {
        // A block binds in whichever frame runs it, so closures it defines
        // may read names it binds later, as in a function body (issue
        // #690). Bare and `if` blocks are already in the body's set.
        let enclosing = self.deferred_captures.last();
        let assigned = assigned_names_in_body(body);
        let extends = assigned
            .iter()
            .any(|name| !enclosing.is_some_and(|captures| captures.contains(name)));
        if extends {
            let mut captures = enclosing.cloned().unwrap_or_default();
            captures.extend(assigned);
            self.deferred_captures.push(captures);
        }
        let mut value = RType::new(Mode::Null, Length::Zero);
        self.walk_block_with(body, |checker, statement, last| {
            if last {
                value = checker.infer_stmt_value(statement, scope);
            } else {
                checker.walk_stmt(statement, scope, None);
            }
        });
        if extends {
            self.deferred_captures.pop();
        }
        value
    }

    /// Handle statement-position `return(...)` (when `handle_return` is true)
    /// and `invisible(...)` calls (bare or `base::`-qualified). Returns
    /// `Some(stmt_value)` when `e` was handled here, or `None` to fall through
    /// to ordinary expression inference.
    fn try_walk_statement_exit(
        &mut self,
        e: &Expr,
        scope: &mut Scope,
        returns: Option<&mut Vec<RType>>,
        handle_return: bool,
    ) -> Option<Option<RType>> {
        let Expr::Call { func, args, .. } = e else {
            return None;
        };
        let Expr::Ident {
            name,
            span: head_span,
        } = func.as_ref()
        else {
            return None;
        };
        let bare = crate::semantic_lists::bare_name(name);
        let exit_head = ((handle_return && bare == "return") || bare == "invisible")
            && (!has_double_colon(name) || crate::semantic_lists::is_base_qualified(name));
        if !exit_head {
            return None;
        }
        // R selects the head first (#933). A local, project, or non-base
        // imported binding of the name may be what R calls, while a project
        // binding may also be installed only after the call runs (#996). An
        // explicit non-base `NAMESPACE` import always masks `base::return` in
        // the package's imports environment, so code after it remains reachable.
        let imported_non_base = !has_double_colon(name) && self.namespace_may_mask_base(bare);
        let masked = self.call_head_binding(name, bare, scope).is_local() || imported_non_base;
        if masked {
            // In expression/block-value position (`y <- { invisible(...) }`),
            // let a locally masked `invisible` fall through to ordinary call
            // inference so the masking function's return type and
            // unforced-argument behavior are preserved.
            if bare == "invisible" && !handle_return && !imported_non_base {
                return None;
            }
            for argument in args {
                self.infer(&argument.value, scope);
            }
            self.tail_unseen_exit_nulls.clear();
            if bare == "return" && !imported_non_base {
                if let Some(r) = returns
                    && !scope.unreachable
                {
                    r.push(RType::unknown());
                }
                self.record_return_path(scope);
                scope.unreachable = true;
                return Some(None);
            }
            return Some(Some(RType::unknown()));
        }
        self.record_statement_exit_head(name, *head_span, scope);
        let t = args
            .first()
            .map(|a| self.infer(&a.value, scope))
            .unwrap_or_else(|| RType::new(Mode::Null, Length::Zero));
        self.record_call_result(*head_span, *head_span, &t, None);
        self.tail_unseen_exit_nulls.clear();
        if bare == "return" {
            // An argument that cannot finish yields no value.
            if let Some(r) = returns
                && !scope.unreachable
            {
                r.push(t);
            }
            self.record_return_path(scope);
            scope.unreachable = true;
            return Some(None);
        }
        // `invisible(x)` does not exit the function: return its value so
        // `walk_body_returns` records it only when it is the block's final
        // statement (#1014).
        Some(Some(t))
    }

    pub(crate) fn infer_stmt_value(&mut self, stmt: &Stmt, scope: &mut Scope) -> RType {
        let depth = self.walk_depth;
        self.walk_depth = depth + 1;
        let result = ry_core::stack::grow_depth(depth, || self.infer_stmt_value_inner(stmt, scope));
        self.walk_depth = depth;
        result
    }

    fn infer_stmt_value_inner(&mut self, stmt: &Stmt, scope: &mut Scope) -> RType {
        if scope.unreachable {
            return RType::unknown();
        }
        match stmt {
            Stmt::Assign {
                target,
                value,
                span: stmt_span,
            } => {
                let class_write = self.prepare_class_attribute(target, value, scope);
                let pre_slot_receiver_origin = self.slot_write_receiver_origin(target, scope);
                let rhs_value_origin = if self.tracking_value_origins()
                    && binding_name(target).is_some()
                    && !crate::symbols::is_super_assign_stmt(*stmt_span, value)
                {
                    self.binding_via_origin(value, scope)
                } else {
                    None
                };
                let vt = if let Expr::Function { params, body, span } = value
                    && !self.discarding
                    && !scope.uncertainty.effects
                    && self.pipe_argument_types.is_empty()
                {
                    if self.dead_fn_sig_spans.contains(span) {
                        self.tail_unseen_exit_nulls.clear();
                        self.apply_superassignment_updates(params, body, scope);
                        RType::scalar(Mode::Function)
                    } else if let Some(reused) =
                        self.try_reuse_pass2_function_value(target, params, *span, scope)
                    {
                        self.tail_unseen_exit_nulls.clear();
                        self.apply_superassignment_updates(params, body, scope);
                        reused
                    } else {
                        self.infer(value, scope)
                    }
                } else {
                    self.infer(value, scope)
                };
                let rhs_unseen = std::mem::take(&mut self.tail_unseen_exit_nulls);
                let slot_receiver_origin = self.resolve_slot_write_receiver_origin(
                    pre_slot_receiver_origin,
                    target,
                    scope,
                );
                if self.try_assign_value(
                    target,
                    vt.clone(),
                    class_write,
                    slot_receiver_origin.as_ref(),
                    scope,
                ) && let Some(name) = binding_name(target)
                    && !crate::symbols::is_super_assign_stmt(*stmt_span, value)
                {
                    let fn_literal_span = crate::symbols::unwrap_fn_literal_span(value);
                    self.record_symbol_binding(name, span_of(target), fn_literal_span);
                    if self.tracking_value_origins() && matches!(target, Expr::Ident { .. }) {
                        scope.set_value_origin(
                            name.to_string(),
                            crate::value_origin::ValueOrigin::binding(
                                &self.path,
                                *stmt_span,
                                name,
                                rhs_value_origin,
                            ),
                        );
                    }
                }
                self.tail_unseen_exit_nulls = rhs_unseen;
                vt
            }
            Stmt::Expr(e) => {
                if let Some(value) = self.try_walk_statement_exit(e, scope, None, false) {
                    return value.unwrap_or_else(RType::unknown);
                }
                self.infer(e, scope)
            }
            Stmt::Return { value, .. } => {
                let value = value
                    .as_ref()
                    .map(|v| self.infer(v, scope))
                    .unwrap_or_else(|| RType::new(Mode::Null, Length::Zero));
                self.tail_unseen_exit_nulls.clear();
                value
            }
            Stmt::If {
                cond, then, else_, ..
            } => self.infer_if_value(
                cond,
                IfArm::Statements(then),
                else_.as_deref().map(IfArm::Statements),
                scope,
            ),
            Stmt::For { .. } | Stmt::While { .. } | Stmt::FunctionDef { .. } => {
                self.walk_stmt(stmt, scope, None);
                RType::unknown()
            }
        }
    }

    // Keep reference observation after every exit from the existing value
    // lookup ladder. Calls retain their distinct function-lookup path.
    fn infer_identifier(
        &mut self,
        name: &str,
        span: &Span,
        scope: &mut Scope,
    ) -> (RType, crate::use_facts::TypeOrigin) {
        // RY123 before the lookup ladder: a qualified access performs a
        // namespace load at runtime even when an import/typeshed entry
        // surfaces it as a bound name. A backticked `` `pkg::f` `` or a
        // lexical definition under that spelling is an ordinary local
        // binding instead.
        self.maybe_check_failed_namespace_access(name, *span, scope);
        self.maybe_check_undeclared_namespace_access(name, *span, scope);
        if let Some(dot_index) = numbered_dot_index(name) {
            scope.invalidate_ops_environment();
            scope.invalidate_literal_values();
            let result = dot_index
                .checked_sub(1)
                .and_then(|idx| scope.numbered_dots.as_ref().and_then(|dots| dots.get(idx)))
                .cloned()
                .unwrap_or_else(RType::unknown);
            return (result, crate::use_facts::TypeOrigin::Inferred);
        }
        let mut found_lexical = false;
        let mut unresolved = false;
        let mut origin = crate::use_facts::TypeOrigin::Inferred;
        let branch_only_base_shadow = scope.branch_only_base_shadow.contains(name);
        if scope.is_parameter(name) || scope.get(name).is_none() {
            // Forcing a promise can mutate methods or install active bindings.
            scope.invalidate_ops_environment();
            scope.invalidate_literal_values();
        }
        let mut shadowed_by_mask = false;
        let result = (|| match scope.get(name) {
            Some(t) => {
                found_lexical = true;
                let shadows_entry_binding = scope.data_mask_shadows_entry_binding(name);
                let is_lexical_binding_under_unknown_mask =
                    scope.data_mask_unknown && shadows_entry_binding;
                // A table `[` mask over a schema that cannot prove the
                // name absent resolves it as a column candidate first, so
                // a same-named lexical function binding is shadowed even
                // though the mask keeps names eager (#369). The
                // value-binding analogue holds for bindings that existed
                // when the mask was created (#457): at runtime the
                // column shadows the enclosing value, so typing against
                // it emits spurious comparisons. Bindings created inside
                // the masked expression — callback formals, j-argument
                // names, the mask pronouns — carry no env snapshot and
                // keep their typing; a name overlaid as a known column
                // keeps the overlaid column type.
                let columns_first = scope.data_mask_columns_first();
                // An unseen callee may evaluate its argument in a mask whose
                // column shadows a lexical function value (#969).
                let function_shadowed_by_table_mask =
                    t.mode == Mode::Function && (columns_first || scope.unseen_callee_argument);
                let value_shadowed_by_table_mask =
                    t.mode != Mode::Function && columns_first && shadows_entry_binding;
                if is_lexical_binding_under_unknown_mask
                    || function_shadowed_by_table_mask
                    || value_shadowed_by_table_mask
                {
                    shadowed_by_mask = true;
                    RType::unknown()
                } else {
                    origin = scope.binding_origin(name);
                    t.clone()
                }
            }
            None => {
                // A defused/data-mask scope resolves its names against
                // an environment ry cannot enumerate (a data mask, or
                // the closure a quoting helper splices the block
                // into — withr's `wrap()` even re-derives its formals
                // via `formals(fun) <- formals(f)`). The lexical arm
                // above already treats that as shadowing; the same
                // reasoning demotes the search-path function-value
                // rungs below, so a bare `append` inside a defused
                // block types as unknown instead of borrowing
                // `base::append`'s function type.
                let under_unknown_data_mask = scope.data_mask_unknown && scope.data_mask.is_some();
                // A table `[` mask (`x[i, j]` on a table-shaped receiver)
                // resolves its free value-position symbols against the
                // receiver's columns before scope functions (#369), even
                // when the mask keeps names eager (an opaque receiver may
                // be an atomic vector whose type degraded). A column named
                // like a function (`month`, `table`, `count`) is data
                // there, so the function-value rungs below are shadowed.
                // An argument of a callee ry cannot see may be evaluated in
                // that callee's own data mask, so the same holds (#969).
                let function_values_may_be_shadowed = under_unknown_data_mask
                    || scope.data_mask_columns_first()
                    || scope.unseen_callee_argument;
                // Typed package values take precedence over existence-only
                // import bindings so constants retain their declared type.
                if let Some(value_type) = self.resolve_typeshed_value(name) {
                    origin = crate::use_facts::TypeOrigin::Stub;
                    return value_type;
                }
                if self.external_bindings.contains(name) {
                    return RType::unknown();
                }
                if self
                    .package_facts
                    .native_routine_prefixes
                    .iter()
                    .any(|prefix| {
                        name.strip_prefix(prefix.as_str())
                            .is_some_and(|rest| !rest.is_empty())
                    })
                {
                    return RType::unknown();
                }
                // Known typeshed function used as a value (e.g.
                // `sapply(x, sqrt)` passes `sqrt` as a bare
                // identifier)? Return an opaque function value
                // rather than flagging it as unbound. The higher-
                // order call handlers resolve the signature when
                // the callback is invoked.
                //
                // Under a mask the name may be a shadowing column:
                // an unknown mask cannot enumerate its bindings, and
                // a table `[` mask resolves columns before scope
                // functions (#369), so the value is opaque rather
                // than a function. Genuine call-head uses still
                // resolve through the call path.
                let base_visible = self
                    .base_database_symbol_visible_bare(name, crate::resolve::StubLookup::Ordinary);
                if base_visible && self.typeshed.functions.contains_key(name) {
                    return if function_values_may_be_shadowed {
                        RType::unknown()
                    } else {
                        origin = crate::use_facts::TypeOrigin::Stub;
                        RType::scalar(Mode::Function)
                    };
                }
                // A function from a loaded package (e.g. purrr's
                // `map` used as a value) resolves to a function too.
                // Equally shadowable by a mask.
                if self.bare_loaded.iter().any(|pkg| {
                    !self.excluded_namespace_import(pkg, name)
                        && self.package_may_attach_name(
                            pkg,
                            name,
                            crate::resolve::StubLookup::Ordinary,
                        )
                        && self.package_is_known(pkg)
                        && self
                            .package_typeshed(pkg)
                            .map(|t| t.functions.contains_key(name))
                            .unwrap_or(false)
                }) {
                    return if function_values_may_be_shadowed {
                        RType::unknown()
                    } else {
                        origin = crate::use_facts::TypeOrigin::Stub;
                        RType::scalar(Mode::Function)
                    };
                }
                // A binding explicitly named in a closed `include.only`
                // attachment (e.g. `library(unknown_pkg, include.only = "foo")`)
                // resolves as opaque without opening the rest of the search path.
                if self.is_selectively_attached_binding(name) {
                    return RType::unknown();
                }
                // User-defined function in the FnTable used as a
                // value? Same treatment.
                if self.fn_table.functions.binds(name) {
                    return if function_values_may_be_shadowed {
                        RType::unknown()
                    } else {
                        RType::scalar(Mode::Function)
                    };
                }
                // Cross-file variable defined in another file of
                // the project (or a top-level assignment later in
                // this same file)? Return opaque rather than
                // flagging it as unbound. Without this, multi-file
                // projects like ggplot2 (where `GeomRect <-
                // ggproto(...)` is a CALL, not a function literal)
                // generate hundreds of false-positive RY010
                // warnings for references to symbols defined in
                // sibling files.
                if self.known_vars.contains(name)
                    || self
                        .script_entrypoint
                        .as_ref()
                        .is_some_and(|state| state.is_deferred_global(name))
                {
                    return RType::unknown();
                }
                if base_visible && self.typeshed.has_ambient_function(name) {
                    // Value-position uses of ambient functions are
                    // overwhelmingly legitimate higher-order idioms
                    // (`lapply(x, enc2utf8)`, `do.call(rbind, z)`), so
                    // resolve silently as a function value. The typo
                    // class (`col`, `oldClass` misused as data) is still
                    // caught downstream when the function type flows
                    // into comparisons or arithmetic (RY030/RY033).
                    // Under a mask (#369) the value is opaque instead,
                    // exactly like the rungs above.
                    return if function_values_may_be_shadowed {
                        RType::unknown()
                    } else {
                        origin = crate::use_facts::TypeOrigin::Stub;
                        RType::scalar(Mode::Function)
                    };
                }
                // Existence-only standard and ambient globals are a
                // fallback after typed datasets, functions, and project
                // bindings so inventory overlap cannot erase precision.
                if base_visible && self.typeshed.has_ambient(name) {
                    return RType::unknown();
                }
                // Namespace-qualified reference (`pkg::name`),
                // including the bare reexport pattern
                // (`rlang::set_names` or `magrittr::`%>%`` in
                // statement position) and qualified values
                // (`x <- S7::class_any`). We don't model other
                // packages' export tables, so we treat these as
                // opaque cross-package references and never emit
                // RY010. The `contains("::")` test matches both
                // `::` and `:::`.
                if has_double_colon(name) {
                    return RType::unknown();
                }
                // Special/operator names referenced via backticks
                // (e.g. `` `%+%` ``, `` `+` ``) or bare operator
                // symbols. The parser preserves the surrounding
                // backticks in the identifier name, so a leading
                // backtick is the primary signal. These are commonly
                // user-defined operators or package reexports that
                // we cannot resolve against any scope, typeshed, or
                // FnTable -- suppressing RY010 here avoids
                // false positives on code like ggplot2's `` `%+%` ``
                // operator. We return opaque rather than flagging.
                if name.starts_with('`') || name.contains('%') || is_operator_symbol(name) {
                    return RType::unknown();
                }
                // `loadModule(module, TRUE)` binds names ry cannot list
                // in the namespace (#704). A name an enclosing function
                // assigns itself is that function's variable, read before
                // it is bound. A callee ry cannot see may supply the name
                // from its own data mask (#969).
                if scope.data_mask_unknown
                    || scope.has_open_search_path()
                    || scope.unseen_callee_argument
                    || (self
                        .known_vars
                        .contains(ry_core::SERIALIZED_BINDINGS_UNENUMERABLE)
                        && !self
                            .frame_writes
                            .iter()
                            .any(|writes| writes.names.contains(name)))
                {
                    return RType::unknown();
                }
                unresolved = true;
                self.emit(
                    Severity::Warning,
                    *span,
                    "RY010",
                    format!("variable `{}` is not bound in this scope", name),
                );
                RType::unknown()
            }
        })();
        if branch_only_base_shadow
            && found_lexical
            && !shadowed_by_mask
            && !scope.data_mask_unknown
            && !scope.data_mask_columns_first()
            && !scope.unseen_callee_argument
            && scope.branch_only_base_shadow.remove(name)
        {
            self.emit(
                Severity::Warning,
                *span,
                "RY010",
                format!(
                    "variable `{name}` is assigned on only one branch; on the other branch `{name}` resolves to base function `{name}()`"
                ),
            );
        }
        if self.capture_references {
            self.observe_reference(
                name,
                *span,
                scope,
                found_lexical.then_some(&result),
                unresolved,
            );
            self.finish_reference_read(name, *span, scope);
        }
        (result, origin)
    }

    /// Infer the type of an expression, emitting diagnostics for misuse.
    pub(crate) fn infer(&mut self, e: &Expr, scope: &mut Scope) -> RType {
        if matches!(
            e,
            Expr::Logical(..)
                | Expr::Integer(..)
                | Expr::Double(..)
                | Expr::String(..)
                | Expr::Null(..)
                | Expr::Na(..)
        ) {
            if !self.tail_unseen_exit_nulls.is_empty() {
                self.tail_unseen_exit_nulls.clear();
            }
            if scope.unreachable {
                return RType::unknown();
            }
            if !self.pipe_argument_types.is_empty()
                && let Some(t) = self.pipe_argument_types.get(&span_of(e))
            {
                return t.clone();
            }
            return infer_literal_default(e);
        }
        let depth = self.walk_depth;
        self.walk_depth = depth + 1;
        let result = ry_core::stack::grow_depth(depth, || self.infer_inner(e, scope));
        self.walk_depth = depth;
        if !self.tail_unseen_exit_nulls.is_empty()
            && !matches!(
                e,
                Expr::Call { .. }
                    | Expr::Block { .. }
                    | Expr::If { .. }
                    | Expr::BinOp {
                        op: BinOpKind::Assign
                            | BinOpKind::SuperAssign
                            | BinOpKind::PipeForward
                            | BinOpKind::PipeNative
                            | BinOpKind::PipeAssign
                            | BinOpKind::PipeTee,
                        ..
                    }
            )
        {
            self.tail_unseen_exit_nulls.clear();
        }
        result
    }

    fn infer_inner(&mut self, e: &Expr, scope: &mut Scope) -> RType {
        if scope.unreachable {
            return RType::unknown();
        }
        if let Expr::Ident { name, .. } = e
            && self.record_loop_transfer(name, scope)
        {
            return RType::unknown();
        }
        // A skipped custom call may install active bindings, so even a later
        // assignment cannot make identifier reads trustworthy again. This is
        // expression uncertainty, not a model of rebound control syntax.
        if scope.uncertainty.effects && !is_scalar_literal(e) {
            return RType::unknown();
        }

        // `infer_pipe` has already inferred the expression it injects into
        // its desugared call. The entry exists only while that call is being
        // inferred, so its type is valid for this exact scope.
        if let Some(t) = self.pipe_argument_types.get(&span_of(e)) {
            return t.clone();
        }
        match e {
            Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(..)
            | Expr::Na(..) => infer_literal_default(e),
            Expr::Ident { name, span } => {
                let (result, origin) = self.infer_identifier(name, span, scope);
                self.record_read(name, *span, &result, origin);
                self.record_symbol_read(name, *span, scope);
                let semantic_name = semantic_argument_name(name);
                if self.declarations.has_contracts()
                    && !proven_parameter_read(scope, name)
                    && scope.lexical_definition(semantic_name).is_none()
                    && scope.function_alias(semantic_name).is_none()
                {
                    // A bare external read may force a delayed or active
                    // binding. Keep the inferred value, then drop any stale
                    // exact declaration identity for later expressions.
                    self.invalidate_declaration_identities(scope);
                }
                result
            }
            Expr::BinOp { op, lhs, rhs, span } => {
                if !scope.uncertainty.literal_values
                    && self.has_explicit_operator_mask(op_symbol(*op), op_backticked(*op), scope)
                {
                    scope.invalidate_literal_values();
                }
                if let Some(result) = self.infer_custom_operator(*op, scope) {
                    return result;
                }
                // A rebound operator can mutate the chooser before forcing
                // either operand. Invalidate before inspecting their bodies.
                if !scope.uncertainty.ops_environment
                    && ops_chooser::operator_rebound(self, op_symbol(*op), scope)
                {
                    scope.invalidate_ops_environment();
                }
                if matches!(
                    op,
                    BinOpKind::PipeForward
                        | BinOpKind::PipeNative
                        | BinOpKind::PipeAssign
                        | BinOpKind::PipeTee
                ) {
                    scope.invalidate_ops_environment();
                }
                // Pipes need structural access to `rhs` (to build a
                // desugared call), so they bypass `infer_binop`'s
                // type-only signature.
                if matches!(*op, BinOpKind::PipeForward | BinOpKind::PipeNative) {
                    let form = PipeForm::of(*op);
                    return self.infer_pipe(lhs, rhs, *span, form, scope);
                }
                if matches!(*op, BinOpKind::PipeAssign) {
                    // `%<>%` (assignment pipe): like `%>%` but also
                    // rebinds the LHS identifier to the result, so
                    // `x %<>% f()` is `x <- x %>% f()`. A leading-dot
                    // chain is a functional sequence, not an assignment
                    // to the placeholder, so it does not rebind.
                    let result = self.infer_pipe(lhs, rhs, *span, PipeForm::Magrittr, scope);
                    if let Expr::Ident { name, .. } = lhs.as_ref() {
                        if name != "." {
                            scope.insert(name.clone(), result.clone());
                            if self.tracking_value_origins() {
                                scope.set_value_origin(
                                    name.clone(),
                                    crate::value_origin::ValueOrigin::binding(
                                        &self.path, *span, name, None,
                                    ),
                                );
                            }
                        }
                    }
                    return result;
                }
                if matches!(*op, BinOpKind::PipeTee) {
                    return self.infer_pipe_tee(lhs, rhs, scope);
                }
                // Assignment in expression position (e.g. the inner
                // assignment in `a <- b <- 1L`): bind the LHS and
                // return the RHS type. R's `<-` returns the assigned
                // value (invisibly).
                if matches!(*op, BinOpKind::Assign | BinOpKind::SuperAssign) {
                    self.drop_scalar_facts_for_complex_assignment(lhs, rhs, scope);
                    if !scope.uncertainty.ops_environment
                        && !ops_chooser::ordinary_assignment(self, lhs, rhs)
                    {
                        scope.invalidate_ops_environment();
                    }
                    let class_write = self.prepare_class_attribute(lhs, rhs, scope);
                    let pre_slot_receiver_origin = self.slot_write_receiver_origin(lhs, scope);
                    let rhs_value_origin = if self.tracking_value_origins()
                        && *op == BinOpKind::Assign
                        && binding_name(lhs).is_some()
                    {
                        self.binding_via_origin(rhs, scope)
                    } else {
                        None
                    };
                    let rt = self.infer(rhs, scope);
                    let rhs_unseen = std::mem::take(&mut self.tail_unseen_exit_nulls);
                    let known_string = condition_string_literal(rhs, scope)
                        .filter(|_| !scope.uncertainty.literal_values && !scope.uncertainty.effects)
                        .filter(|_| {
                            *op == BinOpKind::Assign
                                && !ops_chooser::operator_rebound(self, "<-", scope)
                                && !ops_chooser::operator_rebound(self, "=", scope)
                        })
                        .map(Arc::<str>::from);
                    let slot_receiver_origin = self.resolve_slot_write_receiver_origin(
                        pre_slot_receiver_origin,
                        lhs,
                        scope,
                    );
                    if self.try_assign_value(
                        lhs,
                        rt.clone(),
                        class_write,
                        slot_receiver_origin.as_ref(),
                        scope,
                    ) && let Some(name) = binding_name(lhs)
                    {
                        if *op == BinOpKind::SuperAssign {
                            self.record_symbol_superassign(name, span_of(lhs));
                        } else {
                            let fn_literal_span = crate::symbols::unwrap_fn_literal_span(rhs);
                            self.record_symbol_binding(name, span_of(lhs), fn_literal_span);
                            if self.tracking_value_origins()
                                && matches!(lhs.as_ref(), Expr::Ident { .. })
                            {
                                scope.set_value_origin(
                                    name.to_string(),
                                    crate::value_origin::ValueOrigin::binding(
                                        &self.path,
                                        *span,
                                        name,
                                        rhs_value_origin,
                                    ),
                                );
                            }
                        }
                        if let Some(value) = known_string {
                            scope.set_known_string(name, value);
                        }
                    }
                    if matches!(lhs.as_ref(), Expr::Ident { name, .. } if name.contains('\\')) {
                        self.invalidate_declaration_identities(scope);
                    }
                    self.tail_unseen_exit_nulls = rhs_unseen;
                    return rt;
                }
                // `:` sequence operator: when both operands are
                // integer-valued literals we can pin the result length
                // exactly as `|b - a| + 1` (R returns integer for
                // whole-number endpoints in int range). We need the raw
                // AST to read the literal values and endpoint syntax, so
                // `:` lives here in the `Expr::BinOp` arm rather than in
                // the type-only `infer_binop`.
                if matches!(*op, BinOpKind::Colon) {
                    scope.invalidate_ops_environment();
                    // A user-defined `:` replaces the primitive entirely;
                    // nothing below describes its result.
                    if self.has_explicit_operator_mask(":", "`:`", scope) {
                        let _ = self.infer(lhs, scope);
                        let _ = self.infer(rhs, scope);
                        return RType::unknown();
                    }
                    // Endpoints beyond int range make R return double
                    // (`1:3e9`); those fall through to `RType::seq`.
                    let in_int_range = |v: i64| v.unsigned_abs() <= i32::MAX as u64;
                    if let (Some(a), Some(b)) = (extract_literal_int(lhs), extract_literal_int(rhs))
                        && in_int_range(a)
                        && in_int_range(b)
                    {
                        let len = (b - a).unsigned_abs() as usize;
                        // `saturating_add` keeps `len` a positive usize, so
                        // the result length is always at least 1.
                        let len = len.saturating_add(1);
                        return RType::new(Mode::Integer, Length::Known(len));
                    }
                    // R evaluates `from` before `to`, so a mask installed
                    // while forcing `from` already applies to `to`.
                    let literal_from = self.colon_literal_endpoint(lhs, scope);
                    let lt = self.infer(lhs, scope);
                    let literal_to = self.colon_literal_endpoint(rhs, scope);
                    let rt = self.infer(rhs, scope);
                    scope.invalidate_literal_values_for_dispatch(&lt);
                    scope.invalidate_literal_values_for_dispatch(&rt);
                    return lt.seq(rt, literal_from || literal_to);
                }
                if matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr) {
                    return self.infer_short_circuit_binop(*op, lhs, rhs, scope, *span);
                }
                if matches!(op, BinOpKind::Eq | BinOpKind::Ne) {
                    let lhs_na = is_na_literal(lhs);
                    let rhs_na = is_na_literal(rhs);
                    if lhs_na || rhs_na {
                        let other = (lhs_na != rhs_na)
                            .then_some(if lhs_na { rhs.as_ref() } else { lhs.as_ref() })
                            .filter(|expr| {
                                !matches!(
                                    expr,
                                    Expr::BinOp {
                                        op: BinOpKind::Assign
                                            | BinOpKind::SuperAssign
                                            | BinOpKind::PipeAssign,
                                        ..
                                    }
                                )
                            });
                        let other_span = other.map(span_of);
                        let message =
                            "comparison with `NA` always produces `NA`; use `is.na()` instead"
                                .to_string();
                        self.emit_fixable(
                            Severity::Warning,
                            *span,
                            "RY034",
                            message,
                            Vec::new(),
                            |source, path| {
                                crate::fixes::compare_na(source, path, *span, *op, other_span?)
                            },
                        );
                    }
                }
                // Syntax-shape rules. These read the operand syntax, so
                // they run before `infer` collapses the operands to types.
                self.check_constant_length_comparison(*op, lhs, rhs, *span, scope);
                self.check_any_all_scalar_comparison(*op, lhs, rhs, *span, scope);
                let left_plain = ops_chooser::plain_vector(self, lhs, scope);
                let lhs_origin = self.value_origin_for_expr(lhs, scope);
                let lt = self.infer(lhs, scope);
                let right_plain = ops_chooser::plain_vector(self, rhs, scope);
                let rhs_origin = self.value_origin_for_expr(rhs, scope);
                let rt = self.infer(rhs, scope);
                let known_null = known_null_arithmetic_operand(lhs, &rt, scope)
                    || known_null_arithmetic_operand(rhs, &lt, scope);
                let dispatchable_null =
                    dispatchable_null_operand(lhs, &rt) || dispatchable_null_operand(rhs, &lt);
                self.infer_binop(
                    *op,
                    lt,
                    rt,
                    *span,
                    binop::OperandEvidence {
                        known_null,
                        dispatchable_null,
                        plain_vectors: left_plain
                            && right_plain
                            && !scope.uncertainty.ops_environment,
                        lhs_origin,
                        rhs_origin,
                    },
                    scope,
                )
            }
            Expr::UnaryOp { op, expr, span } => {
                let symbol = op.symbol();
                let masked =
                    self.has_explicit_operator_mask(symbol, unary_op_backticked(*op), scope);
                if !self.resolves_to_base(symbol, scope) || masked {
                    // Unary lookup is executable too. A masked operator may
                    // replace a declared callable before forcing its operand.
                    self.invalidate_declaration_identities(scope);
                }
                scope.invalidate_ops_environment();
                // Injection is syntax only in arguments whose signatures opt in.
                if scope.tidy_injection.is_some()
                    && matches!(op, UnaryOpKind::Not)
                    && matches!(
                        expr.as_ref(),
                        Expr::UnaryOp {
                            op: UnaryOpKind::Not,
                            expr: inner,
                            ..
                        } if scope.tidy_injection == Some(InjectionMode::Full)
                            || matches!(inner.as_ref(), Expr::UnaryOp { op: UnaryOpKind::Not, .. })
                    )
                {
                    // Strip all consecutive `!` operators to find
                    // the innermost real expression.
                    let _ = self.infer(recall::strip_negation(expr), scope);
                    return RType::unknown();
                }
                let t = self.infer(expr, scope);
                scope.invalidate_literal_values_for_dispatch(&t);
                // A user-defined `-` or `!` replaces the primitive: its
                // result need not be numeric or logical
                // (`` `-` <- function(x) factor("a") ``).
                if masked {
                    return RType::unknown();
                }
                // Check local S7 unary dispatch before the `data.frame` shortcut
                // so a frame subclass (e.g. `c("widget", "data.frame")`) with a
                // local S7 unary method keeps an unknown return type.
                if self.s7_operator_may_dispatch(symbol, &[&t], *span)
                    && !self.specific_s3_operator_beats_s7(symbol, &[&t])
                {
                    return RType::unknown();
                }
                // Base R's `Math.data.frame`/`Ops.data.frame` apply unary
                // operators column-wise. Preserve the frame rather than
                // treating its list storage mode as primitive evidence.
                if t.class.contains("data.frame") {
                    return t;
                }
                if let Some(dispatched) = self.try_s3_unary_dispatch(*op, &t, *span) {
                    return dispatched;
                }
                if !matches!(op, UnaryOpKind::Not) && t.class.contains("factor") {
                    return self.infer_factor_arithmetic(&t, None, *span);
                }
                match op {
                    UnaryOpKind::Neg | UnaryOpKind::Pos => {
                        if matches!(
                            t.mode,
                            Mode::Character | Mode::Raw | Mode::List | Mode::Function
                        ) {
                            // `[.data.table` reads `-<character>` in a `[`
                            // column-selector slot as a documented column
                            // drop (issue #367). Receivers that are provably
                            // base objects still error, and the diagnostic is
                            // unaffected outside subscripts.
                            // An unseen callee may read `-"col"` as a
                            // tidyselect drop (#969).
                            let unseen_selection = scope.unseen_callee_argument
                                && *op == UnaryOpKind::Neg
                                && t.mode == Mode::Character;
                            if !unseen_selection
                                && !select_subscript_form(
                                    scope.select_subscript.as_ref(),
                                    *op,
                                    t.mode,
                                )
                            {
                                self.emit(
                                    Severity::Error,
                                    *span,
                                    "RY020",
                                    format!("cannot apply unary `{symbol}` to `{}`", t.mode),
                                );
                            }
                            RType::unknown()
                        } else if t.mode.is_unknown_or_non_vector() {
                            // `-quote(a)` errors in R; not modeled yet.
                            let mut result = RType::unknown();
                            if t.mode.is_unknown() {
                                let s7_dispatches =
                                    self.s7_operator_may_dispatch(symbol, &[&t], *span);
                                self.mark_arithmetic_non_function(
                                    &mut result,
                                    symbol,
                                    s7_dispatches,
                                    scope,
                                );
                            }
                            result
                        } else {
                            let mode = match t.mode {
                                Mode::Logical | Mode::Null => Mode::Integer,
                                other => other,
                            };
                            let mut result = RType::new(mode, t.length);
                            result.value_facts = t.value_facts;
                            if matches!(op, UnaryOpKind::Neg) {
                                result.value_facts.numeric_bounds =
                                    t.value_facts.numeric_bounds.map(|(lo, hi)| {
                                        (
                                            (-f64::from_bits(hi)).to_bits(),
                                            (-f64::from_bits(lo)).to_bits(),
                                        )
                                    });
                            }
                            if let Some(class) = self.unary_fallback_class(*op, &t, mode, scope) {
                                result.class = class;
                            }
                            result
                        }
                    }
                    UnaryOpKind::Not => {
                        if matches!(t.mode, Mode::Character | Mode::List | Mode::Function)
                            // data.table reads `!<character>` / `!<list>` in
                            // the `i` slot as key exclusion / not-join and in
                            // the `j` slot as a column drop (issue #367);
                            // provably base receivers still error.
                            // An unseen callee may read `!"col"` as a
                            // tidyselect drop (#969).
                            && !(scope.unseen_callee_argument && t.mode == Mode::Character)
                            && !select_subscript_form(
                                scope.select_subscript.as_ref(),
                                UnaryOpKind::Not,
                                t.mode,
                            )
                        {
                            self.emit(
                                Severity::Error,
                                *span,
                                "RY021",
                                format!("cannot apply `!` to `{}`", t.mode),
                            );
                        }
                        // `!` on raw is bitwise and stays raw. An operand
                        // that may be raw or logical has no single mode.
                        if t.mode == Mode::Union
                            && t.members
                                .iter()
                                .flat_map(|members| members.iter())
                                .any(|member| member.mode == Mode::Raw)
                        {
                            return RType::unknown();
                        }
                        let mode = if t.mode == Mode::Raw {
                            Mode::Raw
                        } else {
                            Mode::Logical
                        };
                        let mut result = RType::new(mode, t.length);
                        if let Some(class) = self.unary_fallback_class(*op, &t, mode, scope) {
                            result.class = class;
                        }
                        result
                    }
                }
            }
            Expr::Call { func, args, span } => {
                // RY102 is decided by the call's own syntax, so it runs here
                // rather than inside `infer_call`, where several container
                // constructors take an early return before the shared
                // diagnostic block.
                self.check_named_element_arrow(func, args, scope);
                self.infer_call(func, args, scope, *span)
            }
            Expr::Index {
                base,
                kind,
                args,
                span,
            } => {
                if let Some((base, object, member)) = box_imports::box_member(e, scope) {
                    self.infer(base, scope);
                    return self.infer_box_member(&object, &member, *span);
                }
                if *kind == IndexKind::Slot
                    && let Some(result) = self.infer_custom_slot_operator(false, scope)
                {
                    self.invalidate_declaration_identities(scope);
                    return result;
                }
                let receiver_name = ident_name(base);
                if receiver_name == Some(".env") && scope.data_mask.is_some() {
                    let name = match kind {
                        IndexKind::Dollar => dollar_argument_name(args),
                        IndexKind::Double => args.first().and_then(|arg| match &arg.value {
                            Expr::String(name, _) => Some(name.as_str()),
                            _ => None,
                        }),
                        IndexKind::Single | IndexKind::Slot => None,
                    };
                    if let Some(name) = name {
                        if let Some(result) = scope.data_mask_env_binding(name) {
                            self.invalidate_declaration_identities(scope);
                            return result;
                        }
                        self.emit(
                            Severity::Warning,
                            *span,
                            "RY010",
                            format!("variable `{name}` is not bound in this scope"),
                        );
                        self.invalidate_declaration_identities(scope);
                        return RType::unknown();
                    }
                }
                let default_null_receiver = matches!(
                    base.as_ref(),
                    Expr::Ident { name, .. }
                        if scope.is_default_parameter(name)
                            && matches!(scope.get(name).map(|ty| ty.mode), Some(Mode::Null))
                );
                scope.invalidate_ops_environment();
                let receiver_origin = self.value_origin_for_expr(base, scope);
                let bt = self.infer(base, scope);
                if *kind == IndexKind::Slot {
                    self.check_s4_slot_read(
                        base,
                        &bt,
                        receiver_origin.as_ref(),
                        args,
                        scope,
                        *span,
                    );
                }
                scope.invalidate_literal_values_for_dispatch(&bt);
                let result = self.infer_index(
                    bt,
                    *kind,
                    args,
                    *span,
                    default_null_receiver,
                    receiver_origin.as_ref(),
                    scope,
                );
                self.invalidate_declaration_identities(scope);
                result
            }
            Expr::Function { params, body, span } => {
                // Pass 3: build a `Mode::Function` value with an
                // inferred `fn_sig` when we can. This mirrors the
                // non-emitting inference path so a function literal in a
                // top-level expression (`g <- f(); v <- (function() 1L)()`)
                // resolves the same way as one inside a return slot.
                let value =
                    self.function_value_from_literal(params, body, scope, self.closure_depth);
                // Capture symbols inside expression-position function literals
                // (e.g. `cb <- identity(function(x) x + 1L)`). Direct
                // `Stmt::Assign` RHS literals defer to `enter_function_body`.
                self.record_expr_function_symbols(params, body, *span, scope);
                // A closure defined here may later superassign into the
                // bindings this scope flattens; its definition is the
                // point after which those bindings are unknown-typed
                // (issue #374). Fires for both statement and expression
                // literals, since both infer their value through here.
                self.apply_superassignment_updates(params, body, scope);
                value
            }
            Expr::Block { body, .. } => self.infer_braced(body, scope),
            Expr::If {
                cond, then, else_, ..
            } => self.infer_if_expr(cond, then, else_, scope),
            Expr::Unknown(_) | Expr::Missing(_) => {
                scope.invalidate_ops_environment();
                RType::unknown()
            }
        }
    }
}

impl Checker {
    const MAX_FUNCTION_ALIAS_DEPTH: usize = 8;

    fn function_alias_target(&self, value: &Expr, scope: &Scope) -> Option<String> {
        let Expr::Ident { name, .. } = value else {
            return None;
        };

        let mut target = name.as_str();
        for _ in 0..Self::MAX_FUNCTION_ALIAS_DEPTH {
            let Some(next) = scope.function_alias(target) else {
                break;
            };
            target = next;
        }

        (self.is_aliasable_function(target)
            || (!self.discarding
                && self.declarations.has_contracts()
                && (scope.lexical_definition(target).is_some()
                    || self.fn_table.functions.binds(target))))
        .then(|| target.to_string())
    }

    fn is_aliasable_function(&self, name: &str) -> bool {
        crate::semantic_lists::is_quoting_form(name)
            || is_nse_symbol_fn(name)
            || self.resolve_typeshed_sig_ref(name).is_some()
            || (self.typeshed.has_ambient_function(name)
                && self
                    .base_database_symbol_visible_bare(name, crate::resolve::StubLookup::Ordinary))
    }

    /// Whether `%<-%`/`%->%` is a destructuring operator here: zeallot's
    /// (or another package's) from the typeshed, or a project's own copy
    /// such as rlang's `standalone-zeallot.R` (#706). Each assigns its
    /// pattern names in the caller's frame.
    fn destructuring_operator_in_scope(&self) -> bool {
        ["%<-%", "%->%"].iter().any(|operator| {
            self.fn_table
                .functions
                .select(Callee::Bare(operator))
                .is_some()
        }) || self
            .loaded
            .iter()
            .chain(self.imported_from.values())
            .any(|package| {
                self.package_typeshed(package).is_some_and(|typeshed| {
                    typeshed.functions.contains_key("%<-%")
                        || typeshed.functions.contains_key("%->%")
                })
            })
    }
}

fn bind_destructure_pattern(pattern: &Expr, scope: &mut Scope) {
    match pattern {
        Expr::Ident { name, .. } => scope.insert(name.clone(), RType::unknown()),
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "c") => {
            for argument in args {
                bind_destructure_pattern(&argument.value, scope);
            }
        }
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "%<-%") => {
            for argument in args {
                bind_destructure_pattern(&argument.value, scope);
            }
        }
        _ => {}
    }
}

pub(crate) fn embraced_symbol(body: &[Stmt]) -> Option<(&str, Span)> {
    let [Stmt::Expr(Expr::Block { body: inner, .. })] = body else {
        return None;
    };
    let [Stmt::Expr(Expr::Ident { name, span })] = inner.as_slice() else {
        return None;
    };
    Some((name, *span))
}
