use super::callee::{CallHead, CallHeadFunctionEvidence};
use super::*;
use crate::definitions::{S4Call, S4Selection};
use crate::higher_order::s3_group_generic;
use crate::opacity::OpacityReason;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr};
use std::ops::ControlFlow;

mod assertion;
mod checks;
mod cli_template;
mod r6;
mod special_form;

use checks::dimensional_message;
use r6::*;

impl Checker {
    pub(crate) fn infer_call(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        // R fixes the call head before promises can mutate its binding,
        // so an error-assertion wrapper (#344) is recognized here too.
        // The wrapper owns the probe push/pop so early returns in the
        // body cannot leak a span onto the stack.
        if let Some(probe) = self.error_probe_span(func, args, scope) {
            self.assertion_probe_spans.push(probe);
            let result = self.infer_call_body(func, args, scope, span);
            self.assertion_probe_spans.pop();
            result
        } else {
            self.infer_call_body(func, args, scope, span)
        }
    }

    fn infer_call_body(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        if self.capture_references {
            self.enable_eager_reference_argument(func, args, scope, span);
        }
        // Calls may install delayed bindings, not just mutate current values.
        // Preserve environment certainty only for a closed literal constructor.
        let environment_known_before_call = !scope.uncertainty.ops_environment;
        let pure = ops_chooser::pure_literal_constructor(self, func, args, scope);
        if !pure {
            scope.invalidate_literal_values();
            scope.invalidate_ops_environment();
        }
        // R fixes the call head before promises can mutate its binding, so
        // classify the effect and unseen-exit status now, before arguments run.
        let call_unseen_nulls = self.unseen_call_exit_nulls(func, scope);
        self.record_shadowed_diverging_call_head(func, scope);
        let effect = self.call_effect(func, args, scope);
        let call_rebind_mask = self.call_outward_rebind_mask(func, args, scope);
        // Related-location evidence (#672) survives only an audited base
        // call, never an inert user helper or `message()`.
        let keeps_bindings = !(scope.uncertainty.dynamic_bindings
            && scope.uncertainty.unseen_rebinds)
            && Self::call_proves_no_rebind_for_effect(func, &effect);
        let kind = self.base_value_kind(func, args, scope);
        // Classify dynamic binding effects (`assign`, `rm`, `list2env`, etc.)
        // BEFORE evaluating arguments, then apply strictly AFTER so reads like
        // `assign("x", x + 1L)` still resolve to the prior binding.
        let dynamic_symbol_effect = self.classify_dynamic_symbol_effect(func, args, scope);
        let result = self.infer_call_inner(func, args, scope, span, environment_known_before_call);
        self.apply_visible_frame_writes(func, args, scope);
        self.apply_dynamic_symbol_effect(dynamic_symbol_effect);
        let result = match kind {
            Some(kind_result) => {
                if self.capturing_uses() {
                    // `infer_call_inner` may have recorded `Stub` from the
                    // typeshed signature for this head; the base-value kind
                    // replaces that result with ry's own construction, so
                    // explicitly overwrite the origin back to `Inferred`.
                    self.record_call_origin(span, crate::use_facts::TypeOrigin::Inferred);
                }
                kind_result
            }
            None => result,
        };
        let opacity = self.observe_call_opacity(span, &result);
        self.record_call_result(span_of(func), span, &result, opacity);
        scope.uncertainty.unseen_rebinds |= !keeps_bindings;
        scope.uncertainty.prior_base_apply_rebinds |= call_rebind_mask;
        self.apply_call_effect(&effect, scope);
        if !pure {
            scope.invalidate_ops_environment();
        }
        self.tail_unseen_exit_nulls = call_unseen_nulls;
        result
    }

    /// Bitmask of base list-apply / namespace bindings (`REBIND_*`) that
    /// executing this call (or any callback/helper it invokes) may rebind
    /// before subsequent statements run.
    fn call_outward_rebind_mask(&mut self, func: &Expr, args: &[Arg], scope: &Scope) -> u8 {
        if scope.uncertainty.effects
            || (scope.uncertainty.prior_base_apply_rebinds & crate::scope::REBIND_OPAQUE) != 0
        {
            return 0;
        }
        let mut mask = 0u8;
        let mut direct_writes = crate::collect::WriteSet::default();
        crate::collect::collect_callable_binding_write(func, args, &mut direct_writes);
        // Also classify an aliased installer head (e.g. `put <- base::assign; put(...)`).
        if let Some(name) = callee_name(func)
            && let Some(alias) = scope.function_alias(&name)
            && alias != name
        {
            let aliased = Expr::Ident {
                name: alias.to_string(),
                span: span_of(func),
            };
            crate::collect::collect_callable_binding_write(&aliased, args, &mut direct_writes);
            if direct_writes.names.is_empty()
                && !direct_writes.opaque
                && crate::collect::node_installs_bindings(AstNode::Expr(&aliased))
            {
                mask |= crate::scope::REBIND_OPAQUE;
            }
        }
        mask |= direct_writes.rebind_mask();
        if direct_writes.names.is_empty()
            && !direct_writes.opaque
            && crate::collect::node_installs_bindings(AstNode::Expr(func))
        {
            mask |= crate::scope::REBIND_OPAQUE;
        }
        if (mask & crate::scope::REBIND_OPAQUE) != 0 {
            return mask;
        }
        match func {
            Expr::Function { params, body, .. } => {
                mask |= self.body_outward_rebind_mask(params, body);
            }
            _ => match callee_name(func) {
                None => {
                    mask |= self.project_outward_rebind_fallback();
                }
                Some(name) => {
                    let semantic = scope.function_alias(&name).unwrap_or(&name);
                    let bare = crate::semantic_lists::bare_name(semantic);
                    if let Some(function) = self
                        .declaration_helper(semantic_argument_name(semantic), scope, span_of(func))
                        .cloned()
                    {
                        mask |=
                            self.body_outward_rebind_mask(&function.source_params, &function.body);
                    } else if self
                        .call_head_project_function(semantic, bare, scope)
                        .is_some()
                    {
                        mask |= self.project_fn_outward_rebind_mask(bare);
                    } else if scope.is_lexical_function(&name) || scope.is_parameter(&name) {
                        mask |= self.project_outward_rebind_fallback();
                    }
                }
            },
        }
        if (mask & crate::scope::REBIND_OPAQUE) != 0 {
            return mask;
        }
        for arg in args {
            match &arg.value {
                Expr::Function { params, body, .. } => {
                    mask |= self.body_outward_rebind_mask(params, body);
                }
                Expr::Ident { name, .. } => {
                    let semantic = scope.function_alias(name).unwrap_or(name);
                    let bare = crate::semantic_lists::bare_name(semantic);
                    if self.fn_table.functions.live_named(bare).is_some() {
                        mask |= self.project_fn_outward_rebind_mask(bare);
                    } else if scope.is_lexical_function(name)
                        || scope.is_parameter(name)
                        || scope.get(name).is_some_and(|ty| ty.mode == Mode::Function)
                    {
                        mask |= self.project_outward_rebind_fallback();
                    }
                }
                _ => {}
            }
            if (mask & crate::scope::REBIND_OPAQUE) != 0 {
                return mask;
            }
        }
        mask
    }

    fn project_outward_rebind_fallback(&self) -> u8 {
        if self.fn_table.may_install_bindings || self.fn_table.capture_writes.opaque {
            crate::scope::REBIND_OPAQUE
        } else {
            self.fn_table.capture_writes.rebind_mask()
        }
    }

    fn body_outward_rebind_mask(&mut self, params: &[Param], body: &[Stmt]) -> u8 {
        let direct = direct_body_outward_rebind(params, body, &self.fn_table);
        let mut mask = direct.mask;
        if (mask & crate::scope::REBIND_OPAQUE) != 0 {
            return mask;
        }
        for callee in direct.callees {
            mask |= self.project_fn_outward_rebind_mask(&callee);
            if (mask & crate::scope::REBIND_OPAQUE) != 0 {
                return mask;
            }
        }
        mask
    }

    pub(crate) fn user_fn_outward_rebind_summary(
        &self,
        function: &UserFn,
    ) -> (u8, std::collections::BTreeSet<String>) {
        let direct =
            direct_body_outward_rebind(&function.source_params, &function.body, &self.fn_table);
        (direct.mask, direct.callees.into_iter().collect())
    }

