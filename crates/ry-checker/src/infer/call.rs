use super::callee::{CallHead, CallHeadFunctionEvidence};
use super::*;
use crate::definitions::{S4Call, S4Selection};
use crate::higher_order::s3_group_generic;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr};
use std::ops::ControlFlow;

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
        // classify the effect now and apply it after the call is checked.
        let effect = self.call_effect(func, args, scope);
        // Related-location evidence (#672) survives only an audited base
        // call, never an inert user helper or `message()`.
        let keeps_bindings = !(scope.uncertainty.dynamic_bindings
            && scope.uncertainty.unseen_rebinds)
            && self.call_proves_no_rebind(func, args, scope);
        let kind = self.base_value_kind(func, args, scope);
        let result = self.infer_call_inner(func, args, scope, span, environment_known_before_call);
        self.apply_visible_frame_writes(func, args, scope);
        let result = kind.unwrap_or(result);
        scope.uncertainty.unseen_rebinds |= !keeps_bindings;
        self.apply_call_effect(&effect, scope);
        if !pure {
            scope.invalidate_ops_environment();
        }
        result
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
                    .is_some_and(|ty| ty.fn_sig.is_some() || ty.mode.may_be_function());
                !semantic_name.contains("::")
                    && !scope.data_mask_unknown
                    && !scope.is_parameter(semantic_name)
                    && scope.lexical_definition(semantic_name).is_none()
                    && !self.fn_table.functions.binds(semantic_name)
                    && !binding_may_be_function
                    && !self.user_stubs.contains_key(package)
                    && !self.user_stubs.contains_key("base")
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
                && !self.literal_bindings_may_be_shadowed(
                    ["::", "`::`", ":::", "`:::`"],
                    &HashSet::new(),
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
                .is_some_and(|ty| ty.fn_sig.is_some() || ty.mode.may_be_function())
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

        // Only model direct calls `name(...)`. Pipelines and indirect calls
        // return opaque.
        let Some(name) = callee_name(func) else {
            return self.infer_opaque_callee(func, args, scope, span);
        };

        // RY123: the head itself is a namespace access. A same-spelled
        // local or project function is selected instead (call-head rule),
        // so only an unshadowed qualified head reaches the namespace.
        self.maybe_check_failed_namespace_access(&name, span_of(func), scope);

        // An explicitly qualified typed package value is known not to be
        // callable. Bare names wait until after lexical callable lookup below,
        // because a local function or function-valued formal may legitimately
        // shadow an attached package constant.
        if name.contains("::")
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

        if let Some(result) =
            self.infer_injected_call(&semantic_name, &lookup_name, args, scope, span)
        {
            return result;
        }

        // `assign("f", ..., envir = asNamespace("pkg"))` registers an
        // exported name. Must run before the default two-argument `assign`
        // stage below: a call carrying an `envir` control would otherwise be
        // treated as a local rebind.
        if let Some(t) = self.infer_namespace_registration_assign(&lookup_name, args, scope) {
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
        self.check_comparison_inside_aggregate(&lookup_name, args, scope, span, base_aggregate);
        self.check_comparison_inside_math_fn(&lookup_name, args);
        self.check_identical_list_subset(&lookup_name, args, scope);
        self.check_testthat_self_comparison(&name, func, &semantic_name, &lookup_name, args, scope);
        self.check_dimensional_on_function(func, args, scope);
        self.check_diag_dimension(&name, func, &semantic_name, &lookup_name, args, scope);
        self.check_cli_template(&name, func, &semantic_name, &lookup_name, args, scope);
        self.check_nested_list_rep(&name, &lookup_name, args, scope);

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
                    if !self.user_stubs.contains_key(package)
                        && !self.user_stubs.contains_key("base") =>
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

        if matches!(lookup_name.as_str(), "sprintf" | "gettextf")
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

        if let Some(t) =
            self.infer_nse_quoting_call(&semantic_name, &lookup_name, args, scope, span)
        {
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

        // `assign`/`delayedAssign` into the current frame bind the target name.
        if let Some(t) = self
            .infer_local_assign_call(&semantic_name, args, scope)
            .or_else(|| self.infer_local_delayed_assign_call(&semantic_name, args, scope))
        {
            return t;
        }

        // NSE verbs (`subset`, `with`, `within`, `transform`) evaluate
        // their expression arguments in a data-mask scope. Must run
        // before the argument-inference stage below, whose eager infer
        // loop would emit spurious RY010 for every column reference.
        if let Some(t) = self.infer_schema_call(&semantic_name, args, scope) {
            return t;
        }

        // The argument-inference stage.
        let mut call =
            self.infer_argument_types(&name, &semantic_name, &lookup_name, args, scope, span);

        // The argument-validation stage.
        self.check_call_arguments(&name, &lookup_name, &call.head, &call.arg_types, args, span);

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
        if let Some(t) = self.infer_assert_scalar_call(&lookup_name, args, scope) {
            return t;
        }
        if let Some(t) = self.infer_stub_assertion_call(&name, &lookup_name, &call, args, scope) {
            return t;
        }
        self.apply_assertion_predicates(&name, args, scope);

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
        }

        // A contract describes the selected definition, which is also the
        // lexical binding whenever one exists.
        if let Some(result) = self.contract_return(&call.head, args, &call.arg_types) {
            return result;
        }

        // The lexical-callable stage. Must run before the constructor and
        // dispatch stages below so a local binding shadows a same-named
        // builtin (R's lexical scoping).
        if let Some(t) =
            self.infer_lexical_callable_call(&name, args, &call.arg_types, span, &call.head)
        {
            return t;
        }

        // A qualified call (`pkg::fun(...)` / `pkg:::fun(...)`) executes
        // through the `::` / `:::` operator. If those operators may be
        // shadowed in scope, neither base constructors nor package stubs
        // describe the result (#924).
        if semantic_name.contains("::")
            && self.literal_bindings_may_be_shadowed(
                ["::", "`::`", ":::", "`:::`"],
                &HashSet::new(),
                scope,
            )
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
        if call.head.lexical_binding.is_none()
            && let Some(value_type) = self.resolve_typeshed_value(&name)
            && matches!(
                call.head.function_evidence,
                CallHeadFunctionEvidence::Diagnose
            )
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
                .functions
                .get(&lookup_name)
                .map(|signature| signature.params.as_slice()),
        };
        match self.fn_table.functions.select_s4(s4_call) {
            S4Selection::Method(method) => return self.read_return_slot(method.return_slot),
            S4Selection::Uncertain => return RType::unknown(),
            S4Selection::NoCandidate => {}
        }

        let base_constructor_ok = call.head.user_function().is_none()
            && self.base_constructor_recognized(&name, func, &semantic_name, scope);

        if base_constructor_ok
            && let Some(t) =
                self.infer_non_generic_constructor_call(&lookup_name, args, &call.arg_types)
        {
            return t;
        }

        if let Some(rt) = call
            .arg_types
            .first()
            .and_then(|first| self.user_s3_dispatch_return(&lookup_name, first))
        {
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
        if self
            .typeshed
            .globals
            .s3_generics
            .iter()
            .any(|generic| generic == &lookup_name)
            || s3_group_generic(&lookup_name).is_some()
        {
            if let Some(rt) = self.try_s3_dispatch(&lookup_name, &call.arg_types, span) {
                return rt;
            }
            if call
                .arg_types
                .first()
                .is_some_and(|argument| argument.class.is_unknown())
            {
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
                args,
                &call.arg_types,
                scope,
                span,
            )
        {
            return result;
        }

        // User functions: the refined FnTable return slot (stabilized by
        // the fixpoint loop in `check()`; refining on demand would risk
        // exponential blowup).
        if let Some(function) = call.head.user_function() {
            let result = self.read_return_slot(function.return_slot);
            // A callee without a computed return yet has no known way to
            // return, so this path contributes nothing to merges. A
            // qualified call may name another package's same-named function.
            if !name.contains("::") && self.uncomputed_returns.contains(&function.return_slot) {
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
            let mut result = RType::new(Mode::Integer, input.length);
            result.value_facts.prior_na = input.value_facts.prior_na;
            result.value_facts.all_values_known = input.value_facts.all_values_known;
            let plain_numeric = matches!(input.mode, Mode::Double | Mode::Integer)
                && !input.class.is_unknown()
                && !input.class.has_known_class();
            let mut introduced_here = false;
            result.value_facts.new_na =
                match input.value_facts.numeric_bounds.filter(|_| plain_numeric) {
                    Some((low, high)) => {
                        let low = f64::from_bits(low);
                        let high = f64::from_bits(high);
                        if low <= -2_147_483_648.0 || high >= 2_147_483_648.0 {
                            introduced_here = true;
                            if (low >= 2_147_483_648.0 || high <= -2_147_483_648.0)
                                && !input.value_facts.prior_na
                            {
                                NewNaProvenance::ProvenOnly
                            } else {
                                NewNaProvenance::ProvenContains
                            }
                        } else {
                            result.value_facts.numeric_bounds =
                                Some((low.trunc().to_bits(), high.trunc().to_bits()));
                            input.value_facts.new_na
                        }
                    }
                    None if matches!(
                        input.value_facts.new_na,
                        NewNaProvenance::ProvenContains | NewNaProvenance::ProvenOnly
                    ) =>
                    {
                        input.value_facts.new_na
                    }
                    None if plain_numeric && input.value_facts.all_values_known => {
                        NewNaProvenance::None
                    }
                    None if plain_numeric && input.mode == Mode::Integer => {
                        input.value_facts.new_na
                    }
                    None if input.mode == Mode::Null
                        || matches!(input.length, Length::Zero | Length::Known(0)) =>
                    {
                        NewNaProvenance::None
                    }
                    None => NewNaProvenance::Possible,
                };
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
            return self.apply_sig(sig, &call.arg_types, args);
        }

        // Unknown function: opaque.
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
        let arg_types: Vec<RType> = args.iter().map(|a| self.infer(&a.value, scope)).collect();
        if let Some(rt) = self.callback_return_type(func, &arg_types, scope) {
            return rt;
        }
        RType::unknown()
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

    /// Base `local` evaluates `expr` in a fresh environment by default.
    fn infer_local_environment_call(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        use crate::resolve::SpecialCallProvenance;
        match self.special_call_provenance(name, func, semantic_name, "local", "base", scope) {
            SpecialCallProvenance::Ordinary => return None,
            SpecialCallProvenance::Unknown | SpecialCallProvenance::AmbientUncertainty => {
                // The callee may force arguments in the caller or evaluate
                // them in a child.
                let arguments = args.iter().map(|argument| &argument.value);
                return Some(self.infer_writes_opaquely(arguments, true, scope));
            }
            SpecialCallProvenance::Proven => {}
        }
        let bindings = match_arguments(&["expr", "envir"], args);
        if bindings.param_for_arg.iter().any(Option::is_none) {
            return None;
        }
        let expression = bindings.arg_for_param(0)?;
        let block = &args[expression].value;
        let mut child = scope.function_execution_scope();
        if let Some(environment) = bindings.arg_for_param(1) {
            let value = &args[environment].value;
            let caller_environment = matches!(value, Expr::Call { func, args, .. }
                if args.is_empty() && callee_name(func).is_some_and(|name|
                    crate::semantic_lists::bare_name(&name) == "environment"
                    && self.resolves_to_base(&name, scope)));
            self.infer(value, scope);
            if caller_environment {
                // `return()` here leaves only the `eval` behind `local()`
                // (#897): the function goes on, so the return is neither
                // its exit nor the end of its reachable code.
                if calls_return(block) {
                    return Some(self.infer_writes_opaquely([block], false, scope));
                }
                return Some(self.infer(block, scope));
            }
            // An explicit environment can have unrelated bindings and parents.
            child.invalidate_unknown_effects();
        }
        let effects_were_unknown = child.uncertainty.effects;
        let result = self.infer(block, &mut child);
        if child.uncertainty.effects && !effects_were_unknown {
            // Eager nonlocal writes can reach the caller from this child.
            scope.invalidate_unknown_effects();
        }
        // Nested closures defined inside the block may run after `local`
        // returns and climb out through the block's frame (issue #374),
        // so their `<<-` targets reach the caller too -- except the
        // writes an intervening frame's formal intercepts, which the
        // collector prunes.
        index::superassignment_writes_in_expr(block).apply(scope);
        Some(result)
    }

    /// Walk `expressions` in a child frame. Only the names they write lose
    /// their caller-side value facts. With `unproven_callee`, the callee may
    /// not run them in the caller at all, so each write is only a possible
    /// binding that cannot hide a same-named stub (#722).
    fn infer_writes_opaquely<'e>(
        &mut self,
        expressions: impl IntoIterator<Item = &'e Expr>,
        unproven_callee: bool,
        scope: &mut Scope,
    ) -> RType {
        let mut child = scope.function_execution_scope();
        let mark = child.begin_snapshot();
        for expression in expressions {
            self.infer(expression, &mut child);
        }
        // `finish_snapshot` restores the flags, and `load()` / `library()` may have set them.
        let search_path_unknown = child.search_path_unknown;
        let partial_stub_open = child.partial_stub_open;
        let delta = child.finish_snapshot(mark, Default::default());
        scope.uncertainty.effects |= delta.uncertainty.effects;
        scope.search_path_unknown |= search_path_unknown;
        scope.partial_stub_open |= partial_stub_open;
        if delta.data_mask_env_unknown {
            scope.invalidate_data_mask_env();
        }
        for name in delta.changed.into_keys() {
            scope.insert(name.clone(), RType::unknown());
            if unproven_callee {
                scope.possible_block_writes.insert(name);
            }
        }
        RType::unknown()
    }

    /// testthat's block verbs — `test_that(desc, code)` plus the
    /// `describe`/`it` blocks built on the same `test_code` engine —
    /// evaluate the body through `eval(code, new.env(parent =
    /// caller_env))`. Bindings created inside one block never reach a
    /// sibling block or the file top level (#368), so a loop variable in
    /// one `test_that()` must not shadow a package symbol called in
    /// another. The body therefore walks a function-execution child
    /// scope: only `<<-` writes and unknown effects flow back.
    ///
    /// The evaluation contract belongs to these callees, not to braced
    /// arguments in general (#350): `identity({x <- 1})` writes through
    /// to the caller and keeps the ordinary argument path below.
    fn infer_testthat_block_call(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if !crate::semantic_lists::is_testthat_block_verb(lookup_name) {
            return None;
        }
        use crate::resolve::SpecialCallProvenance;
        match self.special_call_provenance(
            name,
            func,
            semantic_name,
            lookup_name,
            "testthat",
            scope,
        ) {
            SpecialCallProvenance::Ordinary => return None,
            SpecialCallProvenance::Unknown | SpecialCallProvenance::AmbientUncertainty => {
                // The callee may be another package's same-named verb
                // whose block runs in the caller. Only names written by
                // the arguments lose their caller-side value facts.
                let mut child = scope.function_execution_scope();
                let mark = child.begin_snapshot();
                for argument in args {
                    self.infer(&argument.value, &mut child);
                }
                let delta = child.finish_snapshot(mark, Default::default());
                scope.uncertainty.effects |= delta.uncertainty.effects;
                if delta.data_mask_env_unknown {
                    scope.invalidate_data_mask_env();
                }
                for changed in delta.changed.into_keys() {
                    scope.insert(changed.clone(), RType::unknown());
                    scope.possible_block_writes.insert(changed);
                }
                return Some(RType::unknown());
            }
            SpecialCallProvenance::Proven => {}
        }
        let formals: Vec<String> = self
            .package_typeshed("testthat")?
            .functions
            .get(lookup_name)?
            .param_names()
            .map(str::to_owned)
            .collect();
        let formals: Vec<&str> = formals.iter().map(String::as_str).collect();
        let bindings = match_arguments(&formals, args);
        if bindings.param_for_arg.iter().any(Option::is_none) {
            return None;
        }
        let code_formal = formals.iter().position(|formal| *formal == "code");
        // The description promise is forced in the caller's frame.
        for (argument, formal) in args.iter().zip(&bindings.param_for_arg) {
            if *formal != code_formal {
                self.infer(&argument.value, scope);
            }
        }
        // The body's value is discarded; test_that returns its own
        // (invisible) logical outcome, which no caller pattern relies on.
        let Some(code) = code_formal.and_then(|formal| bindings.arg_for_param(formal)) else {
            return Some(RType::unknown());
        };
        let mut child = scope.function_execution_scope();
        let effects_were_unknown = child.uncertainty.effects;
        self.infer(&args[code].value, &mut child);
        if child.uncertainty.effects && !effects_were_unknown {
            // Eager nonlocal writes can reach the caller from this child.
            scope.invalidate_unknown_effects();
        }
        // Nested closures defined inside the block may run after the
        // block completes and climb out through its frame (issue #374),
        // so their `<<-` targets reach the caller too -- except the
        // writes an intervening frame's formal intercepts, which the
        // collector prunes.
        index::superassignment_writes_in_expr(&args[code].value).apply(scope);
        Some(RType::unknown())
    }

    /// `foreach(iter = xs, ...) %op% { ... }`: infer the RHS with each
    /// named iteration argument bound. The foreach-shaped LHS is
    /// recognized rather than a fixed `%do%`/`%dopar%` spelling; `%:%`
    /// chains contribute bindings from every constituent foreach call.
    fn infer_foreach_infix_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if !is_user_infix_name(semantic_name) || args.len() != 2 {
            return None;
        }
        let bindings = foreach_iteration_bindings(&args[0].value)?;
        let _ = self.infer(&args[0].value, scope);
        // Sequential `%do%` writes into the caller's frame. Other backends
        // may use a child environment with access to the caller's functions.
        let mut local = if semantic_name == "%do%" {
            scope.independent_execution_scope()
        } else {
            scope.function_execution_scope()
        };
        for binding in bindings {
            local.insert(binding, RType::unknown());
        }
        Some(self.infer(&args[1].value, &mut local))
    }

    /// Unknown custom infix operators are commonly small DSLs that quote
    /// both operands with `match.call()` or `substitute()`. Treating their
    /// operands as ordinary R expressions produces false positives for
    /// DSL-only names and operations (for example lambda.r declarations
    /// and plyr's formula-like helpers). They are language objects, so
    /// infer them only to preserve traversal invariants and never emit a
    /// diagnostic from inside either operand.
    ///
    /// A user-defined operator or a typeshed-known one remains an ordinary
    /// evaluated call: `has_function_anywhere` covers both sources. `.()`
    /// is the analogous quoting helper used by plyr/data.table.
    fn infer_quoted_infix_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if !is_user_infix_name(semantic_name) && semantic_name != "." {
            return None;
        }
        let custom_infix_is_known = self.has_function_anywhere(semantic_name)
            || self
                .fn_table
                .functions
                .names()
                .any(|name| semantic_argument_name(name) == semantic_name);
        if !custom_infix_is_known {
            let mut quoted_scope = scope.independent_execution_scope();
            for argument in args {
                self.infer_discarding(&argument.value, &mut quoted_scope);
            }
            return Some(RType::unknown());
        }
        None
    }

    /// Infer a call whose signature declares injected names (`injects`):
    /// stub-driven NSE such as `R6Class()` and formula interfaces. Returns
    /// `None` when no reachable signature declares an injection.
    fn infer_injected_call(
        &mut self,
        name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        // A lexical or project function of the bare name is the callee, not
        // a package's: cli's own `new_class(class_name, ...)` must not be
        // checked against S7's signature. Like ordinary call resolution, a
        // binding that may hold a function shadows; known data does not,
        // since R's call-position lookup skips it.
        let bare = !name.contains("::");
        if bare {
            let shadows = |spelling: &str| {
                scope.is_lexical_function(spelling)
                    || scope.binding_may_be_callee(spelling)
                    || self.fn_table.functions.binds(spelling)
            };
            if shadows(lookup_name) || shadows(&format!("`{lookup_name}`")) {
                return None;
            }
        }
        let resolved = self.resolve_typeshed_sig(name);
        // A signature found only by scanning unattached packages is a guess
        // at the callee: it may inject names, but it does not prove the
        // call's arity (`Person := new_class()` without S7 attached).
        let speculative = resolved.is_none();
        let signature = resolved.or_else(|| {
            // Only a bare call can reach another package's stub;
            // `stats::new_class()` is not S7's.
            if !bare {
                return None;
            }
            self.available_package_names()
                .into_iter()
                .find_map(|package| {
                    // Cheap prefilter: an embedded stub that declares no
                    // `injects` cannot match, and skipping it avoids
                    // parsing the package on this scan.
                    if !self.package_may_inject(package) {
                        return None;
                    }
                    self.package_typeshed(package)
                        .and_then(|typeshed| typeshed.functions.get(lookup_name))
                        .filter(|signature| !signature.injects.is_empty())
                        .cloned()
                })
        })?;
        if signature.injects.is_empty() {
            return None;
        }
        let params: Vec<&str> = signature.param_names().collect();
        let matches = match_params(&signature.params, args);
        // R6 has two evaluation models for method bodies. Under the default
        // (`portable = TRUE`) a method is enclosed by a separate environment
        // in which members are reachable only through `self$` / `private$`,
        // so a bare member name is genuinely unbound. With
        // `portable = FALSE` the object's own environment is the enclosure,
        // so every public, private and active member -- fields and sibling
        // methods alike -- is in scope as a bare name.
        let member_bindings =
            if lookup_name == "R6Class" && r6_call_is_non_portable(args, &params, &matches) {
                self.r6_member_bindings(args, &params, &matches, scope)
            } else {
                Vec::new()
            };
        let mut arg_types = Vec::with_capacity(args.len());
        for (index, argument) in args.iter().enumerate() {
            let parameter = matches.param_for_arg[index].and_then(|index| params.get(index));
            let quoted_expression = matches!(
                eval_mode_for_arg(&signature, &matches, index),
                Some(EvalMode::QuotedExpression)
            );
            let specs: Vec<_> = signature
                .injects
                .iter()
                .filter(|spec| {
                    parameter
                        .is_some_and(|parameter| spec.into.iter().any(|into| into == parameter))
                })
                .collect();
            if specs.is_empty() {
                arg_types.push(self.infer(&argument.value, scope));
                continue;
            }
            let mut child = scope.function_execution_scope();
            let injects_fixed_names = specs.iter().any(|spec| !spec.names.is_empty());
            for spec in specs {
                for source in &spec.strings_from {
                    for (source_index, source_argument) in args.iter().enumerate() {
                        let source_parameter =
                            matches.param_for_arg[source_index].and_then(|index| params.get(index));
                        if source_parameter.is_some_and(|parameter| *parameter == source) {
                            for binding in injected_string_bindings(&source_argument.value) {
                                child.insert(binding, RType::unknown());
                            }
                        }
                    }
                }
                for binding in &spec.names {
                    child.insert(binding.clone(), RType::unknown());
                }
            }
            // Non-empty for a non-portable `R6Class()` call only, and the
            // injected params there are exactly the three member lists.
            for (member, member_type) in &member_bindings {
                child.insert(member.clone(), member_type.clone());
            }
            arg_types.push(
                if injects_fixed_names
                    && quoted_expression
                    && matches!(argument.value, Expr::Ident { .. })
                {
                    // An injected expression can still be a bare captured
                    // symbol. It is not evaluated in the caller, so avoid
                    // reporting it unbound while retaining injected checking for
                    // blocks and function literals below.
                    RType::unknown()
                } else if injects_fixed_names {
                    self.infer_injected_expr(&argument.value, &mut child)
                } else if quoted_expression {
                    RType::unknown()
                } else {
                    self.infer(&argument.value, &mut child)
                },
            );
        }
        if !speculative {
            self.check_typeshed_call_arguments(lookup_name, &signature, args, &arg_types, span);
        }
        Some(self.apply_sig(&signature, &arg_types, args))
    }

    /// `assign("name", ..., envir = asNamespace("pkg"))`: the binding
    /// becomes visible to qualified lookups only.
    fn infer_namespace_registration_assign(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if lookup_name != "assign" {
            return None;
        }
        let registers_namespace = args.iter().any(|arg| {
            arg.name.as_deref() == Some("envir")
                && matches!(
                    &arg.value,
                    Expr::Call { func, .. }
                        if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "asNamespace")
                )
        });
        if !registers_namespace {
            return None;
        }
        let binding = args.first().and_then(|arg| match &arg.value {
            Expr::String(name, _) => Some(name.clone()),
            _ => None,
        })?;
        for argument in args.iter().skip(1) {
            self.infer(&argument.value, scope);
        }
        scope.insert(binding, RType::unknown());
        Some(RType::unknown())
    }

    /// RY093: a comparison directly inside `length()` / `nchar()` reads as
    /// an element guard but counts coercion results. `sum(x > 0)` is the
    /// idiomatic R way to count matches, so `sum` is deliberately excluded
    /// from this mis-parenthesization family.
    fn check_comparison_inside_aggregate(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
        base_aggregate: bool,
    ) {
        if !matches!(lookup_name, "length" | "nchar") {
            return;
        }
        let Some(Expr::BinOp {
            op,
            lhs,
            rhs,
            span: comparison_span,
        }) = args.first().map(|arg| &arg.value)
        else {
            return;
        };
        if !is_comparison(*op) {
            return;
        }
        let proven_boolean_grep = lookup_name == "length"
            && self.boolean_context_span == Some(call_span)
            && base_aggregate
            && self.resolves_to_base(op_symbol(*op), scope)
            && !ops_chooser::operator_rebound(self, op_symbol(*op), scope)
            && self.proven_grep_position_call(*op, lhs, rhs, scope);
        if !proven_boolean_grep {
            let message = format!(
                "comparison is inside `{lookup_name}()`; compare `{lookup_name}(x)` instead"
            );
            self.emit(Severity::Warning, *comparison_span, "RY093", message);
        }
    }

    /// The result of ordinary `grep()` is a positive integer position for
    /// each match. Therefore `length(grep(...) > 0)` has the same boolean
    /// truth behavior as `length(grep(...)) > 0`, but only when `grep()` is
    /// proven to return positions. `value = TRUE` changes that contract to
    /// character results and remains under RY093.
    fn proven_grep_position_call(
        &self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        scope: &Scope,
    ) -> bool {
        let is_zero = |expr: &Expr| match expr {
            Expr::Integer(0, _) => true,
            Expr::Double(value, _) => *value == 0.0,
            _ => false,
        };
        let grep_expr = match op {
            BinOpKind::Gt | BinOpKind::Ge if is_zero(rhs) => lhs,
            BinOpKind::Lt | BinOpKind::Le if is_zero(lhs) => rhs,
            BinOpKind::Ne if is_zero(rhs) => lhs,
            BinOpKind::Ne if is_zero(lhs) => rhs,
            _ => return false,
        };
        let Expr::Call {
            func: grep_func,
            args: grep_args,
            ..
        } = grep_expr
        else {
            return false;
        };
        let Some(grep_name) = ident_name(grep_func) else {
            return false;
        };
        if crate::semantic_lists::bare_name(grep_name) != "grep"
            || !matches!(
                self.special_call_provenance(
                    grep_name, grep_func, grep_name, "grep", "base", scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return false;
        }

        // `grep`'s fifth formal is `value`; match it exactly as R does so
        // reordered and partial named arguments cannot bypass the control.
        let bindings = match_arguments(
            &[
                "pattern",
                "x",
                "ignore.case",
                "perl",
                "value",
                "fixed",
                "useBytes",
                "invert",
            ],
            grep_args,
        );
        // A failed match, duplicate formal, or missing required input means
        // R does not produce a positional result at all. Keep the exemption
        // out of those calls instead of proving a shape for an invalid call.
        if !bindings.is_one_to_one()
            || (0..=1).any(|formal| {
                bindings
                    .arg_for_param(formal)
                    .is_none_or(|index| matches!(grep_args[index].value, Expr::Missing(_)))
            })
        {
            return false;
        }
        // The position contract is independent of pattern/text values, but
        // unknown controls can still change whether the call succeeds. A
        // literal logical control keeps this proof deliberately bounded.
        if grep_args.iter().enumerate().any(|(index, argument)| {
            bindings.param_for_arg[index]
                .is_some_and(|formal| formal >= 2 && !matches!(argument.value, Expr::Logical(_, _)))
        }) {
            return false;
        }
        let Some(value_index) = bindings.arg_for_param(4) else {
            // The default is `value = FALSE`, so an omitted control still
            // produces integer positions.
            return true;
        };
        matches!(grep_args[value_index].value, Expr::Logical(false, _))
    }

    /// RY100: numeric math functions coerce logical comparisons to 0/1,
    /// which is almost always a misplaced parenthesis (`abs(x > y)` rather
    /// than `abs(x) > y`). Extra parentheses do not change the parsed
    /// argument, so deliberately parenthesized comparisons remain visible
    /// here.
    fn check_comparison_inside_math_fn(&mut self, lookup_name: &str, args: &[Arg]) {
        if crate::semantic_lists::BASE_MATH_FNS.contains(&lookup_name)
            && let Some(Expr::BinOp {
                op,
                span: comparison_span,
                ..
            }) = args.first().map(|arg| &arg.value)
            && is_comparison(*op)
        {
            let message = "comparison directly inside a numeric math function is usually a parenthesization mistake; compare the math result instead";
            self.emit(Severity::Warning, *comparison_span, "RY100", message);
        }
    }

    /// RY101: `x["name"]` preserves a list container, whereas `x[["name"]]`
    /// extracts its element. Comparing the former to an atomic scalar with
    /// `identical()` is therefore provably FALSE and commonly indicates a
    /// missing bracket.
    fn check_identical_list_subset(&mut self, lookup_name: &str, args: &[Arg], scope: &mut Scope) {
        if lookup_name == "identical"
            && args.len() >= 2
            && let Some(indexed) = args.iter().find(|argument| {
                matches!(
                    &argument.value,
                    Expr::Index {
                        kind: IndexKind::Single,
                        args,
                        ..
                    } if args.len() == 1
                        && matches!(args[0].value, Expr::String(_, _) | Expr::Integer(_, _) | Expr::Double(_, _))
                )
            })
            && args.iter().any(|argument| {
                !std::ptr::eq(argument, indexed)
                    && matches!(
                        argument.value,
                        Expr::Logical(_, _)
                            | Expr::Integer(_, _)
                            | Expr::Double(_, _)
                            | Expr::String(_, _)
                    )
            })
            && let Expr::Index { base, .. } = &indexed.value
        {
            let base_type = self.infer(base, scope);
            let list_origin = matches!(base_type.mode, Mode::List)
                || matches!(base.as_ref(), Expr::Ident { name, .. } if scope.has_list_origin(name));
            if list_origin {
                let message = "single-bracket list subset remains a list, so `identical()` with an atomic scalar is always FALSE; use `[[` to extract the element";
                self.emit(Severity::Warning, indexed.span, "RY101", message);
            }
        }
    }

    /// RY122: a resolved testthat equality assertion whose two compared
    /// operands are the same conservatively deterministic expression
    /// cannot check two different values (ggplot2 compared
    /// `round(breaks$major, 3)` to itself where `breaks$sec.major` was
    /// meant). The safe set is deliberately narrow: literals, plain
    /// variable reads, one `$`/`[`/`[[` step from a receiver proven to
    /// be plain data, and calls to the base numeric math functions
    /// RY100 already enumerates. Anything else -- RNG/time/I/O and
    /// unknown calls, operators that may dispatch, receivers whose
    /// class could carry a `$`/`[[` method, masked assertion
    /// functions -- stays silent; false negatives beat false positives.
    fn check_testthat_self_comparison(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if !matches!(lookup_name, "expect_equal" | "expect_identical")
            || scope.data_mask_unknown
            || !matches!(
                self.special_call_provenance(
                    name,
                    func,
                    semantic_name,
                    lookup_name,
                    "testthat",
                    scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return;
        }
        let Some((object, expected)) = testthat_compared_operands(args) else {
            return;
        };
        if self.deterministic_operand(&object.value, scope)
            && self.deterministic_operand(&expected.value, scope)
            && exprs_equivalent(&object.value, &expected.value)
        {
            self.emit(
                Severity::Warning,
                expected.span,
                "RY122",
                format!(
                    "both operands of `{lookup_name}()` are the same deterministic expression; the assertion does not check two different values"
                ),
            );
        }
    }

    /// RY125: a proven base `ncol()`/`nrow()`/`dim()` whose argument is
    /// a definite function value always returns `NULL` (the broom
    /// `ncol(data)` shape, where `data` resolves to `utils::data`).
    fn check_dimensional_on_function(&mut self, func: &Expr, args: &[Arg], scope: &Scope) {
        if let Some((callee, subject, arg_span)) = self.dimensional_function_call(func, args, scope)
        {
            self.emit(
                Severity::Warning,
                arg_span,
                "RY125",
                dimensional_message(&callee, &subject),
            );
        }
    }

    /// RY128: a proven base `diag()` whose matrix dimension is
    /// proven invalid — a negative or `NA` `nrow`/`ncol`, or (with
    /// neither supplied) a length-one numeric `x` proven negative
    /// or `NA`, which `diag` reads as the dimension rather than a
    /// diagonal entry (the GPArotation `diag(d)` shape with scalar
    /// negative `d`). R errors ("invalid 'nrow' value") before any
    /// matrix exists. Silent for vector `x` (diagonal entries),
    /// non-negative scalars, entries mode (`nrow=`/`ncol=`
    /// supplied makes a scalar `x` an entry), classed `x` (a
    /// `diag` method may apply), and unproven values; value proof
    /// is peeked from literals and scope facts only, like RY127,
    /// so computed signs (`diag(sign(...))`) stay silent.
    fn check_diag_dimension(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if lookup_name != "diag"
            || scope.data_mask_unknown
            || !matches!(
                self.special_call_provenance(name, func, semantic_name, lookup_name, "base", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return;
        }
        let matched = match_arguments(&["x", "nrow", "ncol", "names"], args);
        if !matched.is_one_to_one() {
            return;
        }
        let arg_for = |param: usize| matched.arg_for_param(param).map(|index| &args[index]);
        // A proven classed `x` may dispatch to a `diag` method
        // and suppresses the check; an unpeekable `x` falls
        // through, since dimension validation in base `diag`
        // does not depend on `x`.
        if let Some(x) = arg_for(0)
            && let Some(ty) = self.peek_type(&x.value, scope)
            && !ty.class.is_classless()
        {
            return;
        }
        // R validates `nrow` before `ncol`, and a missing-`nrow`
        // error precedes `ncol` validation when neither `x` nor
        // `nrow` is supplied, so report at most the first invalid
        // dimension in that order.
        for (param, formal) in [(1usize, "nrow"), (2usize, "ncol")] {
            let Some(arg) = arg_for(param) else { continue };
            if formal == "ncol" && arg_for(0).is_none() && arg_for(1).is_none() {
                continue;
            }
            if let Some(kind) = self.proven_invalid_dimension(&arg.value, scope) {
                self.emit(
                    Severity::Error,
                    arg.span,
                    "RY128",
                    format!(
                        "`{formal}` is proven {}, so `diag()` errors with \"invalid '{formal}' value ({})\" before any matrix is built",
                        kind.describe(),
                        kind.r_reason(),
                    ),
                );
                return;
            }
        }
        // R reads a length-one `x` as the dimension only when
        // `nargs() == 1L`: any second actual (`names=` included,
        // empty actuals retained) takes the entries path.
        if args.len() == 1
            && let Some(x) = arg_for(0)
            && let Some(kind) = self.proven_invalid_dimension(&x.value, scope)
        {
            self.emit(
                Severity::Error,
                x.span,
                "RY128",
                format!(
                    "`diag()` treats a length-one numeric `x` as a matrix dimension, and this `x` is proven {}, so R errors with \"invalid 'nrow' value ({})\"; pass `nrow=` to use it as a diagonal entry",
                    kind.describe(),
                    kind.r_reason(),
                ),
            );
        }
    }

    /// A dimension value proven (from literals or scope value
    /// facts, via `proven_count`/bounds) to be a scalar R rejects
    /// as a `diag()` dimension. Scalar-ness is part of the proof:
    /// a longer all-negative vector is diagonal entries, not a
    /// dimension.
    fn proven_invalid_dimension(&self, expr: &Expr, scope: &Scope) -> Option<InvalidDimension> {
        if matches!(expr, Expr::Na(..)) {
            return Some(InvalidDimension::Na);
        }
        let scalar = match expr {
            Expr::Integer(..) | Expr::Double(..) => true,
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr: inner,
                ..
            } => matches!(inner.as_ref(), Expr::Integer(..) | Expr::Double(..)),
            _ => matches!(
                self.peek_type(expr, scope),
                Some(ty) if ty.length == Length::One
            ),
        };
        if !scalar {
            return None;
        }
        // R converts the dimension with `as.integer` (truncation
        // toward zero) before the negative check, so only values
        // at or below -1 are invalid: `diag(-0.5)` is a valid
        // 0x0 matrix.
        if proven_count(expr, scope).is_some_and(|value| value <= -1.0) {
            return Some(InvalidDimension::Negative);
        }
        // Not a single proven value, but every observed value
        // truncates to a negative integer: the dimension is
        // invalid whatever it holds.
        if let Expr::Ident { name, .. } = expr
            && let Some((_, high)) = scope.get(name).and_then(|ty| ty.value_facts.numeric_bounds)
            && f64::from_bits(high) <= -1.0
        {
            return Some(InvalidDimension::Negative);
        }
        None
    }

    /// RY125 in cli templates (#570): literal template arguments to a
    /// proven cli message function have their `{...}` expression
    /// regions checked for the dimensional-call-on-function shape in
    /// the caller's lexical scope. `.envir`, masked callees, and
    /// dynamic (non-literal) strings stay silent; free names are
    /// never reported on their own.
    fn check_cli_template(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if !crate::semantic_lists::is_cli_message_function(lookup_name)
            || args.iter().any(|arg| arg.name.as_deref() == Some(".envir"))
            || !matches!(
                self.special_call_provenance(name, func, semantic_name, lookup_name, "cli", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return;
        }
        let mut literals: Vec<(&str, Span)> = Vec::new();
        let mut positional = 0usize;
        for arg in args {
            // Control arguments (`.frame`, `call`, `id`, ...) are not
            // templates: `id` is passed through raw by cli.
            if arg
                .name
                .as_deref()
                .is_some_and(|n| n.starts_with('.') || matches!(n, "call" | "class" | "id"))
            {
                continue;
            }
            if arg.name.is_none() {
                // A second positional string is not a template on
                // these functions: on the rlang-backed trio it falls
                // into `...` un-interpolated (binding `class` in
                // `rlang::abort`), and on the rest it binds a
                // non-text formal (`id`, `after`, ...). The
                // multi-bullet form is the `c(...)` vector in the
                // first position; `cli_text` alone is variadic text.
                if positional > 0 && lookup_name != "cli_text" {
                    continue;
                }
                positional += 1;
            }
            self.collect_template_literals(&arg.value, scope, &mut literals);
        }
        if literals.is_empty() {
            return;
        }
        let mut hits: Vec<(String, String, Span)> = Vec::new();
        // Parser construction failure degrades the whole template
        // check uniformly, before any region is examined.
        let Ok(mut parser) = ry_core::RParser::new() else {
            return;
        };
        // cli evaluates a template's regions sequentially in one
        // environment: once a region rebinds a name, later regions no
        // longer resolve against the caller's scope and stay silent.
        let mut shadowed = false;
        for (text, span) in literals {
            if shadowed {
                break;
            }
            for (start, end) in cli_template_regions(text) {
                let region = &text[start..end];
                // Cheap gates: a region is parsed (once) only when it
                // can contain the RY125 shape or can rebind a name a
                // later region resolves. The rebind gate is textual
                // but the decision is the parse, so prose like
                // `"use x <- 1"` does not count.
                let candidate = ["ncol", "nrow", "dim"].iter().any(|n| region.contains(n));
                let may_rebind = region_may_rebind_textually(region);
                if !candidate && !may_rebind {
                    continue;
                }
                let region_span = self.template_region_span(text, span, start, end);
                if self.check_template_region(
                    &mut parser,
                    region,
                    scope,
                    region_span,
                    candidate,
                    &mut hits,
                ) {
                    shadowed = true;
                    break;
                }
            }
        }
        for (callee, subject, span) in hits {
            self.emit(
                Severity::Warning,
                span,
                "RY125",
                dimensional_message(&callee, &subject),
            );
        }
    }

    /// Literal strings that reach a cli template slot: a bare string,
    /// or the elements of a proven-base `c(...)` bullet vector.
    fn collect_template_literals<'a>(
        &self,
        expr: &'a Expr,
        scope: &Scope,
        out: &mut Vec<(&'a str, Span)>,
    ) {
        match expr {
            Expr::String(text, span) => out.push((text, *span)),
            Expr::Call { func, args, .. } => {
                let Some(callee) = callee_name(func) else {
                    return;
                };
                let semantic: &str = scope.function_alias(&callee).unwrap_or(&callee);
                let bare = crate::semantic_lists::bare_name(semantic);
                if bare == "c"
                    && matches!(
                        self.special_call_provenance(&callee, func, semantic, bare, "base", scope),
                        crate::resolve::SpecialCallProvenance::Proven
                    )
                {
                    for arg in args {
                        self.collect_template_literals(&arg.value, scope, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Source span of one interpolation region (`{` through `}`)
    /// inside a template literal. Byte offsets in the decoded text
    /// map to source offsets only when the literal contains no escape
    /// and is not a raw string; otherwise the whole literal's span is
    /// kept rather than a wrong narrower one.
    fn template_region_span(&self, text: &str, literal: Span, start: usize, end: usize) -> Span {
        let Some(source) = self.source_text(literal) else {
            return literal;
        };
        if source.contains('\\') || !(source.starts_with('"') || source.starts_with('\'')) {
            return literal;
        }
        // The region covers `{` through `}`: in text offsets the
        // brace sits at `start - 1` and the closer at `end`, so the
        // byte range is [literal.start + start, literal.start + end + 2)
        // once the opening quote is counted. Line/col key on the brace.
        let brace = start - 1;
        let before = &text[..brace];
        let newlines = before.matches('\n').count();
        let (line, col) = if newlines == 0 {
            (literal.line, literal.col + 1 + brace)
        } else {
            (
                literal.line + newlines,
                brace - before.rfind('\n').map_or(0, |pos| pos + 1),
            )
        };
        Span::new(literal.start + start, literal.start + end + 2, line, col)
    }

    /// Parse one template region as R code and record every
    /// dimensional call on a definite function it contains. Regions
    /// that do not parse, or that rebind names (assignment, `for`),
    /// are skipped: template fragments we cannot model stay silent.
    /// Returns whether the region rebinds a name, so the caller can
    /// stop checking later regions of the same template.
    fn check_template_region(
        &self,
        parser: &mut ry_core::RParser,
        region: &str,
        scope: &Scope,
        span: Span,
        collect_hits: bool,
        hits: &mut Vec<(String, String, Span)>,
    ) -> bool {
        let may_rebind_textually = region_may_rebind_textually(region);
        let Ok(file) = parser.parse("<cli-template>", region) else {
            return may_rebind_textually;
        };
        if !file.parse_errors.is_empty() {
            // An unparseable region may still rebind a name later
            // regions resolve; without a parse, a textual assignment
            // operator is treated as shadowing (conservative silence).
            return may_rebind_textually;
        }
        let mut rebinds = false;
        let mut found: Vec<(String, String, Span)> = Vec::new();
        let policy = Walk {
            assign_targets: false,
            assign_operands: false,
            dollar_args: false,
            fn_bodies: false,
            control_tests: true,
        };
        let _ = ry_core::walk::walk_stmts::<()>(&file.stmts, policy, |node, _| {
            match node {
                AstNode::Stmt(Stmt::Assign { .. } | Stmt::For { .. }) => rebinds = true,
                AstNode::Expr(Expr::BinOp {
                    op: BinOpKind::Assign | BinOpKind::SuperAssign | BinOpKind::PipeAssign,
                    ..
                }) => rebinds = true,
                AstNode::Expr(Expr::Call { func, args, .. }) => {
                    // `assign("x", ...)` rebinds in the evaluation
                    // environment just like `<-`.
                    if let Expr::Ident { name, .. } = func.as_ref()
                        && crate::semantic_lists::bare_name(semantic_argument_name(name))
                            == "assign"
                    {
                        rebinds = true;
                    }
                    // Quoted code never runs here, and data-mask calls
                    // resolve names against their mask, not this
                    // scope: neither subtree is checked.
                    if let Expr::Ident { name, .. } = func.as_ref() {
                        let bare = crate::semantic_lists::bare_name(semantic_argument_name(name));
                        if matches!(bare, "eval" | "evalq") {
                            // Evaluation in the caller's environment
                            // (the default) can rebind anything.
                            rebinds = true;
                            return ControlFlow::Continue(Descend::Skip);
                        }
                        if matches!(
                            bare,
                            "quote"
                                | "substitute"
                                | "expression"
                                | "with"
                                | "within"
                                | "transform"
                                | "subset"
                        ) {
                            return ControlFlow::Continue(Descend::Skip);
                        }
                    }
                    // Package verbs whose stub declares data-mask or
                    // quoted evaluation (dplyr::mutate and kin)
                    // resolve names against that machinery, not this
                    // scope: skip the whole subtree.
                    if let Some(callee) = callee_name(func)
                        && self.resolve_typeshed_sig_ref(&callee).is_some_and(|sig| {
                            sig.eval.values().any(|mode| {
                                matches!(
                                    mode,
                                    EvalMode::DataMask
                                        | EvalMode::TidySelect
                                        | EvalMode::QuotedExpression
                                        | EvalMode::CapturesPromise
                                )
                            })
                        })
                    {
                        return ControlFlow::Continue(Descend::Skip);
                    }
                    // Hits evaluated before any in-region rebinding
                    // are real; only later ones are suppressed.
                    if collect_hits
                        && !rebinds
                        && let Some((callee, subject, _)) =
                            self.dimensional_function_call(func, args, scope)
                    {
                        found.push((callee, subject, span));
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        });
        hits.extend(found);
        rebinds
    }

    /// The (callee, subject, argument span) triple when `func(args)`
    /// is a proven-base dimensional call on a definite function value.
    fn dimensional_function_call(
        &self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<(String, String, Span)> {
        let name = callee_name(func)?;
        let semantic: &str = scope.function_alias(&name).unwrap_or(&name);
        let lookup = crate::semantic_lists::bare_name(semantic);
        if !crate::semantic_lists::is_dimensional_function(lookup)
            || !matches!(
                self.special_call_provenance(&name, func, semantic, lookup, "base", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return None;
        }
        let arg = dimensional_argument(args)?;
        let subject = self.definite_function_value(&arg.value, scope)?;
        Some((lookup.to_string(), subject, arg.span))
    }

    /// A description of `expr` when it is provably a plain function
    /// value: a function literal, a lexical binding typed as an
    /// unclassed function, or a name that resolves only to a known
    /// package/project function. Project variables, external
    /// bindings, data-mask columns, and classed values (which could
    /// carry a `dim` method) are all excluded.
    fn definite_function_value(&self, expr: &Expr, scope: &Scope) -> Option<String> {
        if scope.data_mask_unknown || scope.data_mask_columns_first() {
            return None;
        }
        match expr {
            Expr::Function { .. } => Some("a function literal".to_string()),
            Expr::Ident { name, .. } => {
                if let Some((pkg, member)) = crate::resolve::split_qualified(name) {
                    let known = if crate::resolve::BASE_DATABASE_PACKAGES.contains(&pkg) {
                        self.typeshed.functions.contains_key(member)
                    } else {
                        self.package_typeshed(pkg)
                            .is_some_and(|t| t.functions.contains_key(member))
                    };
                    return known.then(|| format!("the function `{name}`"));
                }
                if let Some(ty) = scope.get(name) {
                    // Only a known-empty class proves no `dim` method
                    // can dispatch: an unknown class (e.g. from
                    // `structure(f, class = cl)`) may carry one.
                    let plain = ty.mode == Mode::Function && ty.class.known && ty.class.len == 0;
                    return plain.then(|| format!("the function `{name}`"));
                }
                if scope.has_open_search_path()
                    || self.external_bindings.contains(name)
                    || self.known_vars.contains(name)
                {
                    return None;
                }
                if let Some(value) = self.resolve_typeshed_value(name) {
                    return (value.mode == Mode::Function)
                        .then(|| format!("the function `{name}`"));
                }
                let known = self.typeshed.functions.contains_key(name)
                    || self.fn_table.functions.binds(name)
                    || self.bare_loaded.iter().any(|pkg| {
                        self.package_is_known(pkg)
                            && self
                                .package_typeshed(pkg)
                                .is_some_and(|t| t.functions.contains_key(name))
                    })
                    || self
                        .typeshed
                        .globals
                        .ambient_functions
                        .iter()
                        .any(|f| f == name);
                known.then(|| format!("the function `{name}`"))
            }
            _ => None,
        }
    }

    /// RY127: `list(rep(v, n))` as one argument of a base `c()` (or the
    /// `values` argument of a base `append()`) contributes ONE element
    /// holding the whole repeated vector, not `n` flat elements; the
    /// flat form is `rep(list(v), n)` (readr's `col_spec_standardise`
    /// appended one nested list of collectors this way, #359). The
    /// shape alone is not evidence -- a list may legitimately hold a
    /// vector element -- so this fires only when every sibling element
    /// the construction contributes is proven, from bindings and
    /// literal constructions already in scope, to be the same
    /// classless atomic type as `v`. Classed elements (readr's
    /// collectors included), list elements, unknown element types, a
    /// count proven at most 1, and masked `c`/`append`/`list`/`rep`
    /// callees all stay silent; type evidence is peeked from scope
    /// and syntax only, never re-inferred, so no diagnostic repeats.
    fn check_nested_list_rep(
        &mut self,
        name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if !matches!(lookup_name, "c" | "append")
            || scope.data_mask_unknown
            || !self.resolves_to_base_lenient(name, scope)
        {
            return;
        }
        // (candidate indices, sibling element indices) for this call.
        let (candidates, siblings): (Vec<usize>, Vec<usize>) = if lookup_name == "c" {
            // `recursive = TRUE` flattens the nested vector too; with
            // the control present the shape is no longer this rule's.
            if args
                .iter()
                .any(|arg| arg.name.as_deref() == Some("recursive"))
            {
                return;
            }
            let elements: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| !matches!(arg.name.as_deref(), Some("recursive" | "use.names")))
                .map(|(index, _)| index)
                .collect();
            (elements.clone(), elements)
        } else {
            let matched = match_arguments(&["x", "values", "after"], args);
            let (Some(x), Some(values)) = (matched.arg_for_param(0), matched.arg_for_param(1))
            else {
                return;
            };
            if !matched.is_one_to_one() {
                return;
            }
            (vec![values], vec![x, values])
        };
        // `c()` dispatches on its first argument: a classed first
        // sibling may route to a `c.foo` method that flattens or
        // reorders, so the one-nested-element claim is unproven then.
        // (For `append`, the first sibling is the `x` receiver.)
        if let Some(first) = siblings.first()
            && let Some(receiver_type) = self.peek_type(&args[*first].value, scope)
            && !receiver_type.class.is_classless()
        {
            return;
        }
        for candidate in candidates {
            let arg = &args[candidate];
            // A named `c()` element is a deliberate single named
            // slot: the name lands on the constructed element, so
            // nesting there reads as intent. `append()`'s candidate
            // is the `values` formal instead: writing it by name is
            // ordinary formal naming, names no inserted element,
            // and is not the same evidence.
            if lookup_name == "c" && arg.name.is_some() {
                continue;
            }
            let Some(value) = self.nested_rep_value(&arg.value, scope) else {
                continue;
            };
            let mut sibling_types: Vec<RType> = Vec::new();
            let mut proven = true;
            for sibling in &siblings {
                if *sibling == candidate {
                    continue;
                }
                match self.contributed_element_types(&args[*sibling].value, scope) {
                    Some(mut types) => sibling_types.append(&mut types),
                    None => {
                        proven = false;
                        break;
                    }
                }
            }
            if !proven
                || sibling_types.is_empty()
                || !sibling_types.iter().all(|ty| same_flat_element(ty, &value))
            {
                continue;
            }
            self.emit(
                Severity::Warning,
                arg.span,
                "RY127",
                format!(
                    "`list(rep(...))` inside `{lookup_name}()` contributes one element holding the whole repeated vector, not one flat element per repetition; write `rep(list(...), n)` for flat elements"
                ),
            );
        }
    }

    /// The repeated value `v` of an exact `list(rep(v, n))` shape, with
    /// its peeked type, or `None` outside RY127's slice: masked
    /// callees, a multi-element or named `list()`, `each`/`length.out`
    /// repetition, a count proven at most 1 (including the default),
    /// a vector-valued count, and a `v` not proven classless atomic.
    fn nested_rep_value(&self, expr: &Expr, scope: &Scope) -> Option<RType> {
        let Expr::Call {
            func,
            args: list_args,
            ..
        } = expr
        else {
            return None;
        };
        if !self.is_base_call(func, "list", scope)
            || list_args.len() != 1
            || list_args[0].name.is_some()
        {
            return None;
        }
        let Expr::Call {
            func: rep_func,
            args: rep_args,
            ..
        } = &list_args[0].value
        else {
            return None;
        };
        if !self.is_base_call(rep_func, "rep", scope) {
            return None;
        }
        let matched = match_arguments(&["x", "times", "length.out", "each"], rep_args);
        if !matched.is_one_to_one()
            || matched.arg_for_param(2).is_some()
            || matched.arg_for_param(3).is_some()
        {
            return None;
        }
        let value = &rep_args[matched.arg_for_param(0)?].value;
        // The count must be written: `rep(v)` repeats once (handled
        // by the `?` above). A count proven at most 1 is already
        // flat, and a proven invalid count (negative or fractional)
        // errors in R before any nesting exists.
        let times = &rep_args[matched.arg_for_param(1)?].value;
        if proven_count(times, scope).is_some_and(|count| count <= 1.0 || count.fract() != 0.0) {
            return None;
        }
        // A vector count repeats element-wise, a different operation.
        if let Some(times_type) = self.peek_type(times, scope)
            && matches!(
                times_type.length,
                Length::Zero | Length::Known(_) | Length::Nonempty | Length::AtLeast(_)
            )
        {
            return None;
        }
        let value_type = self.peek_type(value, scope)?;
        (value_type.mode.is_atomic() && value_type.class.is_classless()).then_some(value_type)
    }

    /// Element types one `c()`/`append()` argument contributes, or
    /// `None` when any contributed element's type is unproven. An
    /// empty vector means the argument provably contributes nothing
    /// (`NULL`, `list()`, a zero-length value).
    fn contributed_element_types(&self, expr: &Expr, scope: &Scope) -> Option<Vec<RType>> {
        if let Expr::Call { func, args, .. } = expr {
            if self.is_base_call(func, "list", scope) {
                return args
                    .iter()
                    .map(|arg| self.peek_type(&arg.value, scope))
                    .collect();
            }
            // The correct flat form as a sibling: `rep(list(...), n)`
            // contributes the listed element types (summarized once;
            // multiplicity does not affect the all-flat check).
            if self.is_base_call(func, "rep", scope) {
                let matched = match_arguments(&["x", "times", "length.out", "each"], args);
                if !matched.is_one_to_one() {
                    return None;
                }
                // Claiming contributed elements requires a proven
                // positive total count: a proven-zero governing count
                // contributes nothing, and a proven invalid or
                // unproven one (which may be zero at runtime)
                // establishes no sibling element at all. `length.out`
                // overrides `times`/`each` entirely in R
                // (`rep(list(1L), 0L, length.out = 3L)` has three
                // elements), so it governs when present; otherwise
                // every written one of `times` (default 1) and `each`
                // (default 1) must prove positive.
                let governing: Vec<&Expr> = if let Some(length_out) =
                    matched.arg_for_param(2).map(|index| &args[index].value)
                {
                    vec![length_out]
                } else {
                    [1usize, 3]
                        .into_iter()
                        .filter_map(|param| {
                            matched.arg_for_param(param).map(|index| &args[index].value)
                        })
                        .collect()
                };
                for count_expr in governing {
                    match proven_count(count_expr, scope) {
                        Some(0.0) => return Some(Vec::new()),
                        Some(count) if count > 0.0 && count.fract() == 0.0 => {}
                        _ => return None,
                    }
                }
                if let Some(listed) = matched
                    .arg_for_param(0)
                    .map(|index| &args[index].value)
                    .filter(|value| {
                        matches!(value, Expr::Call { func, .. }
                                if self.is_base_call(func, "list", scope))
                    })
                {
                    return self.contributed_element_types(listed, scope);
                }
                // A plain atomic `rep(v, n)` sibling splices flat
                // scalars of `v`'s type, like the generic atomic arm
                // below (which the early return here used to shadow).
                if let Some(value) = matched.arg_for_param(0).map(|index| &args[index].value)
                    && let Some(value_type) = self.peek_type(value, scope)
                    && value_type.mode.is_atomic()
                {
                    return Some(vec![
                        RType::scalar(value_type.mode).with_class(value_type.class.clone()),
                    ]);
                }
                return None;
            }
        }
        let ty = self.peek_type(expr, scope)?;
        if matches!(ty.mode, Mode::Null) || ty.length == Length::Zero {
            return Some(Vec::new());
        }
        if matches!(ty.mode, Mode::List) {
            let schema = ty.columns.as_ref().filter(|schema| schema.complete)?;
            return Some(
                schema
                    .columns
                    .iter()
                    .map(|(_, element)| element.clone())
                    .collect(),
            );
        }
        if ty.mode.is_atomic() {
            // `c()`/`append()` splice an atomic vector into scalar
            // elements once the result is a list.
            return Some(vec![RType::scalar(ty.mode).with_class(ty.class.clone())]);
        }
        None
    }

    /// Whether `func` is a direct call head resolving to `base::<bare>`
    /// under the lenient search-path policy RY102 uses for the same
    /// container callees: lexical and project masking stay silent.
    fn is_base_call(&self, func: &Expr, bare: &str, scope: &Scope) -> bool {
        callee_name(func).is_some_and(|callee| {
            crate::semantic_lists::bare_name(&callee) == bare
                && self.resolves_to_base_lenient(&callee, scope)
        })
    }

    /// A type read from scope and syntax alone, without inference, so
    /// peeking never emits or repeats a diagnostic. Only the shapes
    /// RY127 needs are modeled; everything else is unproven.
    fn peek_type(&self, expr: &Expr, scope: &Scope) -> Option<RType> {
        match expr {
            Expr::Logical(..) => Some(RType::scalar(Mode::Logical)),
            Expr::Integer(..) => Some(RType::scalar(Mode::Integer)),
            Expr::Double(..) => Some(RType::scalar(Mode::Double)),
            Expr::String(..) => Some(RType::scalar(Mode::Character)),
            Expr::Null(_) => Some(RType::new(Mode::Null, Length::Zero)),
            Expr::Na(ty, _) => Some(ty.clone()),
            Expr::Ident { name, .. } => scope.get(name).cloned(),
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr: inner,
                ..
            } => match inner.as_ref() {
                Expr::Integer(..) => Some(RType::scalar(Mode::Integer)),
                Expr::Double(..) => Some(RType::scalar(Mode::Double)),
                _ => None,
            },
            Expr::Index {
                base,
                kind: IndexKind::Dollar,
                args,
                ..
            } => {
                let field = args.first()?.name.as_deref()?;
                let receiver = self.peek_type(base, scope)?;
                // A classed receiver may dispatch `$.foo` and return
                // something other than the recorded field.
                if !receiver.class.is_classless() {
                    return None;
                }
                receiver.columns.as_ref()?.get(field)
            }
            Expr::Index {
                base,
                kind: IndexKind::Double,
                args,
                ..
            } if args.len() == 1 && args[0].name.is_none() => {
                let receiver = self.peek_type(base, scope)?;
                if !receiver.class.is_classless() {
                    return None;
                }
                let schema = receiver.columns?;
                // Zero/negative indices (R's dropping semantics)
                // are deliberately unproven here. R's default
                // spelling `x[[2]]` is a double literal, so an
                // exactly-integral double within f64's exact
                // integer range proves the same position.
                let index = match &args[0].value {
                    Expr::String(name, _) => return schema.get(name),
                    Expr::Integer(index, _) if *index >= 1 => *index,
                    Expr::Double(value, _)
                        if *value >= 1.0
                            && value.fract() == 0.0
                            && *value <= 9_007_199_254_740_992.0 =>
                    {
                        *value as i64
                    }
                    _ => return None,
                };
                // A complete schema lists every element in
                // source order, so the numeric index selects by
                // position. (The "[[i]]" keys `build_named_schema`
                // assigns count only unnamed slots, so key digits
                // are not absolute positions in a mixed list.)
                // Width-checked: an index beyond usize is
                // unproven, never truncated.
                if schema.complete {
                    return usize::try_from(index)
                        .ok()
                        .and_then(|index| schema.columns.get(index - 1))
                        .map(|(_, ty)| ty.clone());
                }
                // For an incomplete schema the canonical "[[i]]"
                // key is the remaining positional evidence;
                // compare its digits with the index instead of
                // formatting one. Only the canonical spelling
                // matches: a *named* key like "[[02]]" or
                // "[[+2]]" is a string name, which R's numeric
                // `[[` never selects.
                schema
                    .columns
                    .iter()
                    .find(|(key, _)| {
                        key.strip_circumfix("[[", "]]").and_then(|digits| {
                            let canonical = !digits.is_empty()
                                && digits.bytes().all(|byte| byte.is_ascii_digit())
                                && (digits.len() == 1 || !digits.starts_with('0'));
                            canonical.then(|| digits.parse::<i64>().ok()).flatten()
                        }) == Some(index)
                    })
                    .map(|(_, ty)| ty.clone())
            }
            Expr::Call { func, args, .. } if self.is_base_call(func, "list", scope) => {
                let length = known_length(args.len());
                let arg_types: Option<Vec<RType>> = args
                    .iter()
                    .map(|arg| self.peek_type(&arg.value, scope))
                    .collect();
                let base = RType::new(Mode::List, length);
                Some(
                    match arg_types.and_then(|types| build_named_schema(&types, args)) {
                        Some(schema) => base.with_columns(std::sync::Arc::new(schema)),
                        None => base,
                    },
                )
            }
            Expr::Call { func, args, .. } if self.is_base_call(func, "c", scope) => {
                if args
                    .iter()
                    .any(|arg| arg.name.as_deref() == Some("recursive"))
                {
                    return None;
                }
                let mut mode: Option<Mode> = None;
                let mut length = 0usize;
                let mut exact_length = true;
                for arg in args
                    .iter()
                    .filter(|arg| arg.name.as_deref() != Some("use.names"))
                {
                    let ty = self.peek_type(&arg.value, scope)?;
                    if !ty.class.is_classless() || !(ty.mode.is_atomic() || ty.mode == Mode::Null) {
                        return None;
                    }
                    mode = Some(match mode {
                        None => ty.mode,
                        Some(current) => current.combine_result(ty.mode),
                    });
                    match ty.length {
                        Length::Zero => {}
                        Length::One => length += 1,
                        Length::Known(n) => length += n,
                        Length::Unknown | Length::Nonempty | Length::AtLeast(_) => {
                            exact_length = false
                        }
                    }
                }
                let mode = mode?;
                Some(RType::new(
                    mode,
                    if exact_length {
                        known_length(length)
                    } else {
                        Length::Unknown
                    },
                ))
            }
            _ => None,
        }
    }

    /// Whether repeated evaluation of `expr` is provably free of side
    /// effects and ambient state, within RY122's narrow set.
    fn deterministic_operand(&self, expr: &Expr, scope: &Scope) -> bool {
        match expr {
            // `NA`/`NaN` constants are excluded: asserting a value is NA
            // by comparing constants is a deliberate idiom, not the
            // duplicated-expression typo this rule targets.
            Expr::Logical(..) | Expr::Integer(..) | Expr::String(..) | Expr::Null(..) => true,
            Expr::Double(value, _) => value.is_finite(),
            Expr::Ident { name, .. } => scope.get(name).is_some_and(|ty| {
                !matches!(ty.mode, Mode::Function | Mode::Environment | Mode::Language)
            }),
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            } => {
                // Rebound `-` is excluded by `operator_rebound`; limiting
                // the operand to finite numeric literals is deliberate
                // extra conservatism (a non-literal `-x` stays silent).
                (matches!(expr.as_ref(), Expr::Integer(..))
                    || matches!(expr.as_ref(), Expr::Double(v, _) if v.is_finite()))
                    && !ops_chooser::operator_rebound(self, "-", scope)
            }
            Expr::Index {
                base, kind, args, ..
            } => {
                let Expr::Ident { name, .. } = base.as_ref() else {
                    return false;
                };
                match kind {
                    // The parser records the `$` field as the argument
                    // name, not as an evaluated expression.
                    IndexKind::Dollar => {
                        self.plain_list_receiver(name, scope)
                            && args.len() == 1
                            && args[0].name.is_some()
                    }
                    IndexKind::Single | IndexKind::Double => {
                        self.plain_index_receiver(name, scope)
                            && args.len() == 1
                            && args[0].name.is_none()
                            && matches!(
                                args[0].value,
                                Expr::String(..) | Expr::Integer(..) | Expr::Double(..)
                            )
                    }
                    IndexKind::Slot => false,
                }
            }
            Expr::Call { func, args, .. } => {
                let Some(name) = ident_name(func) else {
                    return false;
                };
                // Lenient (no search-path guard), like RY100's math-fn
                // recognition: package test files run under an attached
                // search path ry cannot prove, and the strict variant
                // would silence the rule exactly where it applies. A
                // lexical or project redefinition still stays silent.
                crate::semantic_lists::BASE_MATH_FNS
                    .contains(&crate::semantic_lists::bare_name(name))
                    && self.resolves_to_base_lenient(name, scope)
                    && args
                        .iter()
                        .all(|arg| self.deterministic_operand(&arg.value, scope))
                    && !args
                        .iter()
                        .any(|arg| reads_known_classed_ident(&arg.value, scope))
            }
            _ => false,
        }
    }

    /// A `$` receiver proven to be a plain (unclassed) list, so `$`
    /// is base list access rather than a possible `$.foo` method.
    /// Both a proven class and an unknown one (`structure(list(...),
    /// class = cl)`) refuse: unlike a bare binding read, `$` on an
    /// unknown class can dispatch.
    fn plain_list_receiver(&self, name: &str, scope: &Scope) -> bool {
        scope.get(name).is_some_and(|ty| {
            ty.class.known
                && ty.class.len == 0
                && (matches!(ty.mode, Mode::List) || scope.has_list_origin(name))
        })
    }

    /// A `[`/`[[` receiver proven to be plain data: an unclassed list
    /// or atomic vector, where base subsetting applies.
    fn plain_index_receiver(&self, name: &str, scope: &Scope) -> bool {
        self.plain_list_receiver(name, scope)
            || scope.get(name).is_some_and(|ty| {
                ty.class.known
                    && ty.class.len == 0
                    && matches!(
                        ty.mode,
                        Mode::Logical
                            | Mode::Integer
                            | Mode::Double
                            | Mode::Complex
                            | Mode::Character
                            | Mode::Raw
                    )
            })
    }

    /// `hasArg` (captures its argument name) and `on.exit` (evaluates
    /// `expr` when the enclosing function returns).
    fn infer_deferred_call(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
        proven: bool,
    ) -> Option<RType> {
        // Model the quoting of `hasArg` so a non-formal does not also
        // produce RY010. With `...` in the formals, `hasArg(name)`
        // legitimately matches dots-supplied arguments (the
        // `if (hasArg(b)) list(...)$b` idiom), so only a function without
        // `...` makes the check provably FALSE.
        if lookup_name == "hasArg" {
            if let Some(name) = args.first().and_then(|argument| match &argument.value {
                Expr::Ident { name, .. } | Expr::String(name, _) => Some(name),
                _ => None,
            }) && proven
                && let Some(formals) = self.enclosing_formals.last()
                && !formals.has_dots
                && !formals.names.contains(name)
            {
                self.emit(
                    Severity::Warning,
                    span,
                    "RY096",
                    format!(
                        "`hasArg({name})` names a parameter that is not a formal; it is always FALSE"
                    ),
                );
            }
            return Some(RType::scalar(Mode::Logical));
        }

        // Names assigned later in the enclosing body exist by the time the
        // `on.exit` expression runs. Seed only those statically assigned
        // names and still infer the expression normally, so genuinely
        // unbound names retain RY010.
        if lookup_name == "on.exit" {
            let expression_index = args
                .iter()
                .position(|argument| argument.name.as_deref() == Some("expr"))
                .or_else(|| args.iter().position(|argument| argument.name.is_none()));
            for (index, argument) in args.iter().enumerate() {
                if Some(index) == expression_index {
                    let mut exit_scope = scope.independent_execution_scope();
                    // The exit code runs after the rest of the body, which
                    // is not walked yet, so it neither keeps nor proves a
                    // scalar fact.
                    exit_scope.invalidate_scalar_assertions();
                    if let Some(assigned) = self.deferred_captures.last() {
                        for name in assigned {
                            if exit_scope.get(name).is_none() {
                                exit_scope.insert(name.clone(), RType::unknown());
                            }
                        }
                    }
                    self.infer(&argument.value, &mut exit_scope);
                } else {
                    self.infer(&argument.value, scope);
                }
            }
            return Some(RType::new(Mode::Null, Length::Zero));
        }
        None
    }

    /// RY094: `sprintf` / `gettextf` with a literal format string that
    /// requires more value arguments than the call supplies.
    fn check_printf_format_arity(&mut self, lookup_name: &str, args: &[Arg]) {
        if matches!(lookup_name, "sprintf" | "gettextf")
            && let Some(Expr::String(format, format_span)) = args.first().map(|arg| &arg.value)
            && let Some(required) = printf_argument_count(format)
            && let supplied = args
                .iter()
                .skip(1)
                .filter(|arg| !matches!(arg.value, Expr::Missing(_)))
                .count()
            && supplied < required
        {
            self.emit(
                Severity::Warning,
                *format_span,
                "RY094",
                format!(
                    "format string requires {required} value argument(s), but {} provided",
                    supplied
                ),
            );
        }
    }

    /// The NSE/quoting cluster: calls whose arguments are not regular
    /// evaluated values — package attachment, quoting forms, environment
    /// loaders, FFI primitives, and NSE-symbol functions without stub
    /// eval metadata.
    fn infer_nse_quoting_call(
        &mut self,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        // Detaching a package invalidates the ordinary default-search-path
        // assumption, including methods::new being available as bare `new`.
        if lookup_name == "detach" && self.resolves_to_base(semantic_name, scope) {
            scope.mark_search_path_unknown();
        }

        // `library(foo)` and `require(foo)` take a package name as a bare
        // symbol, not an expression. Inferring their args would trigger
        // spurious RY010 on every `library(magrittr)` etc. We ALSO record
        // the package, and any packages it attaches in turn, into
        // `self.loaded` so the dplyr NSE gating sees them after either call.
        if ry_workspace::is_attach_call_name(semantic_name) {
            if let Some(pkg) = crate::attached_package_name(args) {
                let attached: Vec<String> = ry_workspace::attaching(pkg, &self.user_stubs)
                    .map(str::to_owned)
                    .collect();
                for package in attached {
                    // An attached package without a complete stub can
                    // contribute any export or lazy-loaded dataset to the
                    // search path (#926). Keep partial stubs separate from
                    // unknown search paths so scalar proofs survive (#945).
                    if self.package_is_partial(&package) {
                        scope.mark_partial_stub_open();
                    } else if !self.package_has_complete_exports(&package) {
                        scope.mark_search_path_unknown();
                    }
                    Arc::make_mut(&mut self.loaded).insert(package.clone());
                    Arc::make_mut(&mut self.bare_loaded).insert(package);
                }
            } else if ry_workspace::packages::character_only_may_be_true(args) {
                // `library(pkg, character.only = TRUE)` evaluates its
                // argument. Without a literal package name we cannot
                // know which bindings were attached.
                scope.mark_search_path_unknown();
            }
            return Some(if lookup_name == "require" {
                RType::new(Mode::Logical, Length::One)
            } else {
                RType::new(Mode::Null, Length::Zero)
            });
        }

        // Formula construction and expression-vector constructors quote
        // their language arguments. Names inside them are resolved later in
        // a model/data environment, not at construction time.
        if crate::semantic_lists::is_quoting_form(lookup_name) {
            return Some(RType::unknown());
        }

        // `data(name)` loads one or more datasets into the current
        // environment. Bare names and string literals are data identifiers,
        // not reads of existing variables, and become bindings for following
        // statements. Package/control arguments are not introduced. A local
        // `data` (Shiny's `data <- reactive(...)`) or `load` is an ordinary
        // call instead (#717).
        if semantic_name == "data" && !self.call_head_bound_locally(semantic_name, scope) {
            scope.mark_search_path_unknown();
            for argument in args {
                if argument.name.is_some() {
                    let _ = self.infer(&argument.value, scope);
                    continue;
                }
                let dataset = match &argument.value {
                    Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.clone()),
                    _ => None,
                };
                if let Some(dataset) = dataset {
                    scope.insert(dataset, RType::unknown());
                } else {
                    let _ = self.infer(&argument.value, scope);
                }
            }
            return Some(RType::new(Mode::Character, Length::Unknown));
        }

        if semantic_name == "load" && !self.call_head_bound_locally(semantic_name, scope) {
            scope.mark_search_path_unknown();
            self.infer_args_for_diagnostics(args, scope);
            if let Some(bindings) = self.load_bindings.get(&span.start).cloned() {
                for binding in bindings {
                    if binding == ry_core::SERIALIZED_BINDINGS_UNENUMERABLE {
                        // An unenumerable workspace may introduce any
                        // binding, so open the search path instead of
                        // enumerating names.
                        scope.mark_search_path_unknown();
                    } else {
                        scope.insert(binding, RType::unknown());
                    }
                }
            }
            return Some(RType::new(Mode::Character, Length::Unknown));
        }

        // `requireNamespace("pkg")` makes qualified `pkg::name` lookups
        // available, but unlike library/require it does NOT attach the
        // package or introduce unqualified bindings. Let it fall through
        // to the base typeshed without adding it to `self.loaded`.

        // Foreign-function-interface primitives (`.Call`, `.C`,
        // `.Fortran`, `.External`, `.External2`, `.Internal`). Their
        // FIRST argument is a C/Fortran entry-point symbol, conventionally
        // written as a bare identifier or backtick symbol (e.g.
        // `.Call(glue_, x)`), NOT a variable reference. Inferring it
        // normally would fire a spurious RY010. Skip RY010 on a
        // bare-symbol first arg, infer the remaining args normally, and
        // return opaque (the return type depends on the native routine).
        //
        // Wrappers that forward to a primitive (`call_with_cleanup`) follow
        // the same convention, but they are ordinary redefinable R
        // functions, so they only get this treatment in a package that
        // declares `useDynLib(..., .registration = TRUE)`.
        if ry_core::FFI_PRIMITIVES.contains(&semantic_name)
            || (is_registered_ffi_wrapper(semantic_name) && self.package_facts.native_registration)
        {
            for (i, a) in args.iter().enumerate() {
                if i == 0 {
                    // The entry-point symbol: a bare identifier or
                    // backtick-quoted name is not a variable read.
                    let is_symbol = matches!(&a.value, Expr::Ident { .. });
                    if is_symbol {
                        continue;
                    }
                }
                let _ = self.infer(&a.value, scope);
            }
            return Some(RType::unknown());
        }

        // NSE-symbol functions without stub eval metadata: take bare
        // symbol arguments that should NOT be resolved as variable
        // references. We return opaque without evaluating the args as
        // expressions, suppressing spurious RY010. Functions whose
        // stubs declare eval modes are NOT listed here; the per-signature
        // EvalMode loop in the argument-inference stage handles them
        // (see `is_nse_symbol_fn`).
        if is_nse_symbol_fn(lookup_name) {
            return Some(RType::unknown());
        }

        if let Some(signature) = self.data_table_quoting_unresolved(semantic_name, scope) {
            let bindings = match_params(&signature.params, args);
            for (index, argument) in args.iter().enumerate() {
                if eval_mode_for_arg(&signature, &bindings, index)
                    != Some(ry_typeshed::EvalMode::QuotedExpression)
                {
                    let _ = self.infer(&argument.value, scope);
                }
            }
            return Some(RType::unknown());
        }
        None
    }

    /// The data.table signature for a bare call to a data.table function
    /// that quotes arguments (`setkey()`, `setorder()`, `rollup()`) while
    /// this file's stub lookup misses data.table because another project
    /// file attaches it. The caller skips the quoted arguments and checks
    /// the rest, such as the table and `na.last`. The data.table stub
    /// decides which functions quote, so the eager `setkeyv()` and
    /// `setindexv()` are still checked. `name` is the full callee, so a
    /// qualified call such as `otherpkg::setkey()` matches no stub entry.
    /// A parameter, a project function, or an `importFrom()` from another
    /// package with the same name is checked as written.
    fn data_table_quoting_unresolved(&self, name: &str, scope: &Scope) -> Option<FunctionSig> {
        if !self.loaded.contains("data.table")
            || self.resolve_typeshed_sig_ref(name).is_some()
            || self
                .imported_from
                .get(name)
                .is_some_and(|package| package != "data.table")
            || scope.lexical_definition(name).is_some()
            || self.call_head_bound_locally(name, scope)
        {
            return None;
        }
        self.package_typeshed("data.table")?
            .functions
            .get(name)
            .filter(|signature| {
                signature
                    .eval
                    .values()
                    .any(|mode| *mode == ry_typeshed::EvalMode::QuotedExpression)
            })
            .cloned()
    }

    /// `assign("name", value)` into the current frame: `pos` or `envir`
    /// omitted or `environment()`, and `inherits` omitted or `FALSE`.
    fn infer_local_assign_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if semantic_name != "assign" {
            return None;
        }
        let matched = match_arguments(
            &["x", "value", "pos", "envir", "inherits", "immediate"],
            args,
        );
        let argument = |formal: usize| matched.arg_for_param(formal).map(|index| &args[index]);
        let (Some(target), Some(value)) = (argument(0), argument(1)) else {
            return None;
        };
        // `pos` and `envir` both default to the calling frame; `inherits =
        // TRUE` may write to an enclosing frame that already binds the name.
        let environment = match (argument(2), argument(3)) {
            (None, None) => None,
            (Some(envir), None) | (None, Some(envir)) => Some(&envir.value),
            (Some(_), Some(_)) => return None,
        };
        if !matched.is_one_to_one()
            || argument(4)
                .is_some_and(|inherits| !matches!(inherits.value, Expr::Logical(false, _)))
            || !self.targets_this_frame(environment, scope)
        {
            return None;
        }
        let name = match &target.value {
            Expr::String(name, _) => Some(name.clone()),
            _ => None,
        };
        let _ = self.infer(&target.value, scope);
        let value = self.infer(&value.value, scope);
        if let Some(name) = name {
            scope.insert(name, value.clone());
        }
        Some(value)
    }

    /// Base `delayedAssign` binds an unforced promise in this frame, so the
    /// target becomes an unknown-typed binding and `value` is never inferred.
    fn infer_local_delayed_assign_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        if crate::semantic_lists::bare_name(semantic_name) != "delayedAssign"
            || !self.resolves_to_base_lenient(semantic_name, scope)
        {
            return None;
        }
        // R rejects unmatched or repeated arguments; `assign.env` binds elsewhere.
        let bindings = match_arguments(&["x", "value", "eval.env", "assign.env"], args);
        if !bindings.is_one_to_one()
            || bindings.arg_for_param(1).is_none()
            || bindings.arg_for_param(3).is_some()
        {
            return None;
        }
        let target = &args[bindings.arg_for_param(0)?];
        let _ = self.infer(&target.value, scope);
        if let Some(environment) = bindings.arg_for_param(2) {
            let _ = self.infer(&args[environment].value, scope);
        }
        if let Expr::String(name, _) = &target.value {
            scope.insert(name.clone(), RType::unknown());
        }
        Some(RType::new(Mode::Null, Length::Zero))
    }

    /// The argument-inference stage: resolves the call's signatures
    /// (typeshed, inherited S3, project FnTable) and infers each argument's
    /// type, honoring the stub-declared per-parameter evaluation modes.
    fn infer_argument_types(
        &mut self,
        name: &str,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        call_span: Span,
    ) -> CallResolution {
        let head = self.resolve_call_head(name, semantic_name, lookup_name, args, scope, call_span);
        let resolved_sig = head.signature();
        let user_function = head.user_function();
        if let Some(function) = user_function {
            self.record_signature_read(function.return_slot);
        }
        let supplied_data_mask_source = resolved_sig.and_then(|signature| {
            data_mask_source_arg(signature, args).map(|argument_index| {
                (
                    argument_index,
                    self.infer(&args[argument_index].value, scope),
                )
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
        // One match for the resolved signature; the loop below used to redo it
        // for every argument.
        let declared_binding = resolved_sig
            .as_ref()
            .map(|signature| (signature, match_params(&signature.params, args)));
        let mut arg_types: Vec<RType> = Vec::with_capacity(args.len());
        for (index, a) in args.iter().enumerate() {
            let declared_mode = declared_binding
                .as_ref()
                .and_then(|(signature, bindings)| eval_mode_for_arg(signature, bindings, index));
            let user_dispatch = head.inherited_s3_metadata
                || user_function.is_some()
                || supplied_data_mask_source
                    .as_ref()
                    .map(|(_, data)| data)
                    .or_else(|| arg_types.first())
                    .is_some_and(|first| self.resolves_user_s3_dispatch(lookup_name, first));
            // The user formal this actual bound to (directly or through
            // `...`), looked up once for both the defusing and quoting
            // flags below.
            let user_param = user_argument_matches
                .as_ref()
                .and_then(|matches| matches.param_for_arg[index].or(matches.dots))
                .and_then(|parameter| user_function?.params.get(parameter));
            let injection = resolved_sig
                .as_ref()
                .and_then(|sig| argument_supports_injection(sig, args, index))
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
                continue;
            }
            if let Some((_, data)) = supplied_data_mask_source
                .as_ref()
                .filter(|(source_index, _)| *source_index == index)
            {
                arg_types.push(data.clone());
                continue;
            }
            if let Some(mode) = declared_mode {
                let inferred = match mode {
                    EvalMode::Normal => self.infer_with_injection(&a.value, scope, injection),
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
                        let Some(data) = supplied_data_mask_source
                            .as_ref()
                            .map(|(_, data)| data.clone())
                            .or_else(|| {
                                resolved_sig
                                    .as_ref()
                                    .is_some_and(|signature| signature.data_mask_source.is_none())
                                    .then(RType::unknown)
                            })
                        else {
                            arg_types.push(self.infer_with_injection(&a.value, scope, injection));
                            continue;
                        };
                        let mut local = self.dplyr_data_mask_scope(scope, &data);
                        local.insert(".", RType::unknown());
                        if user_dispatch {
                            local = local.with_unknown_data_mask();
                        }
                        self.infer_with_injection(&a.value, &mut local, injection)
                    }
                    EvalMode::TidySelect => {
                        let data = supplied_data_mask_source
                            .as_ref()
                            .map(|(_, data)| data.clone())
                            .unwrap_or_else(RType::unknown);
                        let mut local = self.dplyr_data_mask_scope(scope, &data);
                        if user_dispatch {
                            local = local.with_unknown_data_mask();
                        }
                        self.infer_tidyselect_expr(&a.value, &mut local, injection)
                    }
                };
                arg_types.push(inferred);
            } else {
                arg_types.push(self.infer_with_injection(&a.value, scope, injection));
            }
        }
        CallResolution {
            arg_types,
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
        resolution.locally_shadows_stub = !name.contains("::")
            && scope.get(name).is_some()
            && scope.function_alias(name).is_none();
        if !resolution.locally_shadows_stub
            && (name.contains("::") || resolution.head.user_function().is_none())
            && resolution.head.signature().is_some_and(|signature| {
                scope_effect_populates_current_scope(
                    signature,
                    args,
                    self.enclosing_formals.is_empty(),
                )
            })
        {
            scope.mark_search_path_unknown();
        }
    }

    /// The hardcoded `assert_*_scalar` narrowing stage. The stub-assertion
    /// stage below reads the same knowledge from a signature's `assertion`
    /// field. The two sites are duplicates by necessity: no stub declares
    /// the `assert_*_scalar` helpers yet. Folding them into the stubs is
    /// blocked on r-typeshed (issue #41); see `assertion_call_target`.
    fn infer_assert_scalar_call(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        let target = assertion_call_target(lookup_name)?;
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
    fn infer_stub_assertion_call(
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
            .then(|| ry_typeshed::load_package("rlang"))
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
            let mut target = guard_target(json_rtype_to_rtype(&assertion.target));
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
            let actual = &resolution.arg_types[subject_index];
            if !scope.is_default_parameter(var)
                && standalone_check_provably_rejects(actual, &target)
            {
                self.emit(
                    Severity::Error,
                    args[subject_index].span,
                    "RY092",
                    format!(
                        "argument `{var}` to `{lookup_name}` is `{actual}`, expected {}",
                        expected_type_label(&target)
                    ),
                );
                scope.unreachable = true;
            } else {
                scope.insert(var.clone(), target);
            }
            return Some(RType::new(Mode::Null, Length::Zero));
        }
        None
    }

    /// The assertion-predicate stage: `stopifnot(...)` and `assert_that(...)`
    /// narrow the enclosing scope with each predicate's positive-path fact.
    fn apply_assertion_predicates(&mut self, name: &str, args: &[Arg], scope: &mut Scope) {
        let assertion_predicates =
            name == "stopifnot" || name == "assert_that" || name == "assertthat::assert_that";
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

    /// `UseMethod` looks up methods in the calling environment before the
    /// generic's: a `<generic>.<class>` binding in scope that is not the
    /// table's definition may be the selected method.
    fn caller_method_may_shadow(&self, generic: &str, receiver: &RType, scope: &Scope) -> bool {
        let classes = receiver
            .class
            .names
            .iter()
            .take(receiver.class.len as usize)
            .flatten();
        for class in classes.map(|class| &**class).chain(["default"]) {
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
        span: Span,
        head: &CallHead,
    ) -> Option<RType> {
        if name.contains("::") {
            return None;
        }
        let t = head.lexical_binding.as_ref()?;
        if matches!(t.mode, Mode::Function) {
            if let Some(sig) = &t.fn_sig {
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
        if let Some(result) = self.callable_function_union(t, args, arg_types) {
            return Some(result);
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
    ) -> Option<RType> {
        let members = ty.members.as_ref()?;
        if ty.mode != Mode::Union || !members.iter().any(|member| member.mode == Mode::Function) {
            return None;
        }
        if members.iter().any(|member| member.mode != Mode::Function) {
            return Some(RType::unknown());
        }

        let signatures: Vec<_> = members
            .iter()
            .filter_map(|member| member.fn_sig.as_ref())
            .collect();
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
                self.emit(
                    Severity::Error,
                    args[index].span,
                    "RY092",
                    format!(
                        "argument {} is `{}`, incompatible with every callable union member",
                        index + 1,
                        actual.mode
                    ),
                );
            }
        }

        let returns = members.iter().map(|member| {
            member
                .fn_sig
                .as_ref()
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

    /// Whether `expr` is a `new(...)` call whose head provably is `methods::new`.
    fn is_proven_new_call(&self, expr: &Expr, scope: &Scope) -> bool {
        let Expr::Call { func, .. } = expr else {
            return false;
        };
        let Some(name) = callee_name(func) else {
            return false;
        };
        let semantic_name = scope.function_alias(&name).unwrap_or(&name);
        crate::semantic_lists::bare_name(semantic_name) == "new"
            && matches!(
                self.special_call_provenance(&name, func, semantic_name, "new", "methods", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
    }

    /// The names declared in the `public` / `private` / `active` lists of an
    /// `R6Class()` call, paired with the type of their declared initialiser.
    ///
    /// Only a literal `list(...)` can be enumerated; a member list produced by
    /// a helper call contributes nothing, so the injected set stays limited to
    /// names R6 is known to define on the object.
    fn r6_member_bindings(
        &mut self,
        args: &[Arg],
        params: &[&str],
        matches: &ArgumentMatch,
        scope: &Scope,
    ) -> Vec<(String, RType)> {
        // `active` is kept separate: R6 turns each of its members into an
        // active binding, so a sibling method reading the bare name gets the
        // getter's *result*, not the function. Typing it `function` makes
        // `total + n` an RY040 error on correct code.
        let member_lists: Vec<(&Expr, bool)> = args
            .iter()
            .enumerate()
            .filter_map(|(index, argument)| {
                let parameter = matches.param_for_arg[index]
                    .and_then(|index| params.get(index))
                    .copied()?;
                matches!(parameter, "public" | "private" | "active")
                    .then_some((&argument.value, parameter == "active"))
            })
            .collect();
        let only_lists: Vec<&Expr> = member_lists.iter().map(|(list, _)| *list).collect();
        let rebound = r6_rebound_members(&only_lists);
        let mut bindings = Vec::new();
        for (list, is_active) in member_lists {
            let Expr::Call {
                func,
                args: members,
                ..
            } = list
            else {
                continue;
            };
            if ident_name(func) != Some("list") {
                continue;
            }
            for member in members {
                let Some(name) = member.name.as_deref() else {
                    continue;
                };
                let member_type = if rebound.contains(name) || is_active {
                    // An active member's type is whatever its getter returns.
                    // Return-type inference through an R6 active binding is
                    // not modelled, so stay unknown rather than claim it is
                    // the function itself.
                    RType::unknown()
                } else {
                    self.r6_member_type(&member.value, scope)
                };
                bindings.push((name.to_string(), member_type));
            }
        }
        bindings
    }

    /// The type a declared R6 member contributes to sibling method bodies.
    ///
    /// A literal initialiser carries the field's mode (`character(0)` is a
    /// character field). `NULL` is the conventional placeholder for a field
    /// that `initialize()` fills in later, so it declares nothing about the
    /// eventual value and stays unknown.
    fn r6_member_type(&mut self, initialiser: &Expr, scope: &Scope) -> RType {
        match initialiser {
            Expr::Function { .. } => RType::scalar(Mode::Function),
            Expr::Null(_) => RType::unknown(),
            other => {
                // Inferred against a throwaway scope and in discarding mode:
                // the member list is walked again for diagnostics below, and
                // this probe must not emit them twice.
                let mut probe = scope.independent_execution_scope();
                self.infer_discarding(other, &mut probe)
            }
        }
    }

    fn infer_injected_expr(&mut self, expr: &Expr, scope: &mut Scope) -> RType {
        match expr {
            Expr::Function { params, body, span } => {
                let mut inner = scope.function_execution_scope();
                for parameter in params {
                    inner.insert_parameter(parameter.name.clone(), RType::unknown());
                }
                for name in assigned_names_in_body(body) {
                    inner.insert(name, RType::unknown());
                }
                // An injected function literal (an R6 method, say) is a
                // function body like any other: record its frame so
                // frame-sensitive analyses do not read its body as the
                // enclosing (possibly top-level) execution.
                // Paired pop: `push_enclosing_formals` mutates only
                // `enclosing_formals` (see its definition), unlike
                // `enter_function_body`'s wider frame state.
                self.push_enclosing_formals(params, *span);
                self.walk_block(body, &mut inner, None);
                self.enclosing_formals.pop();
                RType::scalar(Mode::Function)
            }
            Expr::Call { args, .. } => {
                for argument in args {
                    self.infer_injected_expr(&argument.value, scope);
                }
                RType::unknown()
            }
            Expr::Block { body, .. } => {
                self.walk_block(body, scope, None);
                RType::unknown()
            }
            _ => self.infer(expr, scope),
        }
    }
}

/// Whether an `R6Class()` call opts out of R6's portable evaluation model.
///
/// Only a literal `portable = FALSE` counts. R6's default is portable, and a
/// computed value cannot be resolved here, so anything else keeps the strict
/// reading in which bare member names do not resolve.
fn r6_call_is_non_portable(args: &[Arg], params: &[&str], matches: &ArgumentMatch) -> bool {
    args.iter().enumerate().any(|(index, argument)| {
        matches.param_for_arg[index]
            .and_then(|index| params.get(index))
            .is_some_and(|parameter| *parameter == "portable")
            && matches!(argument.value, Expr::Logical(false, _))
    })
}

/// The member names an R6 class body assigns to after declaring them.
///
/// A declared initialiser only describes the member while the declaration
/// holds. R6 classes routinely declare a placeholder that `initialize()`
/// overwrites with the real object -- shiny's `msg = "<MessageLogger>"` names
/// the eventual class rather than storing a string -- so a member that the
/// body assigns to (`x <<- v`, `self$x <- v`, `private$x <- v`, `x[[i]] <- v`)
/// contributes no type. Over-approximating costs precision, never soundness:
/// the member is still bound, just untyped.
fn r6_rebound_members(member_lists: &[&Expr]) -> HashSet<String> {
    fn record_target(target: &Expr, names: &mut HashSet<String>) {
        match target {
            Expr::Ident { name, .. } => {
                names.insert(name.clone());
            }
            Expr::Index {
                base, kind, args, ..
            } => {
                // `self$x <- v` / `private$x <- v` rebind the member itself;
                // any other subscripted target rebinds its base.
                if *kind == IndexKind::Dollar
                    && matches!(ident_name(base), Some("self" | "private"))
                    && let Some(field) = args.first()
                {
                    match &field.value {
                        Expr::Ident { name, .. } | Expr::String(name, _) => {
                            names.insert(name.clone());
                        }
                        _ => {}
                    }
                }
                record_target(base, names);
            }
            // `class(x) <- v`, `names(x) <- v`, `attr(x, "k") <- v`:
            // a replacement-function assignment rebinds its first argument.
            Expr::Call { args, .. } => {
                if let Some(first) = args.first() {
                    record_target(&first.value, names);
                }
            }
            _ => {}
        }
    }
    let mut names = HashSet::new();
    // Skips assignment targets (recorded by `record_target` instead);
    // walks nested function bodies, where activators and methods do
    // their rebinding.
    let policy = Walk {
        assign_targets: false,
        assign_operands: false,
        ..Walk::ALL
    };
    let mut visit = |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
        match node {
            AstNode::Stmt(Stmt::Assign { target, .. }) => record_target(target, &mut names),
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                ..
            }) => record_target(lhs, &mut names),
            _ => {}
        }
        ControlFlow::Continue(Descend::Into)
    };
    for list in member_lists {
        let _ = walk_expr(list, policy, &mut visit);
    }
    names
}

/// Inferred actuals paired with the call head selected before evaluation.
struct CallResolution {
    arg_types: Vec<RType>,
    head: CallHead,
    locally_shadows_stub: bool,
}

pub(crate) fn is_user_infix_name(name: &str) -> bool {
    name.len() > 2 && name.starts_with('%') && name.ends_with('%')
}

/// The callee of a direct call, spelled as an identifier or a string
/// literal head (R permits `"fn"(...)`). Indirect callees have no name.
pub(crate) fn callee_name(func: &Expr) -> Option<String> {
    match func {
        // R permits a string literal as a call head, e.g. `"[<-"(...)`.
        // Treat it exactly like the corresponding identifier so it takes
        // the normal user-function, typeshed, S3, and higher-order paths.
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.clone()),
        _ => None,
    }
}

/// The RY125 diagnostic message, shared by the plain and
/// cli-template entry points so the claim cannot drift.
fn dimensional_message(callee: &str, subject: &str) -> String {
    format!("`{callee}()` of {subject} is always `NULL`; a function has no dimensions")
}

/// Why a proven scalar cannot serve as a `diag()` dimension.
#[derive(Clone, Copy)]
enum InvalidDimension {
    Negative,
    Na,
}

impl InvalidDimension {
    fn describe(self) -> &'static str {
        match self {
            InvalidDimension::Negative => "negative",
            InvalidDimension::Na => "`NA`",
        }
    }

    /// The parenthetical in R's "invalid 'nrow' value (...)" error.
    fn r_reason(self) -> &'static str {
        match self {
            InvalidDimension::Negative => "< 0",
            InvalidDimension::Na => "too large or NA",
        }
    }
}

/// The argument bound to the single `x` formal of a dimensional call,
/// under R's exact/partial/positional matching (RY125).
fn dimensional_argument(args: &[Arg]) -> Option<&Arg> {
    let matched = match_arguments(&["x"], args);
    let arg = &args[matched.arg_for_param(0)?];
    (!matches!(arg.value, Expr::Missing(_))).then_some(arg)
}

/// Expression regions of a cli/glue template: the contents of every
/// top-level `{...}` group that cli evaluates. `{{`/`}}` are escaped
/// literal braces, `{.class content}` markup spans contribute only
/// their nested interpolations (their own content is literal text),
/// and pluralization markers (`{?s}`, `{?a/b}`) are not expressions.
/// An unbalanced group ends the scan silently.
fn cli_template_regions(text: &str) -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    collect_template_regions(text, 0, &mut regions);
    regions
}

/// Cheap textual pre-filter for "this region might rebind a name":
/// an assignment operator (either spelling), an `assign()` call, or
/// a `for` loop variable. The parse decides; this only gates it.
fn region_may_rebind_textually(region: &str) -> bool {
    ["<-", "->", "%<>%", "=", "assign", "for"]
        .iter()
        .any(|hint| region.contains(hint))
}

fn collect_template_regions(text: &str, base: usize, regions: &mut Vec<(usize, usize)>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' if bytes.get(i + 1) == Some(&b'{') => i += 2,
            b'}' if bytes.get(i + 1) == Some(&b'}') => i += 2,
            b'{' => {
                let Some(end) = matching_brace(text, i) else {
                    return;
                };
                let inner = &text[i + 1..end];
                let trimmed = inner.trim();
                if let Some(content) = markup_span_content(trimmed) {
                    let content_offset = text
                        .substr_range(content)
                        .expect("markup span content is a slice of the template")
                        .start;
                    collect_template_regions(content, base + content_offset, regions);
                } else if !trimmed.starts_with(['?', '/']) {
                    regions.push((base + i + 1, base + end));
                }
                i = end + 1;
            }
            _ => i += 1,
        }
    }
}

/// The literal content of a cli markup span `{.class ...}` (one or
/// more leading `.class` tokens followed by whitespace), or `None`
/// when the group is an expression. A lone `{.name}` with no
/// following whitespace is not markup with content (current cli
/// errors on it outside a small compatibility list); treating it
/// as an expression region is harmless either way here.
fn markup_span_content(trimmed: &str) -> Option<&str> {
    let mut rest = trimmed;
    loop {
        let after_dot = rest.strip_prefix('.')?;
        if !after_dot
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        {
            return None;
        }
        let token_end = after_dot
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
            .unwrap_or(after_dot.len());
        let after_token = &after_dot[token_end..];
        if after_token.is_empty() {
            // `{.name}` alone: not markup with content.
            return None;
        }
        if !after_token.starts_with(char::is_whitespace) {
            return None;
        }
        rest = after_token.trim_start();
        if !rest.starts_with('.') {
            return Some(rest);
        }
    }
}

/// Byte offset of the `}` matching the `{` at `open`, tracking nested
/// braces and skipping R strings, backtick names, and `#` comments.
/// Markup text is not R code — an apostrophe or `#` in literal prose
/// makes the string-aware scan run off the end — so on failure the
/// scan retries with plain brace counting. A fallback pairing can be
/// wrong (a `}` inside a string literal), but the extracted region
/// must still parse as R and contain the proven shape before
/// anything reports, so a wrong pairing degrades to silence.
fn matching_brace(text: &str, open: usize) -> Option<usize> {
    matching_brace_scanned(text, open, true).or_else(|| matching_brace_scanned(text, open, false))
}

fn matching_brace_scanned(text: &str, open: usize, code_aware: bool) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'"' | b'\'' | b'`' if code_aware => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    if bytes[i] == b'\\' && quote != b'`' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'#' if code_aware => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether two peeked element types agree as flat `c()` elements for
/// RY127: same mode and length, both proven classless. Value facts
/// (which literal built the value) are not part of an element type.
fn same_flat_element(left: &RType, right: &RType) -> bool {
    left.mode == right.mode
        && left.length == right.length
        && left.class.is_classless()
        && right.class.is_classless()
}

/// A repetition count proven from syntax or scope value facts alone:
/// a numeric literal or a binding whose every value is one known
/// number. Anything else is not a proven count.
fn proven_count(expr: &Expr, scope: &Scope) -> Option<f64> {
    match expr {
        Expr::Integer(value, _) => Some(*value as f64),
        Expr::Double(value, _) if value.is_finite() => Some(*value),
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr: inner,
            ..
        } => proven_count(inner, scope).map(|count| -count),
        Expr::Ident { name, .. } => {
            let facts = scope.get(name)?.value_facts;
            let (low, high) = facts.numeric_bounds?;
            (facts.all_values_known && low == high).then(|| f64::from_bits(low))
        }
        _ => None,
    }
}

/// The `Length` for an exactly known element count, honoring the
/// lattice convention that `Known` holds only lengths above 1.
fn known_length(count: usize) -> Length {
    match count {
        0 => Length::Zero,
        1 => Length::One,
        n => Length::Known(n),
    }
}

/// The two operands an `expect_equal`/`expect_identical` call compares,
/// under R's argument matching (exact, partial, then positional).
fn testthat_compared_operands(args: &[Arg]) -> Option<(&Arg, &Arg)> {
    // R's own matching, so an exact or partial `expected=` claims the
    // formal ahead of a positional argument (`expect_equal(1, 1,
    // expected = 2)` compares 1 with 2, not 1 with 1).
    let matched = match_arguments(&["object", "expected", "..."], args);
    let object = &args[matched.arg_for_param(0)?];
    let expected = &args[matched.arg_for_param(1)?];
    // A duplicated formal is a runtime error in R, not a comparison.
    let duplicated = ["object", "expected"].iter().any(|target| {
        args.iter()
            .filter(|arg| arg.name.as_deref() == Some(target))
            .count()
            > 1
    });
    (!duplicated).then_some((object, expected))
}

/// Structural equivalence for RY122 operands, ignoring spans. Only the
/// variants RY122's safe set admits can compare equal.
fn exprs_equivalent(lhs: &Expr, rhs: &Expr) -> bool {
    match (lhs, rhs) {
        (Expr::Logical(a, _), Expr::Logical(b, _)) => a == b,
        (Expr::Integer(a, _), Expr::Integer(b, _)) => a == b,
        (Expr::Double(a, _), Expr::Double(b, _)) => a.to_bits() == b.to_bits(),
        (Expr::String(a, _), Expr::String(b, _)) => a == b,
        (Expr::Null(_), Expr::Null(_)) => true,
        // Unreachable via RY122 (deterministic_operand excludes `Na`);
        // kept so this helper stays a faithful structural equivalence.
        (Expr::Na(a, _), Expr::Na(b, _)) => a == b,
        (Expr::Ident { name: a, .. }, Expr::Ident { name: b, .. }) => a == b,
        (
            Expr::UnaryOp {
                op: a_op,
                expr: a_expr,
                ..
            },
            Expr::UnaryOp {
                op: b_op,
                expr: b_expr,
                ..
            },
        ) => a_op == b_op && exprs_equivalent(a_expr, b_expr),
        (
            Expr::Index {
                base: a_base,
                kind: a_kind,
                args: a_args,
                ..
            },
            Expr::Index {
                base: b_base,
                kind: b_kind,
                args: b_args,
                ..
            },
        ) => {
            a_kind == b_kind && exprs_equivalent(a_base, b_base) && args_equivalent(a_args, b_args)
        }
        (
            Expr::Call {
                func: a_func,
                args: a_args,
                ..
            },
            Expr::Call {
                func: b_func,
                args: b_args,
                ..
            },
        ) => exprs_equivalent(a_func, b_func) && args_equivalent(a_args, b_args),
        _ => false,
    }
}

fn args_equivalent(lhs: &[Arg], rhs: &[Arg]) -> bool {
    lhs.len() == rhs.len()
        && lhs
            .iter()
            .zip(rhs)
            .all(|(a, b)| a.name == b.name && exprs_equivalent(&a.value, &b.value))
}

/// Whether `expr` reads a variable with a proven class. A base Math
/// call on such a value can dispatch to a method ry has not audited,
/// so RY122 treats the call as unknown. The synthesized `$` field
/// name is not a variable read.
fn reads_known_classed_ident(expr: &Expr, scope: &Scope) -> bool {
    match expr {
        Expr::Ident { name, .. } => scope.get(name).is_some_and(|ty| ty.class.has_known_class()),
        Expr::Index {
            base, kind, args, ..
        } => {
            reads_known_classed_ident(base, scope)
                || proven_classed_element(base, *kind, args, scope)
                || (*kind != IndexKind::Dollar
                    && args
                        .iter()
                        .any(|arg| reads_known_classed_ident(&arg.value, scope)))
        }
        Expr::Call { args, .. } => args
            .iter()
            .any(|arg| reads_known_classed_ident(&arg.value, scope)),
        Expr::UnaryOp { expr, .. } => reads_known_classed_ident(expr, scope),
        _ => false,
    }
}

/// Whether a schema proves the extracted element itself classed (a
/// `Math` method can then run arbitrary code). Unknown element types
/// keep the receiver-only verdict, the same accepted uncertainty as
/// an unknown-class function parameter.
fn proven_classed_element(base: &Expr, kind: IndexKind, args: &[Arg], scope: &Scope) -> bool {
    let Expr::Ident { name, .. } = base else {
        return false;
    };
    let Some(schema) = scope.get(name).and_then(|ty| ty.columns.clone()) else {
        return false;
    };
    let element = match (kind, args) {
        (IndexKind::Dollar, [arg]) => arg.name.as_deref().and_then(|field| {
            schema
                .get(field)
                .or_else(|| schema.unique_prefix_match(field))
        }),
        (IndexKind::Double, [arg]) => match &arg.value {
            Expr::String(field, _) => schema.get(field),
            Expr::Integer(index, _) => schema.get(&format!("[[{index}]]")),
            // `[[1]]` spelled with a double is R's default spelling.
            Expr::Double(value, _) if value.is_finite() && value.fract() == 0.0 => {
                schema.get(&format!("[[{}]]", *value as i64))
            }
            _ => None,
        },
        _ => None,
    };
    element.is_some_and(|ty| ty.class.has_known_class())
}

fn foreach_iteration_bindings(expression: &Expr) -> Option<Vec<String>> {
    let Expr::Call { func, args, .. } = expression else {
        return None;
    };
    match ident_name(func)? {
        "foreach" => Some(
            args.iter()
                .filter_map(|argument| argument.name.as_ref())
                .filter(|name| !name.starts_with('.'))
                .cloned()
                .collect(),
        ),
        "%:%" if args.len() == 2 => {
            let mut bindings = foreach_iteration_bindings(&args[0].value)?;
            bindings.extend(foreach_iteration_bindings(&args[1].value)?);
            Some(bindings)
        }
        _ => None,
    }
}

fn injected_string_bindings(expression: &Expr) -> Vec<String> {
    match expression {
        Expr::String(name, _) => vec![name.clone()],
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "c") => {
            args.iter()
                .flat_map(|argument| injected_string_bindings(&argument.value))
                .collect()
        }
        _ => Vec::new(),
    }
}

fn printf_argument_count(format: &str) -> Option<usize> {
    let bytes = format.as_bytes();
    let mut index = 0;
    let mut count = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        index += 1;
        if bytes.get(index) == Some(&b'%') {
            index += 1;
            continue;
        }
        while let Some(byte) = bytes.get(index).copied() {
            if byte == b'*' || byte == b'$' {
                return None;
            }
            index += 1;
            if byte.is_ascii_alphabetic() {
                count += 1;
                break;
            }
        }
    }
    Some(count)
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

/// Whether `expression` calls `return()` outside a nested function.
fn calls_return(expression: &Expr) -> bool {
    let policy = Walk {
        fn_bodies: false,
        ..Walk::ALL
    };
    walk_expr(expression, policy, |node, _| match node {
        AstNode::Stmt(Stmt::Return { .. }) => ControlFlow::Break(()),
        AstNode::Expr(Expr::Call { func, .. })
            if ident_name(func)
                .is_some_and(|name| crate::semantic_lists::bare_name(name) == "return") =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}
