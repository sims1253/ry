//! Function literals: walking bodies, building signatures, and collecting
//! return types.

use super::*;

impl Checker {
    /// Enter a function literal's body and walk it for diagnostics.
    ///
    /// Both statement forms reach this: `f <- function(...) ...` and a bare
    /// `function(...) ...` statement. `named_binding` marks the first form,
    /// which is the only one that installs an S3 dispatch context. A
    /// statement-position literal is anonymous, so its walk passes no
    /// function name.
    ///
    /// A literal whose span is indexed as a dynamic-construction
    /// placeholder (`x <- function(...)` followed, before any rebind of
    /// `x`, by `formals(x) <- ...` / `body(x) <- ...` in the same
    /// lexical scope; see [`dynamic_closure`]) is walked normally, but
    /// the rules whose premises the construction invalidates are dropped
    /// afterwards: RY010 on names the `alist()` formals will bind, and —
    /// only under a `body<-` replacement, which discards the walked body
    /// wholesale — RY080 on its callback results. A `formals<-`-only
    /// placeholder keeps RY080 and findings from closures nested in its
    /// body: only the formals list was replaced, and they survive
    /// verbatim (issue #380).
    pub(crate) fn enter_function_body(
        &mut self,
        function_name: Option<&str>,
        named_binding: bool,
        params: &[Param],
        body: &[Stmt],
        span: Span,
        scope: &Scope,
    ) {
        let diagnostic_start = self.diagnostics.len();
        let declaration = self.declaration_for_body(span, params);
        // RY110's `map`-family provenance (issue #479) resolves by bare
        // local name, so each body walks a working copy of the incoming
        // table: a nested closure inherits the enclosing function's
        // entries (its `all(valid)` reads the same binding) and a
        // top-level function reads the file's top-level mints, while
        // whatever the walk itself mints -- or void through a
        // colliding formal below -- is discarded by the restore at the
        // end, in both directions -- every body walk, including a
        // top-level function's, runs on the working copy and restores
        // the incoming table afterward. The table is empty for
        // helper-free files, so the clone costs nothing where the perf
        // budget is measured.
        let saved_vacuous_map = Some(self.vacuous_map_results.clone());
        // An enclosing error probe (#344) catches errors from creating
        // this closure, not from calling it later, so its demotion does
        // not reach the body; probes inside the body still apply.
        let saved_error_probes = std::mem::take(&mut self.assertion_probe_spans);
        let saved_guarded_nulls = std::mem::take(&mut self.guarded_null_names);
        let saved_tail_unseen_nulls = std::mem::take(&mut self.tail_unseen_exit_nulls);
        let saved_shadowed_call_heads = std::mem::take(&mut self.shadowed_diverging_call_heads);
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.enter_fn_body();
        }
        self.symbol_mark_fn_walked(span);
        self.symbol_push_frame();
        let mut fn_scope = scope.function_execution_scope();
        fn_scope.invalidate_ops_environment();
        // A new frame's own bindings start with nothing run in it. Bindings
        // captured from enclosing frames keep their own origin rule.
        fn_scope.uncertainty.unseen_rebinds = false;
        self.start_reference_scope(&mut fn_scope, span);
        // A `<<-` writer anywhere in the enclosing body may have run
        // before this body does, whatever the definition order (#706).
        if let Some(writes) = self.superassigned_captures.last() {
            for name in writes {
                fn_scope.insert(name.clone(), RType::unknown());
            }
        }
        if let Some(captures) = self.deferred_captures.last() {
            let mark = !self.discarding;
            for capture in captures {
                if fn_scope.get(capture).is_none() {
                    fn_scope.insert(capture.clone(), RType::unknown());
                    if mark && let Some(capture_state) = self.symbol_capture.as_mut() {
                        capture_state.mark_shadowed(capture);
                    }
                }
            }
        }
        // `environment(f) <- rho` re-homes this closure (issue #716): its
        // free variables resolve in `rho`, so what the defining frame
        // binds (often an `x <- NULL` R CMD check placeholder) is unknown.
        if self
            .dynamic_closure_literals
            .environment_replaced
            .contains(&span)
        {
            let inherited: Vec<String> = fn_scope.bindings.keys().cloned().collect();
            for name in inherited {
                fn_scope.insert(name, RType::unknown());
            }
        }
        if named_binding && let Some(name) = function_name {
            if self.runs_as_s3_method(name, &self.path, span) {
                insert_s3_dispatch_context(&mut fn_scope);
            }
            // RY108 inspects the definition's own shape (formal defaults
            // vs. `missing()` guards), not the walked body's types, so it
            // runs before the parameter defaults are inserted below.
            self.check_seq_defaulted_forward(name, params, body);
        }
        for parameter in params {
            fn_scope.insert_parameter(parameter.name.clone(), RType::unknown());
            if !self.discarding {
                fn_scope.set_value_origin(
                    parameter.name.clone(),
                    crate::value_origin::ValueOrigin::parameter(&self.path, parameter),
                );
            }
            self.record_symbol_param(&parameter.name, parameter.span);
        }
        // RY110's `map`-family provenance (issue #479) resolves by bare
        // local name: a formal of this function shadows any same-named
        // verdict or collection from an enclosing function, so entries
        // involving the formals are void here. (Plain shadowing, not a
        // rebind: the outer entries are restored, not dropped, when a
        // nested walk ends -- see the save above.)
        for parameter in params {
            self.note_vacuous_map_rebind(&parameter.name);
        }
        let assigned = assigned_names_in_body(body);
        // Active before the defaults run: they execute in this frame too.
        self.frame_writes
            .push(crate::collect::frame_writes(params, body));
        self.check_lazy_default_reachability(params, body, &assigned, &fn_scope);
        let mut default_scope = fn_scope.clone();
        // A default is forced lazily, possibly after any body statement.
        default_scope.uncertainty.unseen_rebinds = true;
        self.symbol_save_frame();
        for name in &assigned {
            default_scope.insert(name.clone(), RType::unknown());
            self.symbol_mark_shadowed(name);
        }
        // Defaults are forced lazily, only when a call omits the
        // argument and the body reads it: they are not load-time
        // execution for RY124, even at the top level of a file.
        self.lazy_context_depth += 1;
        // The inferred default types are retained as authored
        // evidence for the no-argument call path (see
        // `EnclosingFormals::authored_defaults`); the binding
        // types below must also cover supplied arguments.
        let mut authored_defaults: FxMap<String, RType> = FxMap::default();
        for p in params {
            let t = match &p.default {
                Some(e) => {
                    let inferred = self.infer(e, &mut default_scope);
                    // Only a closed default (no captured value
                    // bindings) still holds its definition-time
                    // value when forced at call time: a default
                    // reading an enclosing binding evaluates
                    // whatever that binding holds then.
                    if closed_default_expr(e) {
                        authored_defaults.insert(p.name.clone(), inferred);
                    }
                    function_name
                        .map(|function| {
                            self.diagnostic_parameter_type(function, span, p, params, e)
                        })
                        .unwrap_or_else(RType::unknown)
                }
                None => RType::unknown(),
            };
            // The authored default is independent evidence. The call-site
            // refined `t` can become unknown when every observed call
            // supplies the formal, but that does not erase a literal
            // contradiction in the function definition itself.
            let authored_default = p
                .default
                .as_ref()
                .map(infer_literal_default)
                .unwrap_or_else(RType::unknown);
            if let Some(entry) =
                self.declared_body_parameter(declaration.as_ref(), p, &authored_default)
            {
                if p.default.is_some() {
                    fn_scope.insert_parameter_default(p.name.clone(), entry);
                } else {
                    fn_scope.insert_parameter(p.name.clone(), entry);
                }
                fn_scope.set_binding_origin(p.name.clone(), crate::use_facts::TypeOrigin::Contract);
            } else if p.default.is_some() {
                fn_scope.insert_parameter_default(p.name.clone(), t);
            } else {
                fn_scope.insert_parameter(p.name.clone(), t);
            }
            if !self.discarding {
                fn_scope.set_value_origin(
                    p.name.clone(),
                    crate::value_origin::ValueOrigin::parameter(&self.path, p),
                );
            }
        }
        self.symbol_restore_frame();
        if self.capture_references {
            for p in params {
                let declaration_span = Span {
                    end: p.span.start + p.name.len(),
                    ..p.span
                };
                self.install_reference_definition(&mut fn_scope, &p.name, declaration_span, false);
            }
        }
        self.deferred_captures.push(assigned);
        // Names outside this frame were already widened at its entry, and
        // nested closures inherit them through `fn_scope`.
        self.superassigned_captures
            .push(index::nested_superassignment_writes(body));
        self.lazy_context_depth -= 1;
        self.push_enclosing_formals(params, body, span);
        if let Some(frame) = self.enclosing_formals.last_mut() {
            frame.authored_defaults = authored_defaults;
            frame.body_writes = self
                .frame_writes
                .last()
                .cloned()
                .expect("frame_writes entry pushed with the function frame");
        }
        // RY124: only a top-level `.onLoad`/`.onAttach` binding is a
        // package load hook; R calls those two names from the finished
        // namespace, so their bodies are load-time execution.
        let is_load_hook = named_binding
            && self.enclosing_formals.len() == 1
            && function_name.is_some_and(|name| {
                matches!(semantic_argument_name(name), ".onLoad" | ".onAttach")
            });
        if is_load_hook {
            self.load_hook_frames.push(self.deferred_frame_depth());
        }
        let saved_executed_attachments = self.executed_attachments.clone();
        let saved_selective_bindings = self.selective_attached_bindings.clone();
        self.check_discarded_branch_results(body);
        self.begin_exit_paths(&fn_scope);
        self.walk_block(body, &mut fn_scope, None);
        let returned = self.end_exit_paths();
        self.executed_attachments = saved_executed_attachments;
        self.selective_attached_bindings = saved_selective_bindings;
        if is_load_hook {
            self.load_hook_frames.pop();
        }
        self.check_declaration_return(span, function_name, declaration.as_ref());
        if self.capture_scopes && !self.discarding {
            // `on.exit()` code runs after the last statement, so its writes
            // belong to the scope-exit snapshot only (#867). The fall-through
            // state's unknown absorbs the `return()` paths' types in the join.
            for name in crate::collect::on_exit_frame_writes(body).names {
                if fn_scope.get(&name).is_some() {
                    fn_scope.insert(name, RType::unknown());
                }
            }
        }
        self.record_scope(function_name, span, params, &fn_scope, returned);
        self.superassigned_captures.pop();
        self.enclosing_formals.pop();
        self.frame_writes.pop();
        self.deferred_captures.pop();
        // Restore the enclosing function's RY110 `map` provenance (see
        // the save above): a nested function's verdicts must not leak
        // into its siblings or its parent.
        if let Some(saved) = saved_vacuous_map {
            self.vacuous_map_results = saved;
        }
        self.assertion_probe_spans = saved_error_probes;
        self.guarded_null_names = saved_guarded_nulls;
        self.tail_unseen_exit_nulls = saved_tail_unseen_nulls;
        self.shadowed_diverging_call_heads = saved_shadowed_call_heads;
        self.symbol_pop_frame();
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.leave_fn_body();
        }
        if let Some(kind) = self
            .dynamic_closure_literals
            .placeholders
            .get(&span)
            .copied()
            && !self.discarding
        {
            // Only the placeholder-specific rules go; everything else
            // still describes source the author wrote.
            //
            // RY010: a name the `alist()`-installed formals bind is not
            // unbound at runtime. A formals-only replacement leaves
            // nested closures in place, so their findings survive by
            // span containment — the nested walk has already finished
            // by the time this filter runs — while a `body<-` discards
            // the walked body wholesale.
            //
            // RY080: only a `body<-` replacement invalidates the
            // callback result; a formals-only swap leaves the body (and
            // any typed-map call inside it) verbatim, so its RY080 —
            // anchored at the `map_*` call, never inside the nested
            // callback the containment check exempts — is genuine.
            let nested = match kind {
                dynamic_closure::PlaceholderKind::FormalsOnly => {
                    Some(dynamic_closure::nested_function_literal_spans(body))
                }
                dynamic_closure::PlaceholderKind::BodyReplaced => None,
            };
            let drop_ry080 = matches!(kind, dynamic_closure::PlaceholderKind::BodyReplaced);
            let walked = self.diagnostics.split_off(diagnostic_start);
            self.diagnostics
                .extend(walked.into_iter().filter(|diagnostic| {
                    if diagnostic.code == "RY080" {
                        return !drop_ry080;
                    }
                    diagnostic.code != "RY010"
                        || nested.as_ref().is_some_and(|literals| {
                            literals.iter().any(|literal| {
                                diagnostic.span.start >= literal.start
                                    && diagnostic.span.end <= literal.end
                            })
                        })
                }));
        }
    }

    /// Build a `Mode::Function` `RType` (with `fn_sig` when we can
    /// infer it) for a `function(params) body` literal. `captured_scope`
    /// is the scope at the point where the literal appears; the inner
    /// function's params are layered on top so it can reference both.
    ///
    /// `depth` is the current closure-nesting depth (0 at the top
    /// level). Once `depth >= MAX_CLOSURE_DEPTH` we stop building
    /// nested signatures and return an opaque `Function` value, as
    /// documented in the closure-support scope limits.
    pub(crate) fn function_value_from_literal(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        captured_scope: &Scope,
        depth: usize,
    ) -> RType {
        let base = RType::scalar(Mode::Function);
        if depth >= MAX_CLOSURE_DEPTH {
            return base;
        }
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.enter_fn_body();
        }
        let sig = self.build_function_signature(params, body, captured_scope, depth);
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.leave_fn_body();
        }
        match sig {
            Some(sig) => base.with_fn_sig(sig),
            None => base,
        }
    }

    /// Build an interned `FunctionSignature` for a function literal by
    /// walking its body's returns with a scope that layers the inner
    /// params on top of the captured enclosing scope. Returns `None`
    /// when we have no information (empty body, depth cap exceeded on
    /// nested literals, etc.); the caller falls back to an opaque
    /// `Function` value.
    ///
    /// Captured bindings are snapshotted here by reading
    /// `captured_scope`. We do NOT track per-binding mutation in v1, so
    /// a closure that closes over mutable state (a binding reassigned
    /// in the body) sees the captured value rather than the final
    /// mutated value. This is the documented approximation.
    pub(crate) fn build_function_signature(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        captured_scope: &Scope,
        depth: usize,
    ) -> Option<Arc<FunctionSignature>> {
        // Each param's type comes from its default literal (`x = 1L` ->
        // integer) or is unknown; a defaulted param keeps its
        // default-marker binding so narrowing treats it as
        // caller-replaceable.
        let mut param_types: Vec<RType> = Vec::with_capacity(params.len());
        let return_type =
            self.walk_literal_returns(params, body, captured_scope, depth, |scope| {
                for p in params {
                    let t = match &p.default {
                        Some(e) => infer_literal_default(e),
                        None => RType::unknown(),
                    };
                    if p.default.is_some() {
                        scope.insert_parameter_default(p.name.clone(), t.clone());
                    } else {
                        scope.insert_parameter(p.name.clone(), t.clone());
                    }
                    param_types.push(t);
                }
            })?;
        Some(Arc::new(FunctionSignature {
            params: param_types,
            return_type: Box::new(return_type),
        }))
    }

    /// The closure-return walk shared by signature building
    /// ([`build_function_signature`]) and higher-order callback
    /// inference ([`Checker::callback_literal_return`]): clone the
    /// captured scope, let `bind_params` layer the literal's parameters
    /// on top, then collect each explicit `return(...)`/`invisible(...)`
    /// type plus the trailing statement's implicit value and join them.
    /// Returns `None` when nothing contributes a type or the join
    /// collapses to opaque. PURE computation: forces discarding mode so
    /// it never emits diagnostics (those come from the pass-3 walks).
    pub(crate) fn walk_literal_returns(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        captured_scope: &Scope,
        depth: usize,
        bind_params: impl FnOnce(&mut Scope),
    ) -> Option<RType> {
        let prev_discarding = self.discarding;
        self.discarding = true;
        let mut scope = captured_scope.function_execution_scope();
        scope.invalidate_ops_environment();
        bind_params(&mut scope);
        // Simulate each statement's scope effect in source order so the
        // trailing return can reference bindings established earlier in
        // the body (the named-return closure pattern). `if` branches
        // are walked without splitting the scope (v1 approximation).
        let mut returns: Vec<RType> = Vec::new();
        let prev_depth = std::mem::replace(&mut self.closure_depth, depth + 1);
        let saved_executed_attachments = self.executed_attachments.clone();
        let saved_selective_bindings = self.selective_attached_bindings.clone();
        let frame_tainted = self.frame_has_installer_write(params, body);
        if frame_tainted {
            self.installer_tainted_frames += 1;
        }
        self.walk_body_returns(body, &mut scope, &mut returns, depth + 1);
        if frame_tainted {
            self.installer_tainted_frames -= 1;
        }
        self.executed_attachments = saved_executed_attachments;
        self.selective_attached_bindings = saved_selective_bindings;
        self.closure_depth = prev_depth;
        self.discarding = prev_discarding;
        known_join(returns)
    }

    /// Walk a function body, collecting its explicit `return(...)` /
    /// `invisible(...)` types and then its implicit return (see
    /// [`Checker::trailing_return_type`]) into `returns`.
    ///
    /// A trailing bare expression's value comes from its statement walk
    /// instead of a second inference, which doubled the work per level of
    /// nested callbacks and would repeat a diagnostic walk's reports
    /// (#896).
    pub(crate) fn walk_body_returns(
        &mut self,
        body: &[Stmt],
        scope: &mut Scope,
        returns: &mut Vec<RType>,
        depth: usize,
    ) {
        #[cfg(test)]
        {
            self.block_walks += 1;
        }
        let saved_depth = self.closure_signature_depth;
        self.closure_signature_depth = depth;
        let mut tail = None;
        self.walk_block_with(body, |checker, statement, last| {
            let value = checker.walk_stmt(statement, scope, Some(&mut *returns));
            if last {
                tail = value;
            }
        });
        self.closure_signature_depth = saved_depth;
        let implicit = match body.last() {
            // An exit call's value is already in `returns`; trailing `if` and
            // function-definition statements captured their values during their
            // own walks without re-inferring in a merged scope.
            Some(Stmt::Expr(_) | Stmt::If { .. } | Stmt::FunctionDef { .. }) => {
                tail.filter(|_| !scope.unreachable)
            }
            _ => self.trailing_return_type(body, scope, depth),
        };
        returns.extend(implicit);
    }

    /// Extract the implicit return type of a function body's trailing
    /// statement. Handles both `Stmt::Expr(e)` (a bare expression) and
    /// `Stmt::FunctionDef` (a bare function literal in statement
    /// position, which is how the parser represents the trailing
    /// function in `function() { function() { 1L } }`).
    ///
    /// Returns `None` when the body is empty, the last statement is not
    /// an expression-like form, or the trailing expression is a
    /// `return(...)` call (which [`Checker::walk_literal_returns`]
    /// already counted).
    /// Reuse the refined pass-2 return slot for a top-level function literal
    /// when pass-2 `infer_definition_return` and pass-3
    /// `build_function_signature` are guaranteed to produce the identical
    /// `FunctionSignature`, avoiding a redundant discarding body walk.
    pub(super) fn try_reuse_pass2_function_value(
        &self,
        target: &Expr,
        params: &[Param],
        span: Span,
        scope: &Scope,
    ) -> Option<RType> {
        if !self.enclosing_formals.is_empty()
            || self.closure_depth != 0
            || !scope.is_file_frame()
            || self.script_entrypoint.is_some()
            || self.declarations.has_contracts()
            || !self.executed_attachments.is_empty()
            || !self.selective_attached_bindings.is_empty()
            || scope.uncertainty.effects
            || scope.uncertainty.literal_values
            || scope.uncertainty.escaped_slot_names
            || scope.uncertainty.prior_base_apply_rebinds != 0
            || scope.search_path_unknown
            || scope.data_mask_unknown
            || scope.partial_stub_open
            || scope.data_mask.is_some()
            || scope.tidy_injection.is_some()
            || scope.numbered_dots.is_some()
            || !scope.function_aliases.is_empty()
            || !scope.parameter_bindings.is_empty()
            || !scope.default_parameter_bindings.is_empty()
            || !scope.lexical_functions.is_empty()
            || !scope.possible_block_writes.is_empty()
            || !scope.literal_functions.is_empty()
            || !scope.box_objects.is_empty()
            || params.iter().any(|p| p.default.is_some())
        {
            return None;
        }
        let name = binding_name(target)?;
        if !self.fn_table.functions.has_single_definition(name) {
            return None;
        }
        let uf = self.fn_table.functions.live_named(name)?;
        if uf.source_path != self.path || uf.definition_span != span {
            return None;
        }
        if self.runs_as_s3_method(name, &self.path, span) {
            return None;
        }
        let rt = self.return_slots.get(uf.return_slot);
        // Nested closures can observe `closure_depth = 0` (pass 2) vs `1`
        // (pass 3), so fall back to `build_function_signature` if the return
        // may be a function value.
        if matches!(rt.mode, Mode::Function | Mode::Union) {
            return None;
        }
        // Every binding already in the file scope must match its live pass-2
        // function entry so pass-3 lexical lookup agrees with pass-2 fn_table
        // lookup.
        let scope_matches_pass2 = scope.bindings.iter().all(|(k, v)| {
            v.mode == Mode::Function
                && self.fn_table.functions.has_single_definition(k)
                && self.fn_table.functions.live_named(k).is_some_and(|live| {
                    scope.lexical_definition(k) == Some(live.definition_span) && {
                        let slot_rt = self.return_slots.get(live.return_slot);
                        match &v.fn_sig {
                            Some(sig) => !slot_rt.mode.is_unknown() && *sig.return_type == slot_rt,
                            None => slot_rt.mode.is_unknown(),
                        }
                    }
                })
        });
        if !scope_matches_pass2 {
            return None;
        }
        let base = RType::scalar(Mode::Function);
        if rt.mode.is_unknown() {
            Some(base)
        } else {
            Some(base.with_fn_sig(Arc::new(FunctionSignature {
                params: vec![RType::unknown(); params.len()],
                return_type: Box::new(rt),
            })))
        }
    }

    pub(crate) fn trailing_return_type(
        &mut self,
        body: &[Stmt],
        scope: &mut Scope,
        depth: usize,
    ) -> Option<RType> {
        // Recurses once per `else if` arm and per nesting level.
        let walk_depth = self.walk_depth;
        self.walk_depth = walk_depth + 1;
        let result = ry_core::stack::grow_depth(walk_depth, || {
            self.trailing_return_type_inner(body, scope, depth)
        });
        self.walk_depth = walk_depth;
        result
    }

    fn trailing_return_type_inner(
        &mut self,
        body: &[Stmt],
        scope: &mut Scope,
        depth: usize,
    ) -> Option<RType> {
        // `walk_stmt` marks paths after an unconditional return/throw as
        // unreachable. Such a syntactic tail is not an implicit return and
        // must not be joined into the function's result.
        if scope.unreachable {
            return None;
        }
        let last = body.last()?;
        match last {
            Stmt::Expr(e) => {
                if is_return_call(e) {
                    None
                } else {
                    let t = self.infer_discarding(e, scope);
                    (!scope.unreachable).then_some(t)
                }
            }
            Stmt::FunctionDef { params, body, .. } => {
                // A trailing bare function definition is the implicit
                // return value. Build it as a function literal so the
                // signature is attached.
                Some(self.function_value_from_literal(params, body, scope, depth))
            }
            Stmt::If { then, else_, .. } => {
                // An `if` statement as the trailing element is the implicit
                // return value: the join of its branches' tail types.
                // Without an `else`, R returns NULL on the FALSE arm.
                let then_t = self.trailing_return_type(then, &mut scope.clone(), depth);
                let else_t = match else_ {
                    Some(block) => self.trailing_return_type(block, &mut scope.clone(), depth),
                    None => Some(RType::new(Mode::Null, Length::Zero)),
                };
                match (then_t, else_t) {
                    (Some(a), Some(b)) => Some(a.join(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }
            }
            _ => None,
        }
    }

    /// `function` names the literal at `span` in the current file.
    pub(crate) fn diagnostic_parameter_type(
        &self,
        function: &str,
        span: Span,
        parameter: &Param,
        parameters: &[Param],
        default: &Expr,
    ) -> RType {
        // A default is selected only when the argument is omitted. An observed
        // omitted call proves that execution path even when other calls supply
        // the argument; without such evidence, the parameter stays opaque.
        let Some(index) = parameters.iter().position(|candidate| {
            semantic_argument_name(&candidate.name) == semantic_argument_name(&parameter.name)
        }) else {
            return RType::unknown();
        };
        let package = self.package_facts.source_package.as_deref();
        let call_sites: Vec<_> = self
            .fn_table
            .project_call_sites(function, package)
            .collect();
        if call_sites.is_empty() {
            return RType::unknown();
        }
        let omitted_somewhere = call_sites.iter().any(|arguments| {
            let exact = arguments.iter().flatten().any(|name| {
                semantic_argument_name(name) == semantic_argument_name(&parameter.name)
            });
            let positional = arguments.iter().filter(|name| name.is_none()).count() > index;
            !exact && !positional
        });
        if omitted_somewhere {
            infer_literal_default(default)
        } else if let Some(forwarded) = self.forwarded_default_type(
            function,
            &FunctionId::new(&self.path, span),
            &parameter.name,
            index,
        ) {
            forwarded
        } else {
            RType::unknown()
        }
    }

    pub(crate) fn forwarded_default_type(
        &self,
        function: &str,
        id: &FunctionId,
        parameter: &str,
        index: usize,
    ) -> Option<RType> {
        self.fn_table.forwarded_calls.iter().find_map(|call| {
            let forwards_here = match Callee::parse(&call.stub_callee) {
                Callee::Bare(_) => {
                    semantic_argument_name(&call.callee) == semantic_argument_name(function)
                }
                // `pkg::f` reaches this literal only by selecting it.
                callee => self
                    .fn_table
                    .functions
                    .select(callee)
                    .is_some_and(|selected| selected.id() == *id),
            };
            if !forwards_here {
                return None;
            }
            let argument = call
                .arguments
                .iter()
                .find(|(name, _)| name.as_deref() == Some(semantic_argument_name(parameter)))
                .or_else(|| {
                    call.arguments
                        .iter()
                        .filter(|(name, _)| name.is_none())
                        .nth(index)
                })?;
            let source = argument.1.as_deref()?;
            let caller_fn = self.fn_table.functions.live_named(&call.caller);
            if let Some(caller_fn) = caller_fn
                && (may_rebind_source_before(&caller_fn.body, source, call.call_start)
                    || may_guard_source_before(&caller_fn.body, source, call.call_start))
            {
                return None;
            }
            let (source_index, source_parameter) =
                call.caller_params
                    .iter()
                    .enumerate()
                    .find(|(_, candidate)| {
                        semantic_argument_name(&candidate.name) == semantic_argument_name(source)
                    })?;
            let source_default = source_parameter.default.as_ref()?;
            let caller_package = caller_fn.and_then(|caller| caller.source_package.as_deref());
            let mut caller_sites = self
                .fn_table
                .project_call_sites(&call.caller, caller_package);
            let omitted = caller_sites.any(|arguments| {
                let exact = arguments
                    .iter()
                    .flatten()
                    .any(|name| semantic_argument_name(name) == semantic_argument_name(source));
                let positional =
                    arguments.iter().filter(|name| name.is_none()).count() > source_index;
                !exact && !positional
            });
            omitted.then(|| infer_literal_default(source_default))
        })
    }

    pub(crate) fn frame_has_installer_write(&self, params: &[Param], body: &[Stmt]) -> bool {
        if self.fn_table.r6.generators.is_empty()
            || !self.fn_table.r6.installers.has_any_installer
            || self.fn_table.r6.top_level_installers_tainted()
        {
            return false;
        }
        let source_package = self.namespace.as_deref();
        let in_package = source_package.is_some();
        self.fn_table
            .r6
            .installers
            .frame_is_tainted(params, body, source_package, in_package)
    }

    pub(crate) fn push_enclosing_formals(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        function_span: Span,
    ) {
        let possible_default_writes = if self.discarding {
            crate::collect::WriteSet::default()
        } else {
            crate::collect::default_local_writes(params)
        };
        let has_installer_write = self.frame_has_installer_write(params, body);
        self.enclosing_formals.push(EnclosingFormals {
            names: params
                .iter()
                .filter(|parameter| parameter.name != "...")
                .map(|parameter| parameter.name.clone())
                .collect(),
            has_dots: params.iter().any(|parameter| parameter.name == "..."),
            literal_defaults_only: params
                .iter()
                .all(|parameter| parameter.default.as_ref().is_none_or(is_scalar_literal)),
            possible_default_writes,
            function_span,
            authored_defaults: FxMap::default(),
            body_writes: crate::collect::WriteSet::default(),
            untracked_writes: crate::collect::untracked_frame_writes(params, body),
            has_installer_write,
            eager_callback: false,
        });
    }

    /// Number of enclosing deferred (non-eager-callback) function frames.
    pub(crate) fn deferred_frame_depth(&self) -> usize {
        self.enclosing_formals
            .iter()
            .filter(|frame| !frame.eager_callback)
            .count()
    }

    /// Whether execution is at file top level (either directly or inside an
    /// eager callback invoked from top level, outside any deferred function).
    pub(crate) fn in_eager_top_level(&self) -> bool {
        self.enclosing_formals
            .iter()
            .all(|frame| frame.eager_callback)
    }
}

/// Whether a formal's default expression is closed over value
/// bindings: literals composed with unary/binary operators and
/// `c()`/`list()` constructor calls whose arguments are all
/// closed. R forces defaults lazily at call time in the
/// function's evaluation environment, so a default reading an
/// enclosing binding (`type = x`, or any other call — the callee
/// is itself a binding read resolved at forcing time) evaluates
/// whatever those bindings hold then; its definition-time type
/// is not evidence about the no-argument call path. Anything
/// else (indexing, blocks, conditionals, bare identifiers) is
/// conservatively open.
fn closed_default_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Logical(..)
        | Expr::Integer(..)
        | Expr::Double(..)
        | Expr::String(..)
        | Expr::Null(..)
        | Expr::Na(..) => true,
        Expr::UnaryOp { expr, .. } => closed_default_expr(expr),
        Expr::BinOp { lhs, rhs, .. } => closed_default_expr(lhs) && closed_default_expr(rhs),
        Expr::Call { func, args, .. } => {
            matches!(
                ident_name(func).map(semantic_argument_name),
                Some("c" | "list" | "base::c" | "base:::c" | "base::list" | "base:::list")
            ) && args.iter().all(|arg| closed_default_expr(&arg.value))
        }
        _ => false,
    }
}

/// The join of a body's collected return types, or `None` when nothing
/// contributes or the join is unknown.
pub(crate) fn known_join(returns: Vec<RType>) -> Option<RType> {
    if returns.is_empty() {
        return None;
    }
    let joined = join_all(returns.into_iter());
    (!joined.mode.is_unknown()).then_some(joined)
}
