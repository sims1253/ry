//! Call-head selection and the proof needed to use collected metadata.
//!
//! Select before evaluating arguments. Namespace provenance, lexical snapshots,
//! arity eligibility, declaration identity, and unforced-argument evidence must
//! all describe that same call head, even when an actual rebinds its name.

use super::*;
use crate::resolve::StubSig;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmts};
use std::borrow::Cow;
use std::ops::ControlFlow;
use std::sync::Arc;

pub(crate) enum ResolvedCallee<'a> {
    User(&'a UserFn),
    Stub(&'a FunctionSig),
    Unknown,
}

enum CallTarget {
    User(Arc<UserFn>),
    Stub,
    Lexical,
    Unknown,
}

/// How strongly the checker can prove that a base syntax or operator binding
/// (such as `{`, `(`, `return`, `<-`, `+`, `$`) resolves to `base` in a
/// definition's lexical environment (#989).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseEnvProof {
    /// No local, enclosing-frame, project, imported, external, attached-stub,
    /// or dynamic binding masks the symbol in the definition's environment.
    ProvenBase,
    /// An explicit or dynamic binding may shadow the symbol in the
    /// definition's environment.
    Unproven,
}

/// Exact `UserFn` definition proven for a call head, together with whether it
/// resolved from a lexical local binding in the current file rather than a
/// top-level project definition.
#[derive(Debug, Clone)]
pub(super) struct ExactDefinition {
    pub(super) function: Arc<UserFn>,
    pub(super) lexical_local: bool,
}

pub(super) struct CallHead {
    target: CallTarget,
    // The selected stub's contract, or evaluation metadata inherited by a
    // project wrapper or lexical callable. Inherited metadata does not select
    // the stub for arity or returns.
    metadata: Option<StubSig>,
    stub_package: Option<Cow<'static, str>>,
    pub(super) inherited_s3_metadata: bool,
    pub(super) declaration_function: Option<Arc<UserFn>>,
    pub(super) unforced_args: Vec<bool>,
    pub(super) lexical_binding: Option<RType>,
    /// The lexical binding may be a function and hides a same-named stub.
    pub(super) opaque_callable: bool,
    pub(super) function_evidence: CallHeadFunctionEvidence,
    pub(super) generic_receiver: Option<usize>,
    check_project_arguments: bool,
    contract_definition: Option<ExactDefinition>,
    bound_definition: Option<FunctionId>,
    pub(super) base_list_apply: bool,
    pub(super) qualified: bool,
    pub(super) script_bound: bool,
}

impl CallHead {
    /// No local binding, project function, or stub selects this callee.
    pub(super) fn is_unresolved(&self) -> bool {
        matches!(self.target, CallTarget::Unknown)
    }

    /// A stub, not a local binding or project function, selects this callee.
    pub(super) fn selects_stub(&self) -> bool {
        matches!(self.target, CallTarget::Stub)
    }

    pub(super) fn user_function(&self) -> Option<&UserFn> {
        match &self.target {
            CallTarget::User(function) => Some(function.as_ref()),
            _ => None,
        }
    }

    /// The selected stub's contract, or inherited evaluation metadata for a
    /// project/lexical callable. Inherited metadata supplies neither arity nor
    /// ordinary return inference; those use `callee` and `user_function`.
    pub(super) fn signature(&self) -> Option<&FunctionSig> {
        self.metadata.as_deref()
    }

    /// Package owning the directly resolved stub (`None` for the base database
    /// or when no direct package stub resolved).
    pub(super) fn stub_package(&self) -> Option<&str> {
        self.stub_package.as_deref()
    }

    /// The selected definition's call contract, under the proof that the call
    /// reaches that exact literal (top-level or nested local) and that every
    /// base syntax and operator symbol its contract evaluates resolves to
    /// `base` in the definition's lexical environment (#646, #989).
    pub(super) fn contract(&self) -> Option<(&UserFn, CallContract)> {
        let def = self.contract_definition.as_ref()?;
        Some((def.function.as_ref(), def.function.contract?))
    }

    /// The definition this call site provably reaches: the selected project
    /// function, confirmed by the exact lexical binding visible here with no
    /// unseen rebinding since. `None` whenever evidence is incomplete; never
    /// derived from spelling or inventory uniqueness alone.
    pub(super) fn bound_definition(&self) -> Option<&FunctionId> {
        self.bound_definition.as_ref()
    }

    pub(super) fn callee(&self) -> ResolvedCallee<'_> {
        match &self.target {
            CallTarget::User(function) => ResolvedCallee::User(function.as_ref()),
            CallTarget::Stub => ResolvedCallee::Stub(
                self.metadata
                    .as_deref()
                    .expect("stub call head retains its contract"),
            ),
            CallTarget::Lexical | CallTarget::Unknown => ResolvedCallee::Unknown,
        }
    }
}