    fn project_fn_outward_rebind_mask(&mut self, root: &str) -> u8 {
        self.fn_rebind_cache
            .sync_table(Arc::as_ptr(&self.fn_table) as usize);
        if let Some(&mask) = self.fn_rebind_cache.transitive.get(root) {
            return mask;
        }
        let mut mask = 0u8;
        let mut visited: FxSet<String> = FxSet::default();
        let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        visited.insert(root.to_string());
        queue.push_back(root.to_string());
        while let Some(name) = queue.pop_front() {
            if let Some(&cached) = self.fn_rebind_cache.transitive.get(&name) {
                mask |= cached;
                if (mask & crate::scope::REBIND_OPAQUE) != 0 {
                    break;
                }
                continue;
            }
            let direct = if let Some(entry) = self.fn_rebind_cache.direct.get(&name) {
                entry.clone()
            } else if let Some(function) = self.fn_table.functions.live_named(&name) {
                let entry = direct_body_outward_rebind(
                    &function.source_params,
                    &function.body,
                    &self.fn_table,
                );
                self.fn_rebind_cache
                    .direct
                    .insert(name.clone(), entry.clone());
                entry
            } else {
                continue;
            };
            mask |= direct.mask;
            if (mask & crate::scope::REBIND_OPAQUE) != 0 {
                break;
            }
            for callee in direct.callees {
                if visited.insert(callee.clone()) {
                    queue.push_back(callee);
                }
            }
        }
        self.fn_rebind_cache
            .transitive
            .insert(root.to_string(), mask);
        mask
    }

    /// The span of the probe argument when this call asserts or catches
    /// an error by construction (#344): testthat's `expect_error`,
    /// `expect_warning`, and `expect_snapshot(error = TRUE)`, plus base
    /// `try` and `tryCatch` with an `error` handler. The formals listed
    /// are only those the probe and assertion bindings need; matching
    /// follows R, so named and partial forms bind the same probe as the
    /// positional one. `expect_snapshot` asserts an error only with a
    /// literal `error = TRUE`; any other value may be false at runtime.
    fn error_probe_span(
        &self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<(Span, ProbeKind)> {
        let name = callee_name(func)?;
        let lookup_name = crate::semantic_lists::bare_name(&name);
        if !matches!(
            lookup_name,
            "expect_error" | "expect_warning" | "expect_snapshot" | "tryCatch" | "try"
        ) {
            return None;
        }
        let semantic_name: &str = scope.function_alias(&name).unwrap_or(&name);
        // An alias cannot prove the captured callable is the wrapper.
        if name != semantic_name || is_user_infix_name(semantic_name) {
            return None;
        }
        let (package, formals): (&str, &[&str]) = match lookup_name {
            // Real testthat 3.x formals (R/expect-condition.R), `class`
            // and `inherit` included so partial names bind as in R.
            "expect_error" => (
                "testthat",
                &[
                    "object", "regexp", "class", "...", "inherit", "info", "label",
                ],
            ),
            "expect_warning" => (
                "testthat",
                &[
                    "object", "regexp", "class", "...", "inherit", "all", "info", "label",
                ],
            ),
            // The real signature: `x` is the captured code; there is
            // no `...`, so partial names bind post-`x` formals as in R.
            "expect_snapshot" => (
                "testthat",
                &["x", "cran", "error", "transform", "variant", "cnd_class"],
            ),
            "tryCatch" => ("base", &["expr", "...", "finally"]),
            "try" => ("base", &["expr", "silent", "outFile"]),
            _ => return None,
        };
        if !self.error_wrapper_recognized(&name, func, semantic_name, lookup_name, package, scope) {
            return None;
        }
        let matched = match_arguments(formals, args);
        let arg_named = |param: &str| {
            formals
                .iter()
                .position(|formal| *formal == param)
                .and_then(|idx| matched.arg_for_param(idx))
        };
        let asserts = match lookup_name {
            // `regexp = NA` asserts that NO error/warning occurs, the
            // opposite probe; a proven-`NA` regexp refuses, anything
            // else (absent/`NULL`/string/dynamic) keeps the probe.
            "expect_error" | "expect_warning" => match arg_named("regexp") {
                None => true,
                Some(arg) => !matches!(args[arg].value, Expr::Na(..)),
            },
            // Only literal TRUE asserts: current testthat opens with
            // `check_bool(error)`, so a numeric `error` is rejected
            // before the probe is evaluated and asserts nothing.
            "expect_snapshot" => arg_named("error")
                .is_some_and(|arg| matches!(args[arg].value, Expr::Logical(true, _))),
            // `error` reaches tryCatch via `...`, so R requires the
            // exact name — partial matching only binds real formals. A
            // literal non-function handler (`NULL`, `NA`, `"x"`, `1`,
            // `TRUE`) catches nothing in R -- it errors as "attempt to
            // apply non-function" -- so it does not make `expr` a probe.
            // A `condition` handler catches errors too (the parent
            // class), so it asserts the same way.
            "tryCatch" => args.iter().any(|arg| {
                matches!(arg.name.as_deref(), Some("error" | "condition"))
                    && !matches!(
                        arg.value,
                        Expr::Missing(_)
                            | Expr::Null(_)
                            | Expr::Na(..)
                            | Expr::Logical(..)
                            | Expr::Integer(..)
                            | Expr::Double(..)
                            | Expr::String(..)
                    )
            }),
            _ => true,
        };
        if !asserts {
            return None;
        }
        let probe = matched.arg_for_param(0)?;
        let kind = if lookup_name == "expect_warning" {
            ProbeKind::Warning
        } else {
            ProbeKind::Error
        };
        Some((span_of(&args[probe].value), kind))
    }

    /// Whether the callee is the real testthat/base wrapper rather than
    /// a masked same-named function. Proven provenance decides most
    /// calls. Under ambient uncertainty the expected package must be
    /// attached (the state of real test files, where testthat is on the
    /// search path and its exports are external bindings) and no
    /// concrete mask may be visible: a project or lexical definition, a
    /// formal, a function-valued binding, another package's import, a
    /// user stub for the package, or an unknown data mask all refuse.
    /// A qualified call requires proven provenance, so a masked `::`
    /// never qualifies. This mirrors the testthat block verbs, which
    /// also apply their semantics under ambient uncertainty once a
    /// project-local definition is excluded.
    fn error_wrapper_recognized(
        &self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        package: &str,
        scope: &Scope,
    ) -> bool {
        use crate::resolve::SpecialCallProvenance;
        match self.special_call_provenance(name, func, semantic_name, lookup_name, package, scope) {
            SpecialCallProvenance::Proven => true,
            SpecialCallProvenance::Ordinary => false,
            SpecialCallProvenance::AmbientUncertainty | SpecialCallProvenance::Unknown => {
                // R's function-mode lookup skips a binding known to hold
                // data, so only a possibly-function binding can mask.
                // Positive match on the possibly-function modes, so a
                // future data mode does not silently count as callable.
                let binding_may_be_function = scope
                    .get(semantic_name)
                    .is_some_and(|ty| ty.fn_sig().is_some() || ty.mode.may_be_function());
                !has_double_colon(semantic_name)
                    && !scope.data_mask_unknown
                    && !scope.is_parameter(semantic_name)
                    && scope.lexical_definition(semantic_name).is_none()
                    && !self.fn_table.functions.binds(semantic_name)
                    && !binding_may_be_function
                    && !ry_typeshed::has_user_stub(&self.user_stubs, package)
                    && !ry_typeshed::has_user_stub(&self.user_stubs, "base")
                    && self
                        .imported_from
                        .get(semantic_name)
                        .is_none_or(|imported| imported == package)
                    && (package == "base"
                        || self.bare_loaded.contains(package)
                        || self.loaded.contains(package))
            }
        }
    }

    /// Whether an atomic constructor call (`c`, `list`, `data.frame`, `t`,
    /// `as.data.frame`) resolves to base rather than a qualified external
    /// package (`otherpkg::t`), a project/lexical helper, or an import from
    /// another package (#924). Unlike `error_wrapper_recognized`, user base
    /// stubs do not disable base constructors.
    fn base_constructor_recognized(
        &self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        scope: &Scope,
    ) -> bool {
        if let Some((pkg, _)) = crate::resolve::split_qualified(semantic_name) {
            return pkg == "base"
                && !matches!(func, Expr::String(_, _))
                && name == semantic_name
                && !self.literal_bindings_may_be_shadowed_unassigned(
                    ["::", "`::`", ":::", "`:::`"],
                    scope,
                );
        }
        if name != semantic_name {
            return false;
        }
        !scope.is_parameter(semantic_name)
            && scope.lexical_definition(semantic_name).is_none()
            && !self.fn_table.functions.binds(semantic_name)
            && self
                .imported_from
                .get(semantic_name)
                .is_none_or(|imported| imported == "base")
            && !scope
                .get(semantic_name)
                .is_some_and(|ty| ty.fn_sig().is_some() || ty.mode.may_be_function())
    }

    /// Discard declaration-only exact identities after evaluating an
    /// expression whose binding effects cannot be excluded. This extra
    /// invalidation runs only when an adopted contract is selected.
    pub(crate) fn invalidate_declaration_identities(&self, scope: &mut Scope) {
        if self.discarding || !self.declarations.has_contracts() {
            return;
        }
        let mut names = scope
            .lexical_definitions
            .keys()
            .cloned()
            .collect::<FxSet<_>>();
        names.extend(self.adopted_function_names());
        for name in names {
            scope.insert(name, RType::unknown());
        }
    }

    /// Project function names whose definition has an adopted signature.
    pub(crate) fn adopted_function_names(&self) -> impl Iterator<Item = String> + '_ {
        self.fn_table
            .functions
            .live()
            .filter(|(_, function)| {
                self.declarations
                    .target(&function.source_path, function.definition_span)
                    .is_some_and(|decision| decision.signature.is_some())
            })
            .map(|(name, _)| semantic_argument_name(name).to_string())
    }

