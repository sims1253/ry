//! Calls with special evaluation: local environments, testthat blocks,
//! foreach, quoted and injected code, deferred calls, NSE quoting, and
//! `assign()`/`delayedAssign()`.

use super::*;
use crate::resolve::CallHeadBinding;

impl Checker {
    /// Base `local` evaluates `expr` in a fresh environment by default.
    pub(super) fn infer_local_environment_call(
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
        let explicit_other_env = bindings.arg_for_param(1).is_some();
        self.symbol_push_frame();
        if explicit_other_env {
            self.symbol_invalidate_frame();
        }
        let result = self.infer(block, &mut child);
        self.symbol_pop_frame();
        scope.uncertainty.prior_base_apply_rebinds |= child.uncertainty.prior_base_apply_rebinds;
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
        if unproven_callee {
            self.symbol_push_frame();
        }
        for expression in expressions {
            self.infer(expression, &mut child);
        }
        if unproven_callee {
            self.symbol_pop_frame();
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
    pub(super) fn infer_testthat_block_call(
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
                self.symbol_push_frame();
                for argument in args {
                    self.infer(&argument.value, &mut child);
                }
                self.symbol_pop_frame();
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
        self.symbol_push_frame();
        self.infer(&args[code].value, &mut child);
        self.symbol_pop_frame();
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
    pub(super) fn infer_foreach_infix_call(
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
        let is_child_frame = semantic_name != "%do%";
        let mut local = if !is_child_frame {
            scope.independent_execution_scope()
        } else {
            scope.function_execution_scope()
        };
        if is_child_frame {
            self.symbol_push_frame();
        }
        for binding in bindings {
            local.insert(binding.clone(), RType::unknown());
            self.symbol_mark_shadowed(&binding);
        }
        let result = self.infer(&args[1].value, &mut local);
        if is_child_frame {
            self.symbol_pop_frame();
        }
        Some(result)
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
    pub(super) fn infer_quoted_infix_call(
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
    pub(super) fn infer_injected_call(
        &mut self,
        name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        // The caller only reaches here for an unmasked head: cli's own
        // `new_class(class_name, ...)` must not be checked against S7's.
        let bare = !has_double_colon(name);
        let resolved = self.resolve_typeshed_sig_fast(name).map(|(sig, _)| sig);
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
            let candidates = ry_typeshed::packages_with_injects().iter().copied().chain(
                self.user_stubs
                    .keys()
                    .map(String::as_str)
                    .filter(|pkg| *pkg != "base" && !ry_typeshed::package_has_injects(pkg)),
            );
            for package in candidates {
                if !self.package_may_inject(package) {
                    continue;
                }
                if let Some(sig) = self
                    .package_typeshed(package)
                    .and_then(|typeshed| typeshed.functions.get(lookup_name))
                    .filter(|signature| !signature.injects.is_empty())
                {
                    return Some(if self.user_stubs.contains_key(package) {
                        crate::resolve::StubSig::Owned(Box::new(sig.clone()))
                    } else {
                        let static_sig = ry_typeshed::load_package(package)
                            .and_then(|t| t.functions.get(lookup_name))
                            .expect("embedded package sig");
                        crate::resolve::StubSig::Static(static_sig)
                    });
                }
            }
            None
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
        let mut arg_origins = Vec::with_capacity(args.len());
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
                arg_origins.push(self.value_origin_for_expr(&argument.value, scope));
                arg_types.push(self.infer(&argument.value, scope));
                continue;
            }
            let mut child = scope.function_execution_scope();
            let injects_fixed_names = specs.iter().any(|spec| !spec.names.is_empty());
            self.symbol_push_frame();
            for spec in specs {
                for source in &spec.strings_from {
                    for (source_index, source_argument) in args.iter().enumerate() {
                        let source_parameter =
                            matches.param_for_arg[source_index].and_then(|index| params.get(index));
                        if source_parameter.is_some_and(|parameter| *parameter == source) {
                            for binding in injected_string_bindings(&source_argument.value) {
                                child.insert(binding.clone(), RType::unknown());
                                self.symbol_mark_shadowed(&binding);
                            }
                        }
                    }
                }
                for binding in &spec.names {
                    child.insert(binding.clone(), RType::unknown());
                    self.symbol_mark_shadowed(binding);
                }
            }
            // Non-empty for a non-portable `R6Class()` call only, and the
            // injected params there are exactly the three member lists.
            for (member, member_type) in &member_bindings {
                child.insert(member.clone(), member_type.clone());
                self.symbol_mark_shadowed(member);
            }
            let injected_result = if injects_fixed_names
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
            };
            self.symbol_pop_frame();
            arg_origins.push(None);
            arg_types.push(injected_result);
        }
        if !speculative {
            self.check_typeshed_call_arguments(
                lookup_name,
                !bare,
                &signature,
                args,
                &arg_types,
                &arg_origins,
                span,
            );
        }
        let result = self.apply_sig(&signature, &arg_types, args);
        if self.capturing_uses() {
            self.record_call_origin(span, crate::use_facts::TypeOrigin::Stub);
        }
        Some(result)
    }

    /// `assign("name", ..., envir = asNamespace("pkg"))`: the binding
    /// becomes visible to qualified lookups only.
    pub(super) fn infer_namespace_registration_assign(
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

    /// `hasArg` (captures its argument name) and `on.exit` (evaluates
    /// `expr` when the enclosing function returns).
    pub(super) fn infer_deferred_call(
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
                    // A name the body assigns may hold a function by exit
                    // time, so it loses an arithmetic result's
                    // non-function fact here too (#972).
                    if let Some(assigned) = self.deferred_captures.last() {
                        for name in assigned {
                            if exit_scope
                                .get(name)
                                .is_none_or(|binding| binding.value_facts.non_function)
                            {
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

    /// The NSE/quoting cluster: calls whose arguments are not regular
    /// evaluated values — package attachment, quoting forms, environment
    /// loaders, FFI primitives, and NSE-symbol functions without stub
    /// eval metadata.
    pub(super) fn infer_nse_quoting_call(
        &mut self,
        semantic_name: &str,
        lookup_name: &str,
        head_binding: CallHeadBinding,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        // Detaching a package invalidates the ordinary default-search-path
        // assumption, including methods::new being available as bare `new`,
        // and means a later `library()` call may re-attach a package fresh.
        if lookup_name == "detach" && self.resolves_to_base(semantic_name, scope) {
            scope.mark_search_path_unknown();
            self.executed_attachments.clear();
        }

        // `library(foo)` and `require(foo)` take a package name (and `help` in
        // `library()`) via `substitute()` when `character.only` is FALSE, while
        // evaluating their other control arguments normally. A locally shadowed
        // or non-base-imported `library`/`require` (or shadowed `::` on a
        // qualified call) is an ordinary call instead.
        let unmasked = !head_binding.is_local()
            && (has_double_colon(semantic_name)
                || !self
                    .imported_from
                    .get(semantic_name)
                    .is_some_and(|pkg| pkg != "base"))
            && !(has_double_colon(semantic_name)
                && self.literal_bindings_may_be_shadowed(
                    ["::", "`::`", ":::", "`:::`"],
                    &HashSet::new(),
                    scope,
                ));
        if unmasked
            && let Some(parsed) = ry_workspace::parse_attach_call(semantic_name, args, |helper| {
                if helper == "::" {
                    !self.literal_bindings_may_be_shadowed(
                        ["::", "`::`", ":::", "`:::`"],
                        &HashSet::new(),
                        scope,
                    )
                } else {
                    self.resolves_to_base_lenient(helper, scope)
                }
            })
        {
            return Some(self.infer_attach_call(parsed, args, span, scope));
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
        if semantic_name == "data" && unmasked {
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

        if semantic_name == "load" && unmasked {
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
        // package or introduce unqualified bindings. Check RY132 on literal
        // package names before letting it fall through to the base typeshed.
        if unmasked
            && crate::semantic_lists::bare_name(semantic_name) == "requireNamespace"
            && self.resolves_to_base_lenient(semantic_name, scope)
            && !scope.data_mask_unknown
            && let Some((package, pkg_span)) =
                crate::infer::narrow::literal_require_namespace_package(args)
        {
            self.check_declared_package_dependency(package, pkg_span);
        }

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

        // `base::trace(what, tracer, exit, at, print, signature, where, edit)`
        // delegates to `methods:::.TraceWithMethods`, which substitutes a bare
        // symbol `what` without evaluating it on the S4 reference-class path
        // (`methods:::.dollarForEnvRefClass`, selected by `where`). When `where`
        // is omitted (or missing) or is known to be an ordinary environment, GNU
        // R evaluates `what`; non-symbol `what` expressions (including
        // parenthesized `(x)`) and all other arguments (`tracer`, `exit`, `at`,
        // `print`, `signature`, `where`, `edit`) are always evaluated.
        if lookup_name == "trace" && unmasked && self.resolves_to_base(semantic_name, scope) {
            let matched = match_arguments(
                &[
                    "what",
                    "tracer",
                    "exit",
                    "at",
                    "print",
                    "signature",
                    "where",
                    "edit",
                ],
                args,
            );
            let what_index = matched.arg_for_param(0);
            let where_arg = matched
                .arg_for_param(6)
                .map(|index| &args[index])
                .filter(|arg| !matches!(arg.value, Expr::Missing(_)));
            let has_forwarded_dots = args.iter().any(|arg| self.is_forwarded_dots(arg));
            let may_select_ref_class = match where_arg {
                Some(arg) => {
                    !self.is_ordinary_environment_expr(&arg.value, scope)
                        || (arg.name.as_deref().map(semantic_argument_name) != Some("where")
                            && has_forwarded_dots)
                }
                None => has_forwarded_dots,
            };
            for (index, argument) in args.iter().enumerate() {
                if may_select_ref_class
                    && Some(index) == what_index
                    && matches!(
                        &argument.value,
                        Expr::Ident { name, span }
                            if !has_double_colon(name)
                                && argument.span.end == span.end
                                && self.source.get(span.start..span.end) == Some(name.as_str())
                    )
                {
                    continue;
                }
                let _ = self.infer(&argument.value, scope);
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

    /// Whether `expr` is known to evaluate to a plain non-S4 environment
    /// (not an S4 `envRefClass` or `refClassRepresentation`).
    fn is_ordinary_environment_expr(&self, expr: &Expr, scope: &Scope) -> bool {
        match expr {
            Expr::Ident { name, .. } => scope
                .get(name)
                .is_some_and(|ty| matches!(ty.mode, Mode::Environment)),
            Expr::Call { func, args, .. } => {
                let Some(callee) = callee_name(func) else {
                    return false;
                };
                let bare = crate::semantic_lists::bare_name(&callee);
                let is_env_ctor = matches!(bare, "asNamespace" | "getNamespace")
                    || (bare == "environment" && args.is_empty())
                    || crate::semantic_lists::ENVIRONMENT_CONSTRUCTORS.contains(&bare);
                if !is_env_ctor {
                    return false;
                }
                let semantic = scope.function_alias(&callee).unwrap_or(&callee);
                !self.call_head_binding(semantic, bare, scope).is_local()
                    && self.resolves_to_base(semantic, scope)
            }
            _ => false,
        }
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
    pub(super) fn infer_local_assign_call(
        &mut self,
        semantic_name: &str,
        args: &[Arg],
        scope: &mut Scope,
    ) -> Option<RType> {
        let bare = semantic_argument_name(crate::semantic_lists::bare_name(semantic_name));
        let base_query = if has_double_colon(semantic_name) {
            semantic_name
        } else {
            bare
        };
        if bare != "assign"
            || (has_double_colon(semantic_name)
                && self.literal_bindings_may_be_shadowed(
                    ["::", "`::`", ":::", "`:::`"],
                    &HashSet::new(),
                    scope,
                ))
            || !self.resolves_to_base_lenient(base_query, scope)
        {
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
    pub(super) fn infer_local_delayed_assign_call(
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
                let saved_executed_attachments = self.executed_attachments.clone();
                let saved_selective_bindings = self.selective_attached_bindings.clone();
                self.symbol_mark_fn_walked(*span);
                self.symbol_push_frame();
                for parameter in params {
                    self.record_symbol_param(&parameter.name, parameter.span);
                }
                self.push_enclosing_formals(params, body, *span);
                self.walk_block(body, &mut inner, None);
                self.enclosing_formals.pop();
                self.symbol_pop_frame();
                self.executed_attachments = saved_executed_attachments;
                self.selective_attached_bindings = saved_selective_bindings;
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

    fn infer_attach_call(
        &mut self,
        parsed: ry_workspace::AttachCall<'_>,
        args: &[Arg],
        call_span: Span,
        scope: &mut Scope,
    ) -> RType {
        use ry_workspace::{AttachCallKind, TriBool};

        if parsed.valid_match
            && !parsed.has_dots
            && !parsed.conflicting_filters
            && parsed.help_arg.is_none()
            && let Some(package) = parsed.package
        {
            let pkg_span = parsed
                .package_arg
                .map_or(call_span, |index| span_of(&args[index].value));
            self.check_declared_package_dependency(package, pkg_span);
        }

        if parsed.valid_match {
            // Infer ordinary evaluated control arguments before applying
            // attachment effects. `package` and `help` are NSE-quoted via
            // `substitute()` unless `character.only` is literally `TRUE`
            // (and `help` is only reached when `package` is omitted).
            for (index, argument) in args.iter().enumerate() {
                if matches!(argument.value, Expr::Missing(_)) {
                    continue;
                }
                if Some(index) == parsed.package_arg {
                    if parsed.character_only == TriBool::True {
                        let _ = self.infer(&argument.value, scope);
                    }
                    continue;
                }
                if Some(index) == parsed.help_arg {
                    if parsed.package_arg.is_none() && parsed.character_only == TriBool::True {
                        let _ = self.infer(&argument.value, scope);
                    }
                    continue;
                }
                let _ = self.infer(&argument.value, scope);
            }
        }

        if parsed.has_dots {
            scope.mark_search_path_unknown();
        } else if parsed.valid_match && !parsed.conflicting_filters {
            if parsed.package.is_some() {
                let entries: Vec<(String, ry_workspace::AttachmentSelection)> = parsed
                    .attached_entries(&self.user_stubs)
                    .into_iter()
                    .map(|(pkg, sel)| (pkg.to_owned(), sel))
                    .collect();
                for (package, selection) in entries {
                    // In R, calling `library(pkg, ...)` when `"package:pkg"` is
                    // already on `search()` is a no-op.
                    if self.executed_attachments.contains_key(&package)
                        || self.package_facts.pre_attached.contains(&package)
                    {
                        continue;
                    }
                    // A closed `include.only` attachment cannot introduce any
                    // export outside its listed names, even for a partial or
                    // unstubbed package.
                    if selection.is_closed_include_only().is_none() {
                        if self.package_is_partial(&package) {
                            scope.mark_partial_stub_open();
                        } else if !self.package_has_complete_exports(&package) {
                            scope.mark_search_path_unknown();
                        }
                    }
                    record_attachment_selection(
                        &mut self.loaded,
                        &mut self.loaded_selections,
                        package.clone(),
                        selection.clone(),
                    );
                    record_attachment_selection(
                        &mut self.bare_loaded,
                        &mut self.bare_selections,
                        package.clone(),
                        selection.clone(),
                    );
                    self.refresh_search_paths();
                    if !self.in_dead_arm {
                        self.executed_attachments.insert(package, selection);
                    }
                }
            } else if parsed.package_arg.is_some() {
                // Dynamic package name (`library(pkg, character.only = TRUE)`):
                // if `include.only` is a closed literal set and `attach.required`
                // is FALSE, only those exact names can enter the search path.
                if let Some(included) = parsed.selection.is_closed_include_only()
                    && parsed.attach_required == TriBool::False
                {
                    if !self.in_dead_arm {
                        self.selective_attached_bindings
                            .extend(included.iter().cloned());
                    }
                } else if parsed.character_only != TriBool::False {
                    scope.mark_search_path_unknown();
                }
            }
        }

        match parsed.kind {
            AttachCallKind::Require => {
                if !parsed.valid_match && !parsed.has_dots {
                    RType::unknown()
                } else {
                    RType::new(Mode::Logical, Length::One)
                }
            }
            AttachCallKind::Library => {
                if !parsed.valid_match || parsed.conflicting_filters {
                    RType::unknown()
                } else if parsed.package_arg.is_some() {
                    match parsed.logical_return {
                        TriBool::True => RType::new(Mode::Logical, Length::One),
                        TriBool::False => RType::new(Mode::Character, Length::Nonempty),
                        TriBool::Unknown => RType::unknown(),
                    }
                } else if parsed.help_arg.is_some() {
                    RType::unknown()
                } else {
                    RType::new(Mode::List, Length::Unknown)
                        .with_class(ClassVector::single("libraryIQR"))
                }
            }
        }
    }
}

fn record_attachment_selection(
    loaded: &mut Arc<HashSet<String>>,
    selections: &mut Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    package: String,
    selection: ry_workspace::AttachmentSelection,
) {
    let newly_inserted = if loaded.contains(&package) {
        false
    } else {
        Arc::make_mut(loaded).insert(package.clone());
        true
    };
    let effective = if newly_inserted {
        selection
    } else {
        let existing = selections
            .get(&package)
            .cloned()
            .unwrap_or(ry_workspace::AttachmentSelection::All);
        existing.join(&selection)
    };
    if effective == ry_workspace::AttachmentSelection::All {
        if selections.contains_key(&package) {
            Arc::make_mut(selections).remove(&package);
        }
    } else if selections.get(&package) != Some(&effective) {
        Arc::make_mut(selections).insert(package, effective);
    }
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