impl Checker {
    /// The project function a call head selects. A lexical function
    /// literal shadows the table, so it selects none; any other local
    /// binding does not.
    pub(crate) fn call_head_project_function(
        &self,
        semantic_name: &str,
        lookup_name: &str,
        scope: &Scope,
    ) -> Option<&UserFn> {
        let callee = Callee::parse(semantic_name);
        if !callee.is_qualified() && scope.is_lexical_function(lookup_name) {
            return None;
        }
        self.fn_table
            .functions
            .select_in(callee, self.namespace.as_deref())
    }

    fn call_head_project_function_arc(
        &self,
        semantic_name: &str,
        lookup_name: &str,
        scope: &Scope,
    ) -> Option<Arc<UserFn>> {
        let callee = Callee::parse(semantic_name);
        if !callee.is_qualified() && scope.is_lexical_function(lookup_name) {
            return None;
        }
        self.fn_table
            .functions
            .select_in_arc(callee, self.namespace.as_deref())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_call_head(
        &self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
    ) -> CallHead {
        // An alias to pkg::f selects that namespace even though its raw head is
        // bare. Lexical binding/evidence below describes the raw call site's
        // environment, and cannot replace a qualified selection.
        let qualified = Callee::parse(semantic_name).is_qualified();
        let lexical_callable = !qualified && scope.is_lexical_function(lookup_name);
        let function = self.call_head_project_function_arc(semantic_name, lookup_name, scope);
        let direct_stub = self.resolve_typeshed_sig_fast(semantic_name);
        let direct_stub_found = direct_stub.is_some();
        let inherited = (!qualified)
            .then(|| self.resolve_user_s3_inherited_sig_fast(lookup_name))
            .flatten();
        let inherited_s3_metadata = inherited.is_some();
        let (signature, stub_package) = match direct_stub {
            Some((sig, pkg)) => (Some(sig), pkg),
            None => (inherited, None),
        };
        let declaration_function =
            if qualified || self.discarding || !self.declarations.has_contracts() {
                None
            } else {
                self.declaration_function(lookup_name, function.as_ref(), scope, call_span)
            };
        // R selects the function before forcing its arguments. A write among
        // the actuals changes later calls, not this call's arity or return.
        let script_bound = !qualified
            && function
                .as_deref()
                .is_some_and(|function| self.script_entrypoint_binds(lookup_name, function, scope));
        let check_project_arguments = script_bound
            || (function.is_some()
                && !qualified
                && self.fn_table.functions.has_single_contract(lookup_name)
                && (scope.get(lookup_name).is_none()
                    || function.as_deref().is_some_and(|function| {
                        function.source_path == self.path
                            && scope.lexical_definition(lookup_name)
                                == Some(function.definition_span)
                    })));
        let contract_definition = self.resolve_contract_definition(
            qualified,
            lookup_name,
            function.as_ref(),
            check_project_arguments,
            scope,
            call_span,
        );
        // An alias retains the function it was bound to, not its target
        // name's current binding, so only an unrewritten head qualifies.
        let bound_definition = function
            .as_deref()
            .filter(|function| {
                check_project_arguments
                    && name == semantic_name
                    && self.call_site_binds(function, lookup_name, scope)
            })
            .map(UserFn::id);
        let generic_receiver =
            self.user_generic_receiver(name, lookup_name, function.as_deref(), args, scope);
        let unforced_args = self.unforced_arguments(name, semantic_name, args, scope, call_span);
        let lexical_binding = (!qualified)
            .then(|| scope.get(lookup_name).cloned())
            .flatten();
        let has_direct_stub =
            name == semantic_name && direct_stub_found && !self.imported_from.contains_key(name);
        let function_evidence = self.call_head_function_evidence(name, scope, has_direct_stub);
        // A local that may be a function hides a same-named stub (#722).
        // Project functions keep their own proof.
        let opaque_callable = !qualified && scope.binding_may_be_callee(lookup_name);
        let (target, metadata) = match (function, lexical_callable || opaque_callable, signature) {
            (Some(function), _, signature) => (CallTarget::User(function), signature),
            (None, true, signature) => (CallTarget::Lexical, signature),
            (None, false, Some(signature)) => (CallTarget::Stub, Some(signature)),
            (None, false, None) => (CallTarget::Unknown, None),
        };
        let base_list_apply = if matches!(target, CallTarget::Stub)
            && matches!(lookup_name, "lapply" | "sapply" | "vapply")
        {
            let needed_rebind_mask = if has_triple_colon(semantic_name) {
                crate::scope::REBIND_COLON3 | crate::scope::REBIND_OPAQUE
            } else if has_double_colon(semantic_name) {
                crate::scope::REBIND_COLON2 | crate::scope::REBIND_OPAQUE
            } else {
                crate::scope::base_apply_rebind_bit(lookup_name) | crate::scope::REBIND_OPAQUE
            };
            let top_level_rebinds =
                if !self.in_eager_top_level() && self.fn_table.unproven_top_level {
                    if self.fn_table.may_install_bindings {
                        crate::scope::REBIND_OPAQUE
                    } else {
                        self.fn_table.capture_writes.rebind_mask()
                    }
                } else {
                    0
                };
            let prior_rebind_possible = scope.uncertainty.effects
                || ((scope.uncertainty.prior_base_apply_rebinds | top_level_rebinds)
                    & needed_rebind_mask)
                    != 0;
            matches!(
                self.special_call_provenance_after_effects(
                    name,
                    func,
                    semantic_name,
                    lookup_name,
                    "base",
                    scope,
                    prior_rebind_possible,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        } else {
            false
        };
        CallHead {
            target,
            metadata,
            stub_package,
            inherited_s3_metadata,
            declaration_function,
            unforced_args,
            lexical_binding,
            opaque_callable,
            function_evidence,
            generic_receiver,
            check_project_arguments,
            contract_definition,
            bound_definition,
            base_list_apply,
            qualified,
            script_bound,
        }
    }

    /// Resolve the exact `UserFn` definition (top-level or nested local) whose
    /// [`CallContract`] applies at `call_span`, verifying that every base
    /// syntax and operator symbol the contract relies on resolves to `base` in
    /// the definition's lexical environment (#989).
    fn resolve_contract_definition(
        &self,
        qualified: bool,
        lookup_name: &str,
        user_function: Option<&Arc<UserFn>>,
        check_project_arguments: bool,
        scope: &Scope,
        call_span: Span,
    ) -> Option<ExactDefinition> {
        if qualified || self.fn_table.may_install_bindings {
            return None;
        }
        // Fast exit before spelling/formal checks when no candidate carries a contract.
        let lexical_candidate = if user_function.is_none() {
            let span = scope.lexical_definition(lookup_name)?;
            let def = self
                .fn_table
                .functions
                .get_arc(&FunctionId::new(&self.path, span))?;
            def.contract?;
            Some((span, def))
        } else {
            user_function?.contract?;
            None
        };
        if has_alternate_spelling(scope, lookup_name)
            || self.has_shadowing_enclosing_formal(scope, lookup_name)
        {
            return None;
        }
        let semantic = semantic_argument_name(lookup_name);
        let candidate = if let Some(function) = user_function {
            let top_level_ok = check_project_arguments
                && self.fn_table.functions.has_single_definition(lookup_name)
                && self.definition_reaches_call(function, call_span)
                && scope
                    .outward_function_definition(lookup_name)
                    .is_none_or(|outward| {
                        outward.is_some_and(|span| {
                            function.source_path == self.path
                                && span == function.definition_span
                                && !self.fn_table.was_rebound_after_capture(&self.path, span)
                        })
                    })
                && !self
                    .frame_writes
                    .iter()
                    .any(|writes| writes.may_write(semantic));
            top_level_ok.then(|| ExactDefinition {
                function: Arc::clone(function),
                lexical_local: false,
            })
        } else if let Some((span, function)) = lexical_candidate {
            let outward = scope.outward_function_definition(lookup_name);
            let from_outward = outward.flatten() == Some(span);
            let default_shadow = self
                .enclosing_formals
                .iter()
                .any(|frame| frame.possible_default_writes.may_write(semantic));
            let local_ok = !default_shadow
                && !scope.uncertainty.unseen_rebinds
                && (!from_outward
                    || (!self.fn_table.was_rebound_after_capture(&self.path, span)
                        && !self
                            .frame_writes
                            .iter()
                            .any(|writes| writes.may_write(semantic))));
            local_ok.then_some(ExactDefinition {
                function,
                lexical_local: true,
            })
        } else {
            None
        }?;
        let contract = candidate.function.contract?;
        let all_base = contract.required_base_symbols().all(|symbol| {
            self.base_symbol_proof(&candidate.function, symbol, candidate.lexical_local, scope)
                == BaseEnvProof::ProvenBase
        });
        all_base.then_some(candidate)
    }

    /// Enclosing-frame bindings (formals, body writes, untracked writes, and
    /// installer presence) visible in `function`'s lexical closure chain.
    pub(crate) fn enclosing_frame_bindings(
        &self,
        function: &UserFn,
    ) -> (crate::collect::WriteSet, bool) {
        let mut enclosing_bindings = crate::collect::WriteSet::default();
        let mut has_installer = false;
        if function.source_path == self.path {
            for frame in &self.enclosing_formals {
                if frame.function_span.start <= function.definition_span.start
                    && function.definition_span.end <= frame.function_span.end
                {
                    has_installer |= frame.has_installer_write;
                    for name in &frame.names {
                        if undecoded_spelling(name) {
                            enclosing_bindings.opaque = true;
                        } else {
                            enclosing_bindings
                                .names
                                .insert(semantic_argument_name(name).to_string());
                        }
                    }
                    enclosing_bindings.extend(frame.body_writes.clone());
                    enclosing_bindings.extend(frame.untracked_writes.clone());
                    enclosing_bindings.extend(frame.possible_default_writes.clone());
                }
            }
        }
        (enclosing_bindings, has_installer)
    }

    /// Prove whether `symbol` resolves to `base` in `function`'s definition
    /// environment (#989).
    pub(crate) fn base_symbol_proof(
        &self,
        function: &UserFn,
        symbol: &str,
        lexical_local: bool,
        scope: &Scope,
    ) -> BaseEnvProof {
        let env_replaced = function.source_path == self.path
            && self
                .dynamic_closure_literals
                .environment_replaced
                .contains(&function.definition_span);
        if self.fn_table.may_install_bindings
            || self.fn_table.has_escaped_binding_names
            || self.escaped_external_bindings
            || env_replaced
            || (symbol == "return" && self.return_may_be_masked())
            || with_quoted(b'`', symbol, |quoted| {
                self.has_explicit_operator_mask(symbol, quoted, &Scope::default())
            })
            || self.fn_table.capture_writes.may_write(symbol)
            || self.search_path_may_mask_contract_symbol(symbol, scope)
        {
            return BaseEnvProof::Unproven;
        }
        let (enclosing_bindings, has_installer) = self.enclosing_frame_bindings(function);
        if has_installer || enclosing_bindings.may_write(symbol) {
            return BaseEnvProof::Unproven;
        }
        if lexical_local
            && (scope.data_mask_unknown
                || scope.bindings.has_escaped_names()
                || with_quoted(b'`', symbol, |quoted| {
                    self.has_explicit_operator_mask(symbol, quoted, scope)
                }))
        {
            return BaseEnvProof::Unproven;
        }
        BaseEnvProof::ProvenBase
    }

    /// Stub-precise search-path masking check for [`Self::base_symbol_proof`]:
    /// an open search path (`attach()`, unstubbed/partial attachment) or a
    /// selective attachment may mask any symbol, while an attached package with
    /// a complete stub masks `symbol` only if its stub actually declares it.
    fn search_path_may_mask_contract_symbol(&self, symbol: &str, scope: &Scope) -> bool {
        if scope.has_open_search_path() || self.selective_attached_bindings.contains(symbol) {
            return true;
        }
        if self.package_facts.base_before_search_path {
            return false;
        }
        self.bare_loaded.iter().any(|pkg| {
            self.package_may_attach_name(pkg, symbol, crate::resolve::StubLookup::Ordinary)
                && self.package_may_mask_symbol(pkg, symbol)
        })
    }

    /// Whether `function` is the binding this call site reaches: the exact
    /// lexical literal of this file, which nothing may have rebound since.
    /// A binding made in this frame needs no unproven call in between, and
    /// an enclosing default that is not a scalar literal may be forced at
    /// any point. A project method for a safe call, operator, or index may
    /// run arbitrary code, so it removes all evidence. A
    /// global literal captured by a top-level function's body needs effect-free
    /// top levels, as the body may run after any of them. Bindings captured
    /// from an intermediate frame are not proven.
    fn call_site_binds(&self, function: &UserFn, name: &str, scope: &Scope) -> bool {
        let span = function.definition_span;
        let captured = scope
            .outward_function_definition(name)
            .is_some_and(|outward| outward == Some(span));
        !self.discarding
            && function.source_path == self.path
            && scope.lexical_definition(name) == Some(span)
            && !scope.uncertainty.unseen_rebinds
            && self
                .enclosing_formals
                .iter()
                .all(|frame| frame.literal_defaults_only)
            && !self.project_defines_scalar_proof_method()
            && !self.fn_table.was_rebound_after_capture(&self.path, span)
            && (!captured
                || (self.deferred_frame_depth() == 1 && !self.fn_table.unproven_top_level))
    }

    /// The literal a call head currently names: the exact lexical
    /// definition, else the single collected global literal that no write
    /// may have rebound and that is already bound when the call runs.
    pub(super) fn declaration_helper(
        &self,
        name: &str,
        scope: &Scope,
        call_span: Span,
    ) -> Option<&UserFn> {
        if (scope.lexical_definitions.is_empty()
            && self.fn_table.capture_literal_bindings.is_empty())
            || self.has_undecoded_formal(scope)
        {
            return None;
        }
        let semantic = semantic_argument_name(name);
        if let Some(span) = scope.lexical_definition(semantic) {
            return self
                .fn_table
                .functions
                .get(&FunctionId::new(&self.path, span));
        }
        if scope.get(semantic).is_some()
            || scope.is_lexical_function(semantic)
            || has_alternate_spelling(scope, semantic)
        {
            return None;
        }
        let definitions = self.fn_table.capture_literal_bindings.get(semantic)?;
        let mut definitions = definitions.iter();
        let key = definitions.next()?;
        if definitions.next().is_some() {
            return None;
        }
        if self.fn_table.rebound_after_capture.contains(key) {
            return None;
        }
        let (path, start, end) = key;
        self.fn_table
            .functions
            .get(&FunctionId::new(
                path,
                Span {
                    start: *start,
                    end: *end,
                    ..Span::default()
                },
            ))
            .filter(|function| self.definition_reaches_call(function, call_span))
    }

    /// Whether `function` is already bound when the call at `call_span`
    /// runs: a definition in another file is sourced first, a same-file
    /// call after the definition sees it already bound, and a call inside
    /// an earlier function body sees it only when no effectful top-level
    /// statement can invoke that function before the definition runs.
    fn definition_reaches_call(&self, function: &UserFn, call_span: Span) -> bool {
        if function.source_path != self.path || function.definition_span.start < call_span.start {
            return true;
        }
        let Some(outer) = self
            .enclosing_formals
            .iter()
            .find(|frame| !frame.eager_callback)
        else {
            return false;
        };
        let outer_start = outer.function_span.start;
        let def_start = function.definition_span.start;
        !self
            .fn_table
            .opaque_top_level_spans
            .get(&self.path)
            .is_some_and(|spans| {
                spans
                    .iter()
                    .any(|&(start, end)| end > outer_start && start < def_start)
            })
    }

    /// Per actual, whether it binds a formal (`...` included) the called
    /// definition can never force. Only a direct, unaliased call to one
    /// exact literal qualifies, and forwarded `...` leaves the positional
    /// binding unknown. A call before the definition in the same file
    /// reaches whatever the name named then.
    fn unforced_arguments(
        &self,
        name: &str,
        semantic_name: &str,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
    ) -> Vec<bool> {
        // R drops an empty actual before positional matching and decodes
        // escaped or raw-string spellings; the matcher models neither.
        if (self.fn_table.capture_literal_bindings.is_empty()
            && scope.lexical_definitions.is_empty())
            || name != semantic_name
            || has_double_colon(name)
            || args.iter().any(|arg| {
                matches!(&arg.value, Expr::Ident { name, .. }
                if semantic_argument_name(name) == "..." || undecoded_spelling(name))
                    || matches!(arg.value, Expr::Missing(_))
                    || arg.name.as_deref().is_some_and(undecoded_spelling)
            })
        {
            return Vec::new();
        }
        let Some(function) = self
            .declaration_helper(name, scope, call_span)
            .filter(|function| {
                function.params.iter().any(|parameter| parameter.unforced)
                    && !function
                        .params
                        .iter()
                        .any(|parameter| undecoded_spelling(&parameter.name))
                    && !self
                        .fn_table
                        .was_rebound_after_capture(&function.source_path, function.definition_span)
                    && self.runs_only_stub_code(function)
            })
        else {
            return Vec::new();
        };
        let names: Vec<&str> = function
            .params
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        let matched = match_arguments(&names, args);
        matched
            .param_for_arg
            .iter()
            .map(|formal| {
                formal
                    .or(matched.dots)
                    .is_some_and(|formal| function.params[formal].unforced)
            })
            .collect()
    }

    /// Whether evaluating `function` runs no project code, which could reach
    /// its caller's frame (`get("x", envir = parent.frame())`). Every call
    /// head must name a typeshed function that neither the project nor any
    /// local/enclosing binding of `function` shadows, no project function
    /// may be passed by value or by name, and no call or operator may
    /// dispatch while the project defines methods.
    fn runs_only_stub_code(&self, function: &UserFn) -> bool {
        let (enclosing_bindings, _) = self.enclosing_frame_bindings(function);
        let mut dispatches = false;
        let closed = self.check_stub_frame(
            &function.source_params,
            &function.body,
            &enclosing_bindings,
            &mut dispatches,
        );
        closed && !(dispatches && self.project_defines_methods())
    }

    /// Recursively check one function frame (its defaults and body) under its
    /// lexical bindings, descending into nested functions with their own
    /// parameter defaults and local writes.
    fn check_stub_frame(
        &self,
        params: &[Param],
        body: &[Stmt],
        outer_bindings: &crate::collect::WriteSet,
        dispatches: &mut bool,
    ) -> bool {
        let mut bindings = outer_bindings.clone();
        record_param_bindings(params, &mut bindings);
        bindings.extend(crate::collect::frame_writes(params, body));
        let project_function = |name: &str| self.fn_table.functions.binds(name);
        // The parser unwraps braced function/control bodies and parentheses,
        // so any explicit binding of `{` or `(` in lexical or project scope
        // can intercept evaluation even when no `Expr::Block` node remains.
        if ["{", "("].iter().any(|sym| {
            bindings.may_write(sym)
                || project_function(sym)
                || self.fn_table.known_vars.contains(*sym)
        }) {
            return false;
        }
        let is_shadowed = |sym: &str| {
            self.fn_table.may_install_bindings
                || bindings.may_write(sym)
                || project_function(sym)
                || self.fn_table.known_vars.contains(sym)
        };
        let ns_op_shadowed = |name: &str| {
            if has_triple_colon(name) {
                is_shadowed(":::")
            } else if has_double_colon(name) {
                is_shadowed("::")
            } else {
                false
            }
        };
        let policy = Walk {
            fn_bodies: false,
            ..Walk::ALL
        };
        let mut visit = |node: AstNode<'_>, _| {
            let closed = match node {
                AstNode::Expr(Expr::Function { params, body, .. })
                | AstNode::Stmt(Stmt::FunctionDef { params, body, .. }) => {
                    !is_shadowed("function")
                        && self.check_stub_frame(params, body, &bindings, dispatches)
                }
                AstNode::Expr(Expr::Call { func, args, .. }) => {
                    *dispatches = true;
                    let head_ok = match func.as_ref() {
                        Expr::Ident { name, .. } => {
                            let name = semantic_argument_name(name);
                            !is_shadowed(name)
                                && !ns_op_shadowed(name)
                                && !project_function(&format!("{name}<-"))
                                && self.resolve_typeshed_sig(name).is_some()
                        }
                        _ => false,
                    };
                    // A stub call (e.g. `lapply(1L, cb)`) may invoke a bound
                    // value passed in its arguments.
                    let args_pass_binding = args.iter().any(|arg| {
                        walk_expr(&arg.value, policy, |inner, _| match inner {
                            AstNode::Expr(Expr::Ident { name, .. }) => {
                                let name = semantic_argument_name(name);
                                if bindings.may_write(name)
                                    || self.fn_table.known_vars.contains(name)
                                {
                                    ControlFlow::Break(())
                                } else {
                                    ControlFlow::Continue(Descend::Into)
                                }
                            }
                            _ => ControlFlow::Continue(Descend::Into),
                        })
                        .is_break()
                    });
                    head_ok && !args_pass_binding
                }
                AstNode::Expr(Expr::Ident { name, .. }) => {
                    let name = semantic_argument_name(name);
                    !project_function(name) && !ns_op_shadowed(name)
                }
                AstNode::Expr(Expr::String(text, _)) => !project_function(text),
                AstNode::Expr(Expr::BinOp { op, .. }) => {
                    *dispatches = true;
                    !is_shadowed(op_symbol(*op))
                }
                AstNode::Expr(Expr::UnaryOp { op, .. }) => {
                    *dispatches = true;
                    !is_shadowed(op.symbol())
                }
                AstNode::Expr(Expr::Index { kind, .. }) => {
                    *dispatches = true;
                    let sym = match kind {
                        IndexKind::Single => "[",
                        IndexKind::Double => "[[",
                        IndexKind::Dollar => "$",
                        IndexKind::Slot => "@",
                    };
                    let setter = format!("{sym}<-");
                    !is_shadowed(sym) && !is_shadowed(&setter)
                }
                AstNode::Expr(Expr::Block { .. }) => !is_shadowed("{"),
                AstNode::Stmt(Stmt::Assign { .. }) => !is_shadowed("<-") && !is_shadowed("="),
                AstNode::Stmt(Stmt::If { .. }) | AstNode::Expr(Expr::If { .. }) => {
                    !is_shadowed("if")
                }
                AstNode::Stmt(Stmt::For { .. }) => !is_shadowed("for"),
                AstNode::Stmt(Stmt::While { .. }) => {
                    !is_shadowed("while") && !is_shadowed("repeat")
                }
                AstNode::Stmt(Stmt::Return { .. }) => !is_shadowed("return"),
                _ => true,
            };
            if closed {
                ControlFlow::Continue(Descend::Into)
            } else {
                ControlFlow::Break(())
            }
        };
        params
            .iter()
            .filter_map(|parameter| parameter.default.as_ref())
            .all(|default| walk_expr(default, policy, &mut visit).is_continue())
            && walk_stmts(body, policy, &mut visit).is_continue()
    }

    /// Whether any formal in the current or an enclosing frame uses an
    /// undecoded escape or raw-string spelling.
    fn has_undecoded_formal(&self, scope: &Scope) -> bool {
        scope
            .parameter_bindings
            .iter()
            .any(|formal| undecoded_spelling(formal))
            || self
                .enclosing_formals
                .iter()
                .any(|frame| frame.names.iter().any(|formal| undecoded_spelling(formal)))
    }

    /// Whether a formal in the current or an enclosing frame has an undecoded
    /// spelling or binds the same R identifier as `lookup_name` under a
    /// different spelling.
    fn has_shadowing_enclosing_formal(&self, scope: &Scope, lookup_name: &str) -> bool {
        let semantic = semantic_argument_name(lookup_name);
        let shadows = |formal: &str| {
            undecoded_spelling(formal)
                || (formal != lookup_name && semantic_argument_name(formal) == semantic)
        };
        scope
            .parameter_bindings
            .iter()
            .any(|formal| shadows(formal))
            || self
                .enclosing_formals
                .iter()
                .any(|frame| frame.names.iter().any(|formal| shadows(formal)))
    }

    /// Whether any project function is named like a method of a typeshed or
    /// group generic (`print.foo`, `Ops.foo`) or registered by `setMethod`.
    fn project_defines_methods(&self) -> bool {
        self.fn_table.functions.s4().defines_method(|_| true)
            || self.fn_table.functions.names().any(|name| {
                let name = semantic_argument_name(name);
                name.match_indices('.').any(|(end, _)| {
                    end > 0
                        && (crate::semantic_lists::is_group_generic(&name[..end])
                            || self.resolve_typeshed_sig_ref(&name[..end]).is_some())
                })
            })
    }

    /// The definition whose adopted contract a call checks: the exact
    /// current or nearest enclosing literal, else the flat entry when its
    /// source identity agrees with the current binding.
    fn declaration_function(
        &self,
        lookup_name: &str,
        user_function: Option<&Arc<UserFn>>,
        scope: &Scope,
        call_span: Span,
    ) -> Option<Arc<UserFn>> {
        // R's function-position lookup skips a proven nonfunction local and
        // searches enclosing environments. A current callable/unknown local
        // instead masks those environments. Keep the nearest exact literal
        // identity when one exists, regardless of which same-spelled entry
        // survived in the flat inference table.
        let local_binding = scope.get(lookup_name);
        let local_is_nonfunction = local_binding.is_some_and(|ty| !ty.mode.may_be_function());
        let outward = scope.outward_function_definition(lookup_name);
        let possible_default_shadow = self.enclosing_formals.iter().any(|frame| {
            frame
                .possible_default_writes
                .may_write(semantic_argument_name(lookup_name))
        });
        let local_definition = scope.lexical_definition(lookup_name);
        // Function walks start with a copy of the captured scope. An exact
        // literal that is identical to the nearest enclosing frame is still
        // an outward binding, not a new local one: R's closure keeps the
        // environment live after the literal is created.
        let from_outward = local_is_nonfunction
            || (local_binding.is_none() && local_definition.is_none())
            || (local_definition.is_some() && local_definition == outward.flatten());
        let exact_definition = if from_outward {
            outward.flatten()
        } else {
            local_definition
        };
        let shadowed_formal = self.has_shadowing_enclosing_formal(scope, lookup_name);
        let exact = exact_definition
            .filter(|definition| {
                !possible_default_shadow
                    && !(from_outward && shadowed_formal)
                    && (!from_outward
                        || !self
                            .fn_table
                            .was_rebound_after_capture(&self.path, *definition))
                    && self
                        .declarations
                        .target(&self.path, *definition)
                        .is_some_and(|decision| decision.signature.is_some())
            })
            .and_then(|definition| {
                self.fn_table
                    .functions
                    .get_arc(&FunctionId::new(&self.path, definition))
            });
        if exact.is_some() {
            return exact;
        }
        // A local binding may be an earlier literal, a later rebind, or a
        // branch join. The flat table is last-definition-wins, so its
        // declaration is safe only when the current binding is absent (a
        // cross-file/deferred lookup) or has the identical source span.
        user_function
            .filter(|function| {
                if possible_default_shadow
                    || shadowed_formal
                    || local_is_nonfunction
                    || outward.is_some()
                {
                    false
                } else if local_binding.is_some() {
                    function.source_path == self.path
                        && exact_definition == Some(function.definition_span)
                } else {
                    // A deferred call inside a function may resolve a later
                    // definition. An eager top-level call cannot use a function
                    // defined later in this same file; the table's future entry
                    // is not evidence about the current binding.
                    self.definition_reaches_call(function, call_span)
                }
            })
            .map(Arc::clone)
    }

    /// The argument-validation stage: matching is validated only for
    /// signatures whose origin is known. A user definition shadows a
    /// same-named stub. A lexical function binding (a function literal
    /// defined inside an enclosing function body) shadows both the flat
    /// project table and the typeshed/base signature, so neither is
    /// consulted for it — checking `inherits("x")` against
    /// `base::inherits` is a lookup-order bug, not a missing argument.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_call_arguments(
        &mut self,
        original_name: &str,
        lookup_name: &str,
        head: &CallHead,
        arg_types: &[RType],
        arg_origins: &[Option<crate::value_origin::ValueOrigin>],
        args: &[Arg],
        scope: &Scope,
        span: Span,
    ) {
        // RY111's identical-name shadow check reads the same resolved
        // formals (user table or stub) the arity checks below consult, and
        // its own gates decide.
        self.check_constant_shadowed_arguments(lookup_name, head.callee(), args);
        match head.callee() {
            ResolvedCallee::User(user_function) if head.check_project_arguments => {
                let origin = head.bound_definition().map(|_| user_function);
                self.check_user_call_arguments(
                    lookup_name,
                    user_function,
                    origin,
                    args,
                    scope,
                    span,
                );
                self.check_contract_demand(lookup_name, head, args, arg_types, arg_origins);
            }
            ResolvedCallee::Stub(signature) => {
                self.check_typeshed_call_arguments(
                    lookup_name,
                    head.qualified,
                    signature,
                    args,
                    arg_types,
                    arg_origins,
                    span,
                );
            }
            _ => {
                self.check_contract_demand(lookup_name, head, args, arg_types, arg_origins);
            }
        }
        self.check_declaration_call(
            original_name,
            lookup_name,
            head.declaration_function.as_deref(),
            args,
            arg_types,
            span,
        );
    }

    /// A bare call skips non-functions while searching outward. An open
    /// package search path or data mask can still supply the function.
    /// Eager calls use source order. Deferred bodies retain enclosing-frame
    /// evidence and the project inventory, since they may run later.
    fn call_head_function_evidence(
        &self,
        name: &str,
        scope: &Scope,
        has_direct_stub: bool,
    ) -> CallHeadFunctionEvidence {
        if scope.has_open_search_path()
            || scope.data_mask_unknown
            || scope.has_possible_outward_function(name)
        {
            return CallHeadFunctionEvidence::Uncertain;
        }
        // An eager top-level call sees the binding installed so far. The
        // project inventory also contains later or overwritten functions.
        if !self.discarding && self.in_eager_top_level() {
            return if has_direct_stub || self.has_external_function(name) {
                CallHeadFunctionEvidence::Suppress
            } else {
                CallHeadFunctionEvidence::Diagnose
            };
        }
        if !has_direct_stub && !self.has_function_anywhere(name) {
            return CallHeadFunctionEvidence::Diagnose;
        }
        if !scope.is_default_parameter(name) && self.fn_table.callable_vars.contains(name) {
            return CallHeadFunctionEvidence::Diagnose;
        }
        CallHeadFunctionEvidence::Suppress
    }

    /// The actual a project `UseMethod` generic dispatches on: the one bound
    /// to its first formal, when the call reaches the table's generic (no
    /// local definition shadows it) and that binding is determinable.
    fn user_generic_receiver(
        &self,
        name: &str,
        lookup_name: &str,
        function: Option<&UserFn>,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<usize> {
        let generic = function?;
        if has_double_colon(name)
            || scope.is_parameter(lookup_name)
            || !self.is_user_generic(lookup_name)
        {
            return None;
        }
        if scope
            .get(lookup_name)
            .is_some_and(|ty| ty.mode.may_be_function())
            && (generic.source_path != self.path
                || scope.lexical_definition(lookup_name) != Some(generic.definition_span))
        {
            return None;
        }
        // Forwarded dots hide which actual reaches the first formal.
        if args
            .iter()
            .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
        {
            return None;
        }
        let formals: Vec<&str> = generic
            .params
            .iter()
            .map(|param| param.name.as_str())
            .collect();
        let matched = match_arguments(&formals, args);
        if formals.first() == Some(&"...") {
            matched.param_for_arg.iter().position(Option::is_none)
        } else {
            matched.arg_for_param(0)
        }
    }
}

/// Whether an outward function can satisfy a bare call head at selection time.
pub(super) enum CallHeadFunctionEvidence {
    Suppress,
    Uncertain,
    Diagnose,
}

/// Whether `scope` binds another spelling (bare, backticked, or quoted) of
/// `name`'s semantic identifier, which R resolves to the same symbol.
fn has_alternate_spelling(scope: &Scope, name: &str) -> bool {
    let semantic = semantic_argument_name(name);
    let check = |spelling: &str| {
        spelling != name
            && (scope.get(spelling).is_some()
                || scope.is_lexical_function(spelling)
                || scope.lexical_definition(spelling).is_some())
    };
    if semantic != name && check(semantic) {
        return true;
    }
    if !scope.has_quoted_bindings() {
        return false;
    }
    (*b"`'\"")
        .into_iter()
        .any(|quote| with_quoted(quote, semantic, check))
}

/// Record parameter names into a `WriteSet`, marking it opaque if any
/// formal uses an undecoded escape or raw-string spelling.
fn record_param_bindings(params: &[Param], writes: &mut crate::collect::WriteSet) {
    for parameter in params {
        if undecoded_spelling(&parameter.name) {
            writes.opaque = true;
        } else {
            writes.insert_owned(semantic_argument_name(&parameter.name).to_string());
        }
    }
}

/// Whether R may decode `name` to another spelling: an escape (`` `\x78` ``)
/// or a raw string (`r"(x)"`).
fn undecoded_spelling(name: &str) -> bool {
    name.contains('\\') || matches!(name.as_bytes(), [b'r' | b'R', b'"' | b'\'', ..])
}