    pub(crate) fn infer_call_inner(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
        environment_known_before_call: bool,
    ) -> RType {
        // A call to a function literal (IIFE) never reaches the
        // name-based stages below.
        if let Expr::Function { .. } = func {
            return self.infer_function_literal_call(func, args, scope);
        }

        if let Some(result) =
            self.infer_box_call(func, args, scope, span, environment_known_before_call)
        {
            return result;
        }

        if let Some(result) = self.infer_r6_call(func, args, scope, span) {
            return result;
        }

        // Only model direct calls `name(...)`. Pipelines and indirect calls
        // return opaque.
        let Some(name) = callee_name(func) else {
            return self.infer_opaque_callee(func, args, scope, span);
        };

        // RY123: the head itself is a namespace access. A same-spelled
        // local or project function is selected instead (call-head rule),
        // so only an unshadowed qualified head reaches the namespace.
        self.maybe_check_failed_namespace_access(&name, span_of(func), scope);
        self.maybe_check_undeclared_namespace_access(&name, span_of(func), scope);
        self.note_call_head_namespace(span, &name, scope);

        // An explicitly qualified typed package value is known not to be
        // callable. Bare names wait until after lexical callable lookup below,
        // because a local function or function-valued formal may legitimately
        // shadow an attached package constant.
        if has_double_colon(&name)
            && let Some(value_type) = self.resolve_typeshed_value(&name)
        {
            let result = self.emit_not_callable(&name, value_type.mode, span);
            self.infer_args_for_diagnostics(args, scope);
            return result;
        }

        // Callee selection retains the full semantic name and its package.
        // The constructor and dispatch stages also need the bare spelling.
        let semantic_name = scope.function_alias(&name).unwrap_or(&name).to_string();
        let lookup_name = if is_user_infix_name(&semantic_name) {
            // `%::%` is an infix operator, not a namespace-qualified call.
            // Do not split the `::` embedded in its operator spelling.
            semantic_name.clone()
        } else {
            crate::semantic_lists::bare_name(&semantic_name).to_string()
        };
        self.record_call_head(&name, &semantic_name, &lookup_name, span_of(func), scope);
        self.record_symbol_call_head(&name, &semantic_name, &lookup_name, span_of(func), scope);

        // R selects the call head before any builtin semantics apply (#933):
        // a head a local or project binding masks is an ordinary call, so the
        // name-keyed stages below that would otherwise claim it skip it.
        let head_binding = self.call_head_binding(&semantic_name, &lookup_name, scope);
        let head_masked = head_binding.is_local();

        // Any `source()` call reaching `infer_call_inner` in script-entrypoint
        // mode is outside an unconditional top-level statement (branches,
        // loops, nested expressions, or deferred function bodies). Never
        // expand it; record it and degrade conservatively.
        if let Some(state) = self.script_entrypoint.as_mut() {
            if (!head_masked && semantic_name == "source")
                || matches!(semantic_name.as_str(), "base::source" | "base:::source")
            {
                state.note_non_top_level_source(&self.path, span);
                scope.mark_search_path_unknown();
            } else if (!head_masked && semantic_name == "setwd")
                || matches!(semantic_name.as_str(), "base::setwd" | "base:::setwd")
            {
                state.note_setwd();
            }
        }

        if lookup_name == "local"
            && let Some(result) =
                self.infer_local_environment_call(&name, func, &semantic_name, args, scope)
        {
            return result;
        }

        // testthat's block verbs evaluate their body in a fresh child
        // environment (#368). Must run before the argument-inference stage
        // below, whose eager walk would flatten the block into the caller.
        if let Some(result) =
            self.infer_testthat_block_call(&name, func, &semantic_name, &lookup_name, args, scope)
        {
            return result;
        }

        // `foreach(iter = xs, ...) %op% { ... }` evaluates the RHS with each
        // named iteration argument bound. Must run before the unknown-infix
        // quoting stage below, or an unrecognized `%do%`/`%dopar%` would
        // quote the loop body and discard its diagnostics.
        if let Some(t) = self.infer_foreach_infix_call(&semantic_name, args, scope) {
            return t;
        }

        if let Some(t) = self.infer_quoted_infix_call(&semantic_name, args, scope) {
            return t;
        }

        if !head_masked
            && let Some(result) =
                self.infer_injected_call(&semantic_name, &lookup_name, args, scope, span)
        {
            return result;
        }

        // `assign("f", ..., envir = asNamespace("pkg"))` registers an
        // exported name. Must run before the default two-argument `assign`
        // stage below: a call carrying an `envir` control would otherwise be
        // treated as a local rebind.
        if !head_masked
            && let Some(t) = self.infer_namespace_registration_assign(&lookup_name, args, scope)
        {
            return t;
        }

        let base_aggregate = lookup_name == "length"
            && self.boolean_context_span == Some(span)
            && matches!(
                self.special_call_provenance(
                    &name,
                    func,
                    &semantic_name,
                    &lookup_name,
                    "base",
                    scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            );
        let identical_proven = !head_masked
            && lookup_name == "identical"
            && matches!(
                self.special_call_provenance(
                    &name,
                    func,
                    &semantic_name,
                    &lookup_name,
                    "base",
                    scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            );
        if !self.discarding && !head_masked {
            self.check_comparison_inside_aggregate(&lookup_name, args, scope, span, base_aggregate);
            self.check_comparison_inside_math_fn(&lookup_name, args);
            self.check_testthat_self_comparison(
                &name,
                func,
                &semantic_name,
                &lookup_name,
                args,
                scope,
            );
            if crate::semantic_lists::is_dimensional_function(&lookup_name) {
                self.check_dimensional_on_function(func, args, scope);
            }
            self.check_diag_dimension(&name, func, &semantic_name, &lookup_name, args, scope);
            self.check_cli_template(&name, func, &semantic_name, &lookup_name, args, scope);
            self.check_nested_list_rep(&name, &lookup_name, args, scope);
        }

        if matches!(lookup_name.as_str(), "hasArg" | "on.exit") {
            let package = if lookup_name == "hasArg" {
                "methods"
            } else {
                "base"
            };
            let proven = match self.special_call_provenance(
                &name,
                func,
                &semantic_name,
                &lookup_name,
                package,
                scope,
            ) {
                crate::resolve::SpecialCallProvenance::Proven => Some(true),
                // Preserve the existing deferred model under ambient uncertainty.
                // Namespace imports and whole-file attachment metadata do not yet
                // establish call-time lookup. Do not claim RY096 proof here.
                crate::resolve::SpecialCallProvenance::AmbientUncertainty
                    if !ry_typeshed::has_user_stub(&self.user_stubs, package)
                        && !ry_typeshed::has_user_stub(&self.user_stubs, "base") =>
                {
                    Some(false)
                }
                crate::resolve::SpecialCallProvenance::Ordinary
                | crate::resolve::SpecialCallProvenance::AmbientUncertainty => None,
                crate::resolve::SpecialCallProvenance::Unknown => {
                    scope.invalidate_unknown_effects();
                    return RType::unknown();
                }
            };
            if let Some(proven) = proven
                && let Some(t) = self.infer_deferred_call(&lookup_name, args, scope, span, proven)
            {
                return t;
            }
        }

        if !self.discarding
            && matches!(lookup_name.as_str(), "sprintf" | "gettextf")
            && matches!(
                self.special_call_provenance(
                    &name,
                    func,
                    &semantic_name,
                    &lookup_name,
                    "base",
                    scope
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            self.check_printf_format_arity(&lookup_name, args);
        }

        if let Some(t) = self.infer_nse_quoting_call(
            &semantic_name,
            &lookup_name,
            head_binding,
            args,
            scope,
            span,
        ) {
            return t;
        }

        // Proved base switch selects before evaluating its alternatives.
        if lookup_name == "switch"
            && let Some(result) = self.infer_switch_special(
                &name,
                func,
                &semantic_name,
                args,
                scope,
                environment_known_before_call,
            )
        {
            return result;
        }

        // `tryCatch(expr, ..., handler = fun)`: the join of the main
        // expression and all handler return types. Guarded by base provenance
        // so `base::tryCatch(...)` is recognized and local/project/otherpkg
        // definitions are not hijacked (#924).
        if lookup_name == "tryCatch"
            && self.error_wrapper_recognized(
                &name,
                func,
                &semantic_name,
                &lookup_name,
                "base",
                scope,
            )
        {
            return self.infer_trycatch_call(args, scope);
        }

        // The class-constructor stage: `structure`, `factor`, S4 `new`.
        if let Some(t) = self.infer_class_constructor_call(
            &name,
            func,
            &semantic_name,
            &lookup_name,
            args,
            scope,
        ) {
            return t;
        }

        if let Some(t) = self.infer_s4_generator_call(&name, &semantic_name, args, scope) {
            return t;
        }

        if self.fn_table.s7_operators.has_class_defs()
            && name == semantic_name
            && !has_double_colon(&semantic_name)
            && scope.data_mask.is_none()
            && !scope.is_lexical_parameter(&lookup_name)
            && !self.fn_table.may_install_bindings
            && !self.fn_table.functions.binds(&lookup_name)
            && !(scope.is_file_frame() && scope.get(&lookup_name).is_none())
            && self.fn_table.r6.uses.get(&lookup_name).is_some_and(|uses| {
                uses.bindings == 1 && !uses.modified && !uses.replaced && !uses.dynamic_writes
            })
            && let Some(class_name) = self
                .fn_table
                .s7_operators
                .constructor_class_name(self.package_facts.source_package.as_deref(), &lookup_name)
                .map(str::to_string)
        {
            for argument in args {
                self.infer(&argument.value, scope);
            }
            return RType::unknown().with_class(ClassVector::guard(&class_name));
        }

        // `assign`/`delayedAssign` into the current frame bind the target name.
        if !head_masked
            && let Some(t) = self
                .infer_local_assign_call(&semantic_name, args, scope)
                .or_else(|| self.infer_local_delayed_assign_call(&semantic_name, args, scope))
        {
            return t;
        }

        // NSE verbs (`subset`, `with`, `within`, `transform`) evaluate
        // their expression arguments in a data-mask scope. Must run
        // before the argument-inference stage below, whose eager infer
        // loop would emit spurious RY010 for every column reference.
        // A masked head keeps the stub's evaluation metadata in the
        // argument stage, so its data-mask arguments stay quiet.
        if !head_masked && let Some(t) = self.infer_schema_call(&semantic_name, args, scope) {
            return t;
        }

        // The argument-inference stage.
        let mut call = self.infer_argument_types(
            &name,
            func,
            &semantic_name,
            &lookup_name,
            args,
            scope,
            span,
            identical_proven,
        );

        if identical_proven {
            self.check_identical_list_subset(args, &call.arg_types, &call.arg_base_list_origins);
        }

        // The argument-validation stage.
        self.check_call_arguments(
            &name,
            &lookup_name,
            &call.head,
            &call.arg_types,
            &call.arg_origins,
            args,
            scope,
            span,
        );

        // RY124 reads the same resolved head, so masked and dynamic
        // callees stay silent exactly where the arity checks do.
        self.check_top_level_network_call(
            &name,
            func,
            &semantic_name,
            &lookup_name,
            &call.head,
            args,
            scope,
            span,
        );

        // The dynamic-loader stage; also records `locally_shadows_stub`
        // on the resolution for the assertion stage below.
        self.note_dynamic_loader_scope(&name, &mut call, args, scope);

        // Assertion narrowing must run before the dispatch tail below:
        // `assert_that`/`stopifnot` calls also resolve as ordinary typeshed
        // or FnTable functions, and the tail would return their result type
        // without narrowing the subject binding.
        // Provenanced stub assertions (`checkmate::assert_*`, `rlang::check_*`,
        // `vctrs::vec_assert`) run before the legacy `assert_*_scalar` fallback
        // so bare calls after `library(checkmate)` or `importFrom(...)` use
        // full stub guards (`null.ok`, `add`, `RY092`, return type).
        if let Some(t) = self.infer_stub_assertion_call(&name, &lookup_name, &call, args, scope) {
            return t;
        }
        // A masking binding's body does not guarantee the narrowing.
        if !head_masked
            && let Some(t) = self.infer_assert_scalar_call(&semantic_name, &call, args, scope)
        {
            return t;
        }
        // An alias (`sn <- stopifnot`) asserts; a masked head does not.
        if !head_masked {
            self.apply_assertion_predicates(&semantic_name, args, scope);
        }

        // A project `UseMethod` generic returns whatever its selected method
        // returns, so dispatch before the lexical stage reads the generic's
        // own opaque return.
        if let Some(receiver) = call.head.generic_receiver {
            if self.caller_method_may_shadow(&lookup_name, &call.arg_types[receiver], scope) {
                return RType::unknown();
            }
            let mut dispatch_args = call.arg_types.clone();
            dispatch_args[..=receiver].rotate_right(1);
            if let Some(rt) = self.try_s3_dispatch(&lookup_name, &dispatch_args, span) {
                return rt;
            }
            if dispatch_args[0].class().is_unknown() {
                self.note_opaque_call(span, OpacityReason::S3UnknownClass, &lookup_name);
            }
        }

        if call.head.script_bound
            && let Some(state) = self.script_entrypoint.as_mut()
        {
            state.propagate_fn_effects(&lookup_name, scope);
        }

        // A contract describes the selected definition, which is also the
        // lexical binding whenever one exists.
        if let Some(result) = self.contract_return(&call.head, args, &call.arg_types) {
            return result;
        }

        // The lexical-callable stage. Must run before the constructor and
        // dispatch stages below so a local binding shadows a same-named
        // builtin (R's lexical scoping).
        if let Some(t) = self.infer_lexical_callable_call(
            &name,
            args,
            &call.arg_types,
            &call.arg_origins,
            span,
            &call.head,
        ) {
            return t;
        }

        // A qualified call (`pkg::fun(...)` / `pkg:::fun(...)`) executes
        // through the `::` / `:::` operator. If those operators may be
        // shadowed in scope, neither base constructors nor package stubs
        // describe the result (#924).
        if has_double_colon(&semantic_name)
            && self
                .literal_bindings_may_be_shadowed_unassigned(["::", "`::`", ":::", "`:::`"], scope)
        {
            return RType::unknown();
        }

        // No lexical callable won. A bare typed package value is a
        // non-function call, not a zero-argument function signature --
        // but only when no function of that name is reachable anywhere
        // (#384): package-own definitions live in the FnTable, and R's
        // function-mode call lookup skips the dataset binding in favor
        // of any such outward function. An uncertain outward state
        // (open search path, unenumerable data mask) silences too.
        if matches!(
            call.head.function_evidence,
            CallHeadFunctionEvidence::Diagnose
        ) && call.head.lexical_binding.is_none()
            && let Some(value_type) = self.resolve_typeshed_value(&name)
        {
            return self.emit_symbol_not_callable(&name, value_type.mode, span);
        }

        // S4 dispatch runs before constructors so an explicit `setMethod`
        // wins over any base fast path. Non-generic base constructors
        // (`list`, `data.frame`) run before user S3 dispatch because they do
        // not dispatch S3 methods (`list.foo` must never hijack `list(x)`),
        // while S3-generic constructors (`c`, `t`, `as.data.frame`) run after
        // user S3 dispatch so `t.foo` / `c.foo` / `as.data.frame.foo` win
        // over base's fast path (#924).
        if self.fn_table.functions.s4().has_dispatch_candidates() {
            let instances: Vec<bool> = args
                .iter()
                .map(|argument| self.is_proven_new_call(&argument.value, scope))
                .collect();
            let s4_call = S4Call {
                head: Callee::parse(&semantic_name),
                own_package: self.package_facts.source_package.as_deref(),
                args,
                arg_types: &call.arg_types,
                instances: &instances,
                core_formals: self
                    .typeshed
                    .function(&lookup_name)
                    .map(|signature| signature.params.as_slice()),
            };
            match self.fn_table.functions.select_s4(s4_call) {
                S4Selection::Method(method) => return self.read_return_slot(method.return_slot),
                S4Selection::Uncertain => {
                    self.note_opaque_call(span, OpacityReason::S4Uncertain, &semantic_name);
                    return RType::unknown();
                }
                S4Selection::NoCandidate => {}
            }
        }

        let base_constructor_ok = call.head.user_function().is_none()
            && self.base_constructor_recognized(&name, func, &semantic_name, scope);

        if base_constructor_ok
            && let Some(t) =
                self.infer_non_generic_constructor_call(&lookup_name, args, &call.arg_types)
        {
            return t;
        }

        if base_constructor_ok && lookup_name == "match.arg" {
            return self.infer_match_arg_call(args, &call.arg_types);
        }

        if let Some(first) = call.arg_types.first()
            && let Some((rt, method)) = self.user_s3_dispatch(&lookup_name, first)
        {
            if self.capturing_uses() {
                // This resolver reads project methods only, so an earlier
                // class with a stub or registered method would win in R.
                let selected = method
                    .filter(|method| {
                        self.earlier_classes_miss(&lookup_name, first, method.class_index)
                    })
                    .map(|method| self.s3_method(method.name, method.site));
                if let Some(selected) = selected {
                    self.record_s3_method(span, selected, first.class());
                } else if first.class().is_unknown() {
                    // A registration for the generic answers before
                    // `try_s3_dispatch` could note the candidates.
                    let generics = crate::higher_order::s3_dispatch_generics(&lookup_name);
                    self.record_s3_candidates(span, &generics);
                }
            }
            return rt;
        }

        if base_constructor_ok
            && let Some(t) =
                self.infer_generic_constructor_call(&lookup_name, args, &call.arg_types)
        {
            return t;
        }

        // S3 dispatch: when a known generic is called with a classed
        // first argument, look up `(generic, class)` in the S3 method
        // table (walking the class vector, then the Math/Summary group
        // fallback). On a hit, return the method's inferred return type.
        // On a miss with a *known* class, emit RY050. On a miss with an
        // unknown or empty class, fall through (we can't say anything).
        // The prefix-stripped `lookup_name` is used so `base::print(x)`
        // dispatches as `print`.
        if self.typeshed.has_s3_generic(&lookup_name) || s3_group_generic(&lookup_name).is_some() {
            if let Some(rt) = self.try_s3_dispatch(&lookup_name, &call.arg_types, span) {
                return rt;
            }
            if call
                .arg_types
                .first()
                .is_some_and(|argument| argument.class().is_unknown())
            {
                // No stub at all is a missing stub, not a dispatch failure.
                if call.head.is_unresolved() {
                    self.note_missing_stub(span, &semantic_name, &lookup_name, scope);
                } else if call.head.selects_stub() {
                    self.note_s3_unknown_class(span, &semantic_name, &lookup_name, args);
                }
                return RType::unknown();
            }
        }

        // Higher-order built-ins (`lapply`, `sapply`, `vapply`, `Map`,
        // `Reduce`, `Filter`, ...): model the callback to infer the
        // result type; the callback body is walked first so RY010 on an
        // unbound name inside it still fires. Must run before the
        // FnTable stage below so a project-local `lapply` wrapper still
        // gets callback inference.
        if let Some(signature) = call.head.signature()
            && let Some(result) = self.infer_higher_order_call(
                &semantic_name,
                signature,
                call.head.base_list_apply,
                args,
                &call.arg_types,
                scope,
                span,
            )
        {
            // A stub degraded for version drift walks its callback, but
            // claims no result beyond a frame's class (#811).
            return if signature.is_return_degraded() {
                crate::nse::degraded_result(&result)
            } else {
                result
            };
        }

        // User functions: the refined FnTable return slot (stabilized by
        // the fixpoint loop in `check()`; refining on demand would risk
        // exponential blowup).
        if let Some(function) = call.head.user_function() {
            let result = self.read_return_slot(function.return_slot);
            // A callee without a computed return yet has no known way to
            // return, so this path contributes nothing to merges. A
            // qualified call may name another package's same-named function.
            if !has_double_colon(&name) && self.uncomputed_returns.contains(&function.return_slot) {
                scope.unreachable = true;
            }
            return result;
        }

        // The literal-length constructor stage: `vector`, `rep`, `seq`.
        // Must run after the FnTable stage above so a user-defined
        // `rep`/`seq` still wins, and before the typeshed stage below so
        // the literal-pinned length beats the conservative stub.
        if let Some(t) = self.infer_literal_length_call(&lookup_name, args, &call.arg_types) {
            return t;
        }

        // The test-template mode stage: a signature declaring a
        // `return_mode` `test_template` rule (`base::ifelse`) seeds its
        // result from the test vector, so the declared branch-mode join
        // collapses to logical when the test may be empty or is all-NA
        // (RY106). Runs after every dispatch shape above so only a call
        // that reaches the plain typeshed stage is claimed.
        if let Some(signature) = call.head.signature()
            && signature.return_mode.is_some()
            && let Some(result) = self.infer_test_template_call(
                &lookup_name,
                signature,
                args,
                &call.arg_types,
                scope,
                span,
            )
        {
            return result;
        }

        // A base integer cast can create an NA even from a finite double.
        // Keep that fact separate from the integer return mode, and decline
        // to model classed inputs whose S3 method may change the result.
        if lookup_name == "as.integer"
            && matches!(
                self.special_call_provenance(
                    &name,
                    func,
                    &semantic_name,
                    &lookup_name,
                    "base",
                    scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
            && let Some(input) = call.arg_types.first()
        {
            use ry_core::types::NewNaProvenance;
            let input_facts = input.value_facts();
            let mut result_facts = ry_core::types::ValueFacts {
                prior_na: input_facts.prior_na,
                all_values_known: input_facts.all_values_known,
                ..ry_core::types::ValueFacts::default()
            };
            let plain_numeric = matches!(input.mode, Mode::Double | Mode::Integer)
                && !input.class().is_unknown()
                && !input.class().has_known_class();
            let mut introduced_here = false;
            result_facts.new_na = match input_facts.numeric_bounds.filter(|_| plain_numeric) {
                Some((low, high)) => {
                    let low = f64::from_bits(low);
                    let high = f64::from_bits(high);
                    if low <= -2_147_483_648.0 || high >= 2_147_483_648.0 {
                        introduced_here = true;
                        if (low >= 2_147_483_648.0 || high <= -2_147_483_648.0)
                            && !input_facts.prior_na
                        {
                            NewNaProvenance::ProvenOnly
                        } else {
                            NewNaProvenance::ProvenContains
                        }
                    } else {
                        result_facts.numeric_bounds =
                            Some((low.trunc().to_bits(), high.trunc().to_bits()));
                        input_facts.new_na
                    }
                }
                None if matches!(
                    input_facts.new_na,
                    NewNaProvenance::ProvenContains | NewNaProvenance::ProvenOnly
                ) =>
                {
                    input_facts.new_na
                }
                None if plain_numeric && input_facts.all_values_known => NewNaProvenance::None,
                None if plain_numeric && input.mode == Mode::Integer => input_facts.new_na,
                None if input.mode == Mode::Null
                    || matches!(input.length(), Length::Zero | Length::Known(0)) =>
                {
                    NewNaProvenance::None
                }
                None => NewNaProvenance::Possible,
            };
            let result = RType::new(Mode::Integer, input.length()).with_value_facts(result_facts);
            if introduced_here {
                match &mut self.held_cast {
                    Some(held) if held.span == span => held.warned = true,
                    _ => self.emit_integer_range_loss(span),
                }
            }
            return result;
        }

        // The typeshed stage: a qualified call (`pkg::fun`) resolves
        // against `load_package(pkg)`; an unqualified call falls back
        // from base to loaded packages (reverse load order).
        if let Some(sig) = call.head.signature() {
            let mut result = self.apply_sig(sig, &call.arg_types, args);
            // Non-passthrough `arg0` stubs (`setNames`, `unname`, `rev`, `head`,
            // `tail`, `unique`, ...) can alter list names, order, or length, so
            // a plain list's exact element schema is no longer current.
            if matches!(sig.return_, ReturnSpec::Slot(ReturnSlot::Arg0))
                && result.mode == Mode::List
                && !result.class().contains("data.frame")
                && !matches!(
                    lookup_name.as_str(),
                    "identity" | "invisible" | "force" | "return" | "na.pass"
                )
            {
                result.set_columns(None);
            }
            if self.capturing_uses() {
                self.record_call_origin(span, crate::use_facts::TypeOrigin::Stub);
            }
            return result;
        }

        // Unknown function: opaque.
        if call.head.is_unresolved() {
            self.note_missing_stub(span, &semantic_name, &lookup_name, scope);
        }
        RType::unknown()
    }

    /// A call to a function literal (an IIFE): infer via
    /// `callback_return_type`, which walks the body with the params bound
    /// to the actual argument types.
    fn infer_function_literal_call(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
    ) -> RType {
        let arg_types: Vec<RType> = args
            .iter()
            .map(|a| {
                if let Some(operand) = triple_bang_splice_operand(a) {
                    let _ = self.infer(operand, scope);
                    RType::unknown()
                } else {
                    self.infer(&a.value, scope)
                }
            })
            .collect();
        let result = if let Some(rt) = self.callback_return_type(func, &arg_types, scope) {
            rt
        } else {
            RType::unknown()
        };
        if let Expr::Function { params, body, span } = func {
            self.record_expr_function_symbols(params, body, *span, scope);
        }
        result
    }

    /// A callee that is not a name: a literal value errors at runtime
    /// (RY070); indirect callees stay silent and opaque.
    fn infer_opaque_callee(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        if let Some(mode) = literal_callee_mode(func) {
            self.emit(
                Severity::Error,
                span,
                "RY070",
                format!("cannot call a value of mode `{}`", mode),
            );
            self.infer_args_for_diagnostics(args, scope);
            return RType::unknown();
        }
        self.infer(func, scope);
        for argument in args {
            self.infer_with_injection(&argument.value, scope, Some(InjectionMode::Full));
        }
        RType::unknown()
    }

    /// The argument-inference stage: resolves the call's signatures
    /// (typeshed, inherited S3, project FnTable) and infers each argument's
    /// type, honoring the stub-declared per-parameter evaluation modes.
    /// Whether `name` — bare, `pkg::`/`pkg:::`-qualified for a base-database
    /// standard package, or bound via `importFrom` — is one of the shared base
    /// database's stubless ambient functions, which evaluate their arguments
    /// as usual.
    fn is_ambient_base_callee(&self, name: &str) -> bool {
        let bare = if let Some((pkg, member, op)) = crate::resolve::split_qualified_op(name) {
            if !self.base_database_owns_qualified(pkg, member, op) {
                return false;
            }
            member
        } else if let Some(package) = self.imported_from.get(name) {
            if !self.base_database_owns_qualified(
                package,
                name,
                crate::resolve::QualifierOp::DoubleColon,
            ) {
                return false;
            }
            name
        } else {
            if !self.base_database_symbol_visible_bare(name, crate::resolve::StubLookup::Ordinary) {
                return false;
            }
            name
        };
        self.typeshed.has_ambient_function(bare)
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_argument_types(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        call_span: Span,
        collect_base_list_origins: bool,
    ) -> CallResolution {
        let head = self.resolve_call_head(
            name,
            func,
            semantic_name,
            lookup_name,
            args,
            scope,
            call_span,
        );
        let resolved_sig = head.signature();
        let user_function = head.user_function();
        if let Some(function) = user_function {
            self.record_signature_read(function.return_slot);
        }
        // Only a selected stub proves its masks evaluate over the supplied
        // data's columns. A project, lexical or unknown callee at most
        // inherits the stub's evaluation metadata, so its mask is unknown
        // (#933).
        let mask_unproven = !matches!(head.callee(), ResolvedCallee::Stub(_));
        let supplied_data_mask_source = resolved_sig.and_then(|signature| {
            data_mask_source_arg(signature, args).map(|argument_index| {
                let arg = &args[argument_index];
                let data = if let Some(operand) = triple_bang_splice_operand(arg) {
                    let _ = self.infer(operand, scope);
                    RType::unknown()
                } else {
                    self.infer(&arg.value, scope)
                };
                let mask = if mask_unproven {
                    RType::unknown()
                } else {
                    data.clone()
                };
                (argument_index, data, mask)
            })
        });
        let user_argument_matches = user_function.map(|function| {
            let names: Vec<&str> = function
                .params
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect();
            match_arguments(&names, args)
        });
        let unforced_args = &head.unforced_args;
        // One match for the resolved signature, and only when the signature
        // actually declares per-argument eval modes or tidy-injection modes.
        let declared_binding = resolved_sig
            .filter(|signature| !signature.eval.is_empty() || !signature.injection.is_empty())
            .map(|signature| (signature, match_params(&signature.params, args)));
        let mut arg_types: Vec<RType> = Vec::with_capacity(args.len());
        // Lazily allocated only if any argument actually carries a proven
        // `ValueOrigin`; consumers use `.get(i)` so an empty `Vec` means all `None`.
        let mut arg_origins: Vec<Option<crate::value_origin::ValueOrigin>> = Vec::new();
        let mut arg_base_list_origins: Vec<bool> = if collect_base_list_origins {
            Vec::with_capacity(args.len())
        } else {
            Vec::new()
        };
        let push_origin =
            |origins: &mut Vec<Option<crate::value_origin::ValueOrigin>>,
             index: usize,
             origin: Option<crate::value_origin::ValueOrigin>| {
                if let Some(origin) = origin {
                    if origins.is_empty() {
                        origins.reserve(args.len());
                    }
                    origins.resize(index, None);
                    origins.push(Some(origin));
                }
            };
        for (index, a) in args.iter().enumerate() {
            let declared_mode = declared_binding
                .as_ref()
                .and_then(|(signature, bindings)| eval_mode_for_arg(signature, bindings, index));
            let is_masked_arg = matches!(
                declared_mode,
                Some(EvalMode::DataMask | EvalMode::TidySelect)
            ) && supplied_data_mask_source
                .as_ref()
                .is_some_and(|(source_index, _, _)| *source_index != index);
            let arg_origin = if is_masked_arg {
                None
            } else {
                self.value_origin_for_expr(&a.value, scope)
            };
            let base_list_origin = collect_base_list_origins
                && matches!(
                    &a.value,
                    Expr::Index { base, .. }
                        if matches!(base.as_ref(), Expr::Ident { name, .. } if scope.has_list_origin(name))
                );
            let user_dispatch = head.inherited_s3_metadata
                || user_function.is_some()
                || supplied_data_mask_source
                    .as_ref()
                    .map(|(_, data, _)| data)
                    .or_else(|| arg_types.first())
                    .is_some_and(|first| self.resolves_user_s3_dispatch(lookup_name, first));
            // The user formal this actual bound to (directly or through
            // `...`), looked up once for both the defusing and quoting
            // flags below.
            let user_param = user_argument_matches
                .as_ref()
                .and_then(|matches| matches.param_for_arg[index].or(matches.dots))
                .and_then(|parameter| user_function?.params.get(parameter));
            let injection = declared_binding
                .as_ref()
                .and_then(|(sig, bindings)| {
                    argument_supports_injection_matched(sig, bindings, index)
                })
                .max(user_param.and_then(|parameter| parameter.injection))
                // An unresolved callable may capture its arguments. Absence of
                // metadata cannot prove that repeated negation is evaluated.
                .or_else(|| {
                    (resolved_sig.is_none() && user_function.is_none())
                        .then_some(InjectionMode::Full)
                });
            // Dynamic dots allow name injection on the left of `:=`, even
            // when value arguments accept splicing only.
            let injection = if lookup_name == ":=" && index == 0 && scope.tidy_injection.is_some() {
                Some(InjectionMode::Full)
            } else {
                injection
            };
            if unforced_args.get(index).copied().unwrap_or(false) {
                // R never evaluates this actual, so it gets no diagnostics
                // and no effects on the caller. Its type still serves
                // declared-contract checks.
                let mut unevaluated = scope.independent_execution_scope();
                arg_types.push(self.infer_discarding(&a.value, &mut unevaluated));
                if collect_base_list_origins {
                    arg_base_list_origins.push(false);
                }
                continue;
            }
            if let Some(parameter) = user_param
                && (parameter.quoting
                    || declared_mode.is_none_or(|mode| matches!(mode, EvalMode::Normal)))
                && let forced = user_function
                    .zip(user_argument_matches.as_ref())
                    .is_some_and(|(function, matches)| {
                        omits_forcing_default(&function.params, matches, args, parameter)
                    })
                && let Some(captured) =
                    self.infer_user_param_arg(parameter, forced, &a.value, scope)
            {
                arg_types.push(captured);
                if collect_base_list_origins {
                    arg_base_list_origins.push(false);
                }
                continue;
            }
            if let Some((_, data, _)) = supplied_data_mask_source
                .as_ref()
                .filter(|(source_index, _, _)| *source_index == index)
            {
                arg_types.push(data.clone());
                push_origin(&mut arg_origins, index, arg_origin);
                if collect_base_list_origins {
                    arg_base_list_origins.push(base_list_origin);
                }
                continue;
            }
            // An unnamed `!!!expr` argument is rlang's list-splicing idiom
            // (not triple logical negation) even when a stub or wrapper lacks
            // `injection` metadata. Peel only the three leading `!` operators
            // so the operand is checked under the original injection mode.
            let (value, spliced) = if let Some(operand) = triple_bang_splice_operand(a) {
                (operand, true)
            } else {
                (&a.value, false)
            };
            let inferred = if let Some(mode) = declared_mode {
                match mode {
                    EvalMode::Normal => self.infer_with_injection(value, scope, injection),
                    EvalMode::QuotedSymbol => {
                        if matches!(a.value, Expr::Ident { .. }) {
                            RType::unknown()
                        } else {
                            self.infer_discarding(&a.value, scope)
                        }
                    }
                    EvalMode::QuotedExpression | EvalMode::CapturesPromise => RType::unknown(),
                    EvalMode::DataMask => {
                        // Formula extras evaluate in the caller when their
                        // declared data argument is absent.
                        if let Some(mask) = supplied_data_mask_source
                            .as_ref()
                            .map(|(_, _, mask)| mask.clone())
                            .or_else(|| {
                                resolved_sig
                                    .as_ref()
                                    .is_some_and(|signature| signature.data_mask_source.is_none())
                                    .then(RType::unknown)
                            })
                        {
                            let mut local = self.dplyr_data_mask_scope(scope, &mask);
                            local.insert(".", RType::unknown());
                            if user_dispatch {
                                local = local.with_unknown_data_mask();
                            }
                            self.infer_with_injection(value, &mut local, injection)
                        } else {
                            self.infer_with_injection(value, scope, injection)
                        }
                    }
                    EvalMode::TidySelect => {
                        let mask = supplied_data_mask_source
                            .as_ref()
                            .map(|(_, _, mask)| mask.clone())
                            .unwrap_or_else(RType::unknown);
                        let mut local = self.dplyr_data_mask_scope(scope, &mask);
                        if user_dispatch {
                            local = local.with_unknown_data_mask();
                        }
                        self.infer_tidyselect_expr(value, &mut local, injection)
                    }
                }
            } else if resolved_sig.is_none()
                && user_function.is_none()
                && head.lexical_binding.is_none()
                && !self.is_ambient_base_callee(name)
                && name != ":="
            {
                // No signature, project body, or local binding says how this
                // callee evaluates the actual, and it may quote it (#969). A
                // base function without a stub (`tracemem`) still forces it, and
                // so does `:=`, which R cannot find outside data.table.
                let previous = std::mem::replace(&mut scope.unseen_callee_argument, true);
                let inferred = self.infer_with_injection(value, scope, injection);
                scope.unseen_callee_argument = previous;
                inferred
            } else {
                self.infer_with_injection(value, scope, injection)
            };
            arg_types.push(if spliced { RType::unknown() } else { inferred });
            if !spliced {
                push_origin(&mut arg_origins, index, arg_origin);
            }
            if collect_base_list_origins {
                arg_base_list_origins.push(if spliced { false } else { base_list_origin });
            }
        }
        CallResolution {
            arg_types,
            arg_origins,
            arg_base_list_origins,
            head,
            locally_shadows_stub: false,
        }
    }

    /// The dynamic-loader stage: scope-populating calls suppress
    /// unbound-name diagnostics only in the lexical scope they can
    /// actually populate. Records `locally_shadows_stub` on the
    /// resolution for the stub-assertion stage below.
    fn note_dynamic_loader_scope(
        &self,
        name: &str,
        resolution: &mut CallResolution,
        args: &[Arg],
        scope: &mut Scope,
    ) {
        let needs_shadow_check = match resolution.head.signature() {
            None => true,
            Some(sig) => {
                sig.scope_effect.is_some()
                    || sig.conditional_scope_effect.is_some()
                    || sig.assertion.is_some()
                    || resolution.head.stub_package().is_some()
            }
        };
        if !needs_shadow_check {
            return;
        }
        resolution.locally_shadows_stub = !has_double_colon(name)
            && scope.get(name).is_some()
            && scope.function_alias(name).is_none();
        if !resolution.locally_shadows_stub
            && (has_double_colon(name) || resolution.head.user_function().is_none())
            && resolution.head.signature().is_some_and(|signature| {
                scope_effect_populates_current_scope(signature, args, self.in_eager_top_level())
            })
        {
            scope.mark_search_path_unknown();
        }
    }

    /// `UseMethod` looks up methods in the calling environment before the
    /// generic's: a `<generic>.<class>` binding in scope that is not the
    /// table's definition may be the selected method.
    fn caller_method_may_shadow(&self, generic: &str, receiver: &RType, scope: &Scope) -> bool {
        for class in receiver.class().as_names().chain(["default"]) {
            let method = format!("{generic}.{class}");
            if scope.get(&method).is_some() {
                return !self
                    .fn_table
                    .functions
                    .live_named(&method)
                    .is_some_and(|function| {
                        function.source_path == self.path
                            && scope.lexical_definition(&method) == Some(function.definition_span)
                    });
            }
            if self.s3_lookup_method(generic, class).is_some() {
                return false;
            }
        }
        false
    }

    /// The lexical-callable stage: a `Function`-typed scope binding with an
    /// inferred `fn_sig` resolves to the signature's return type (this is
    /// what makes `c <- make_counter(); v <- c()` work). Qualified calls
    /// bypass local bindings: `pkg::f()` selects `f` from `pkg`.
    fn infer_lexical_callable_call(
        &mut self,
        name: &str,
        args: &[Arg],
        arg_types: &[RType],
        arg_origins: &[Option<crate::value_origin::ValueOrigin>],
        span: Span,
        head: &CallHead,
    ) -> Option<RType> {
        if has_double_colon(name) {
            return None;
        }
        // In script-entrypoint mode, live top-level definitions are grounded
        // in `(source_path, definition_span)` and refined incrementally across
        // forward references and rebindings; do not let an older `fn_sig` (or
        // `None`) cached in `scope` at definition time mask the refined slot.
        if head.script_bound {
            return None;
        }
        let t = head.lexical_binding.as_ref()?;
        if matches!(t.mode, Mode::Function) {
            if let Some(sig) = &t.fn_sig() {
                return Some((*sig.return_type).clone());
            }
            // Bound function value without an inferred signature:
            // opaque. We do NOT fall through to the FnTable path,
            // because a scope-local binding shadows top-level
            // definitions and we have no way to refine the local
            // one. Returning opaque here is the conservative
            // choice (no false positives, possible false negatives).
            return Some(RType::unknown());
        }
        if let Some(result) = self.callable_function_union(t, args, arg_types, arg_origins) {
            return Some(result);
        }
        // An arithmetic result of unknown mode is not a function either
        // (#972). R's lookup skips it, so with no function of this name
        // anywhere the call fails. Otherwise the binding stays an opaque
        // possible callee, as before. A forced default, installer or
        // frame-reflective call may rebind it out of flow, so any of those
        // keeps it silent too.
        if t.mode.is_unknown()
            && t.value_facts().non_function
            && matches!(head.function_evidence, CallHeadFunctionEvidence::Diagnose)
            && !self.may_rebind_out_of_flow(name)
        {
            return Some(self.emit_arithmetic_not_callable(name, span));
        }
        if head.opaque_callable && head.user_function().is_none() {
            // A binding that may be a function stops R's call lookup, so
            // no same-named stub applies (#722).
            return Some(RType::unknown());
        }
        if !t.mode.is_unknown() {
            // R's function/value namespace separation: when a name is
            // CALLED, R searches the environment chain for a *function*
            // named `name` and skips non-function bindings. So a local
            // non-function binding (e.g. `lengths <- lengths(x)`) does
            // NOT shadow a same-named function in the typeshed or
            // FnTable at a call site. If such a function exists, fall
            // through to the resolution below instead of firing RY070.
            // Only when no function of that name exists anywhere does
            // calling the non-function value warrant RY070; an
            // uncertain outward state also falls through in silence
            // (see `call_head_function_evidence`).
            if matches!(head.function_evidence, CallHeadFunctionEvidence::Diagnose) {
                // RY070: no function of this name is reachable in any
                // frame, so R errors at runtime with
                // "could not find function". Args have already been
                // inferred above, so we just emit and return opaque
                // (re-inferring would double-emit arg diagnostics).
                return Some(self.emit_symbol_not_callable(name, t.mode, span));
            }
            // A function exists elsewhere; fall through to resolve it
            // (the local non-function binding is ignored at the call
            // site, matching R).
        }
        // Opaque: fall through; the name might still resolve via
        // the FnTable or typeshed below.
        None
    }

    /// Returns a value for a union call when some member is a closure.
    /// A union that also holds a non-function (NULL-or-function,
    /// value-or-function) is opaque: R's function lookup calls the closure
    /// on its path and skips the other arm, so the call fails only on paths
    /// whose reachability depends on invariants outside the call (#700).
    fn callable_function_union(
        &mut self,
        ty: &RType,
        args: &[Arg],
        arg_types: &[RType],
        arg_origins: &[Option<crate::value_origin::ValueOrigin>],
    ) -> Option<RType> {
        let members = ty.members()?;
        if ty.mode != Mode::Union || !members.iter().any(|member| member.mode == Mode::Function) {
            return None;
        }
        if members.iter().any(|member| member.mode != Mode::Function) {
            return Some(RType::unknown());
        }

        let signatures: Vec<_> = members
            .iter()
            .filter_map(|member| member.fn_sig())
            .collect();
        // Only emit RY092 when every union member has a known signature (an
        // untyped member may accept any argument) and all arguments are plain
        // positional (FunctionSignature::params omits parameter names, so named
        // arguments or forwarded `...` cannot be matched by raw position).
        let all_positional = args
            .iter()
            .all(|arg| arg.name.is_none() && !self.is_forwarded_dots(arg));
        if all_positional && signatures.len() == members.len() {
            for (index, actual) in arg_types.iter().enumerate() {
                let expected: Vec<_> = signatures
                    .iter()
                    .filter_map(|signature| signature.params.get(index))
                    .collect();
                if expected.len() == signatures.len()
                    && !expected.is_empty()
                    && expected
                        .iter()
                        .all(|expected| types_provably_incompatible(actual, expected))
                {
                    let mut related = Vec::new();
                    if let Some(Some(origin)) = arg_origins.get(index) {
                        origin.push_related(&mut related);
                    }
                    self.emit_related(
                        Severity::Error,
                        args[index].span,
                        "RY092",
                        format!(
                            "argument {} is `{}`, incompatible with every callable union member",
                            index + 1,
                            actual.mode
                        ),
                        related,
                    );
                }
            }
        }

        let returns = members.iter().map(|member| {
            member
                .fn_sig()
                .map(|signature| (*signature.return_type).clone())
                .unwrap_or_else(RType::unknown)
        });
        Some(join_all(returns))
    }

    /// Emit RY070 for a value-expression head (`pkg::value()`) whose
    /// typeshed type is known to be a non-function value, and return
    /// the opaque result every such site yields. Qualified `::` lookup
    /// fetches the value itself, so R's error here is
    /// "attempt to apply non-function", not a function-mode miss.
    fn emit_not_callable(&mut self, name: &str, mode: Mode, span: Span) -> RType {
        self.emit(
            Severity::Error,
            span,
            "RY070",
            format!("`{}` is `{}`, not a function; cannot call it", name, mode),
        );
        RType::unknown()
    }

    /// Whether something outside the statement flow may rebind `name`
    /// before a call through it (#972). In a function: a forced default, an
    /// installer, or a frame-reflective call in an enclosing frame. At top
    /// level: any installer or frame-reflective call in the project.
    fn may_rebind_out_of_flow(&self, name: &str) -> bool {
        if self.in_eager_top_level()
            && (self.fn_table.may_install_bindings
                || self.fn_table.call_sites.contains_key("assign")
                || self.fn_table.call_sites.contains_key("base::assign")
                || self.fn_table.call_sites.contains_key("base:::assign")
                || crate::semantic_lists::FRAME_REFLECTION
                    .iter()
                    .any(|reflect| self.fn_table.call_sites.contains_key(*reflect)))
        {
            return true;
        }
        self.enclosing_formals.iter().any(|frame| {
            frame
                .untracked_writes
                .may_write(semantic_argument_name(name))
        })
    }

    /// RY070 for a bare head bound only to an arithmetic result of unknown
    /// mode. An `Ops` method could in principle return a closure, so the
    /// finding is medium confidence (#972).
    fn emit_arithmetic_not_callable(&mut self, name: &str, span: Span) -> RType {
        let before = self.diagnostics.len();
        self.emit(
            Severity::Error,
            span,
            "RY070",
            format!("could not find function `{name}` (bound here to an arithmetic result)"),
        );
        if let Some(diagnostic) = self.diagnostics.get_mut(before) {
            diagnostic.confidence = diagnostic.confidence.min(Confidence::Medium);
        }
        RType::unknown()
    }

    /// Emit RY070 for a bare symbol call head with no reachable
    /// function binding (#381). R's function-mode lookup skips the
    /// non-function bindings, so the reachable runtime error is exactly
    /// R's own: the function is not found. Value-expression heads keep
    /// [`Self::emit_not_callable`].
    fn emit_symbol_not_callable(&mut self, name: &str, mode: Mode, span: Span) -> RType {
        self.emit(
            Severity::Error,
            span,
            "RY070",
            format!("could not find function `{name}` (bound here as `{mode}`)"),
        );
        RType::unknown()
    }

    /// Infer every argument of a call for diagnostics only, discarding the
    /// types. The shared tail of the call paths that reject a call shape
    /// before argument types are needed.
    pub(crate) fn infer_args_for_diagnostics(&mut self, args: &[Arg], scope: &mut Scope) {
        for argument in args {
            let _ = self.infer(&argument.value, scope);
        }
    }
}

/// Inferred actuals paired with the call head selected before evaluation.
struct CallResolution {
    arg_types: Vec<RType>,
    arg_origins: Vec<Option<crate::value_origin::ValueOrigin>>,
    arg_base_list_origins: Vec<bool>,
    head: CallHead,
    locally_shadows_stub: bool,
}

pub(crate) fn is_user_infix_name(name: &str) -> bool {
    name.len() > 2 && name.starts_with('%') && name.ends_with('%')
}

/// If `arg` is an unparenthesized, unnamed `!!!expr` splice argument (three
/// nested unary `!` operators), return `expr` after peeling exactly three `!`
/// operators so nested expressions keep the original injection mode.
fn triple_bang_splice_operand(arg: &Arg) -> Option<&Expr> {
    if arg.name.is_some() {
        return None;
    }
    let Expr::UnaryOp {
        op: UnaryOpKind::Not,
        expr: second,
        span: outer_span,
    } = &arg.value
    else {
        return None;
    };
    if arg.span != *outer_span {
        return None;
    }
    let Expr::UnaryOp {
        op: UnaryOpKind::Not,
        expr: third,
        span: second_span,
    } = second.as_ref()
    else {
        return None;
    };
    let Expr::UnaryOp {
        op: UnaryOpKind::Not,
        expr: operand,
        span: third_span,
    } = third.as_ref()
    else {
        return None;
    };
    if second_span.end != outer_span.end || third_span.end != outer_span.end {
        return None;
    }
    Some(operand.as_ref())
}

fn env_member_target_rebind_bit(target: &Expr) -> u8 {
    let Expr::Index { kind, args, .. } = target else {
        return 0;
    };
    match (kind, args.first().map(|a| &a.value)) {
        (IndexKind::Dollar, Some(Expr::Ident { name, .. })) => {
            crate::scope::base_apply_rebind_bit(name)
        }
        (
            IndexKind::Dollar | IndexKind::Double | IndexKind::Single,
            Some(Expr::String(name, _)),
        ) => crate::scope::base_apply_rebind_bit(name),
        // Environments cannot be indexed by numeric or logical literals in R.
        (
            IndexKind::Double | IndexKind::Single,
            Some(Expr::Integer(..) | Expr::Double(..) | Expr::Logical(..)),
        ) => 0,
        (IndexKind::Double | IndexKind::Single, _) => crate::scope::REBIND_OPAQUE,
        _ => 0,
    }
}

/// Direct outward rebind mask and unique live project callees referenced by a
/// single function body (and its default parameter expressions).
fn direct_body_outward_rebind(params: &[Param], body: &[Stmt], fn_table: &FnTable) -> DirectRebind {
    let mut mask = 0u8;
    let mut writes = crate::collect::WriteSet::default();
    let mut callees: FxSet<String> = FxSet::default();
    let mut inspect_node = |node: AstNode<'_>| {
        crate::collect::note_outward_write(node, &mut writes);
        if let AstNode::Stmt(Stmt::Assign { target, .. }) = node {
            mask |= env_member_target_rebind_bit(target);
        } else if let AstNode::Expr(Expr::BinOp {
            op: BinOpKind::Assign | BinOpKind::SuperAssign,
            lhs,
            ..
        }) = node
        {
            mask |= env_member_target_rebind_bit(lhs);
        }
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node {
            if crate::collect::node_installs_bindings(AstNode::Expr(func)) {
                let mut call_writes = crate::collect::WriteSet::default();
                crate::collect::collect_callable_binding_write(func, args, &mut call_writes);
                if call_writes.names.is_empty() && !call_writes.opaque {
                    mask |= crate::scope::REBIND_OPAQUE;
                }
            }
            if let Some(name) = callee_name_str(func) {
                let bare = crate::semantic_lists::bare_name(name);
                if fn_table.functions.live_named(bare).is_some() {
                    callees.insert(bare.to_string());
                }
            }
            for arg in args {
                if let Expr::Ident { name, .. } = &arg.value {
                    let bare = crate::semantic_lists::bare_name(name);
                    if fn_table.functions.live_named(bare).is_some() {
                        callees.insert(bare.to_string());
                    }
                }
            }
        }
    };
    for default in params.iter().filter_map(|param| param.default.as_ref()) {
        let _ = walk_expr(default, Walk::ALL, |node, _| {
            inspect_node(node);
            ControlFlow::<(), Descend>::Continue(Descend::Into)
        });
    }
    let _ = ry_core::walk::walk_stmts(body, Walk::ALL, |node, _| {
        inspect_node(node);
        ControlFlow::<(), Descend>::Continue(Descend::Into)
    });
    DirectRebind {
        mask: mask | writes.rebind_mask(),
        callees: callees.into_iter().collect(),
    }
}

/// Borrowed form of [`callee_name`] avoiding a `String` clone on hot paths.
pub(crate) fn callee_name_str(func: &Expr) -> Option<&str> {
    match func {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.as_str()),
        _ => None,
    }
}

/// The callee of a direct call, spelled as an identifier or a string
/// literal head (R permits `"fn"(...)`). Indirect callees have no name.
pub(crate) fn callee_name(func: &Expr) -> Option<String> {
    callee_name_str(func).map(str::to_owned)
}

fn scope_effect_populates_current_scope(
    signature: &FunctionSig,
    args: &[Arg],
    top_level: bool,
) -> bool {
    if matches!(signature.scope_effect, Some(ScopeEffect::UnknownBindings)) {
        return true;
    }
    let Some(ConditionalScopeEffect {
        effect: ScopeEffect::UnknownBindings,
        current_scope_when,
        default_current_scope: DefaultCurrentScope::TopLevel,
    }) = signature.conditional_scope_effect.as_ref()
    else {
        return false;
    };
    let Some(index) = bound_argument_index(&signature.params, args, &current_scope_when.param)
    else {
        return top_level;
    };
    match &args[index].value {
        Expr::Logical(value, _) => *value == current_scope_when.equals,
        // An environment-valued or opaque control can be the caller frame;
        // preserve the loader's conservative, silence-over-noise policy.
        _ => true,
    }
}
