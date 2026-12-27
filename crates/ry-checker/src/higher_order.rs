use super::*;
use crate::infer::*;

mod purrr;

fn matched_argument_type<'a>(
    arg_types: &'a [RType],
    argument_match: &ArgumentMatch,
    formal_index: usize,
) -> Option<&'a RType> {
    argument_match
        .arg_for_param(formal_index)
        .and_then(|index| arg_types.get(index))
}

/// Coercion, extraction, and recycling may dispatch before the callback.
/// The exception describes only base lapply/sapply/vapply's X argument:
/// their lexical as.list.data.frame conversion drops the outer class before
/// iteration. It says nothing about length.data.frame or [[.data.frame.
fn callback_input_may_dispatch(ty: &RType, base_list_apply: bool) -> bool {
    let exact_data_frame = base_list_apply
        && ty.mode == Mode::List
        && ty.class.known
        && !ty.class.guarded
        && !ty.class.storage_proxy
        && ty.class.len == 1
        && ty.class.contains("data.frame");
    let classless = ty.class.is_classless() && !ty.class.storage_proxy;
    (!classless && !exact_data_frame)
        || (ty.mode == Mode::Union
            && ty.members.as_ref().is_none_or(|members| {
                members
                    .iter()
                    .any(|member| callback_input_may_dispatch(member, base_list_apply))
            }))
}

fn tapply_index_may_dispatch(ty: &RType) -> bool {
    if callback_input_may_dispatch(ty, false) {
        return true;
    }
    match ty.mode {
        Mode::List => ty.columns.as_ref().is_none_or(|schema| {
            !schema.complete
                || schema.columns.is_empty()
                || schema
                    .columns
                    .iter()
                    .any(|(_, column)| tapply_index_may_dispatch(column))
        }),
        Mode::Union => ty
            .members
            .as_ref()
            .is_none_or(|members| members.iter().any(tapply_index_may_dispatch)),
        _ => false,
    }
}

fn callback_input_type(ty: &RType, base_list_apply: bool) -> RType {
    if callback_input_may_dispatch(ty, base_list_apply) {
        RType::unknown()
    } else {
        ty.clone()
    }
}

fn argument_bound_to_formal<'a>(
    args: &'a [Arg],
    argument_match: &ArgumentMatch,
    formal_index: usize,
) -> Option<&'a Arg> {
    argument_match
        .arg_for_param(formal_index)
        .and_then(|index| args.get(index))
}

fn simplify_control(
    base_identity: Option<bool>,
    forwarded_dots: bool,
    params: &[ParamSpec],
    args: &[Arg],
    argument_match: &ArgumentMatch,
) -> Option<bool> {
    match base_identity {
        Some(true) => {}
        Some(false) => return Some(true),
        // An unresolved bare name may be supplied by an attached package;
        // its control must not be treated as the base contract by default.
        None => return None,
    }
    let control = params
        .iter()
        .position(|param| matches!(param.name.as_str(), "simplify" | "SIMPLIFY"));
    let Some(control) = control else {
        return Some(true);
    };
    let Some(argument) = argument_bound_to_formal(args, argument_match, control) else {
        // Forwarded dots can supply an omitted simplify control, so the
        // default cannot establish the base function's enabled contract.
        if forwarded_dots {
            return None;
        }
        return Some(true);
    };
    match &argument.value {
        Expr::Logical(value, _) => Some(*value),
        _ => None,
    }
}

fn callback_result_rejected(actual: &RType, target: &Mode) -> bool {
    let proven_non_na_logical = actual.value_facts.all_values_known
        && !actual.value_facts.prior_na
        && actual.value_facts.new_na == ry_core::types::NewNaProvenance::None;
    (!modes_compatible(&actual.mode, target)
        || matches!(actual.length, Length::Zero | Length::Known(0))
        || actual.length.proven_above_one())
        // purrr widens a scalar logical NA to the target's NA (#352); reject
        // a scalar logical for a non-logical target only when proven non-NA.
        && !(actual.mode == Mode::Logical
            && matches!(actual.length, Length::One | Length::Known(1))
            && !proven_non_na_logical)
}

fn definitely_nonempty(length: Length) -> bool {
    matches!(length, Length::One) || matches!(length, Length::Known(n) if n > 0)
}

fn result_may_be_empty(
    spec: &HigherOrderSpec,
    result_length: Option<Length>,
    inputs: &[RType],
) -> bool {
    if spec.callback_args == [CallbackArg::ElementsAfterCallback] {
        return inputs.is_empty()
            || inputs
                .iter()
                .any(|input| !definitely_nonempty(input.length));
    }
    spec.result.length_arg.is_some() && !result_length.is_some_and(definitely_nonempty)
}

/// With a `...` formal, every unmatched actual is part of dots (one
/// ordinary R argument match drives callback, source, length, and
/// template lookup throughout the higher-order path).
fn arguments_bound_to_dots<'a>(
    arg_types: &'a [RType],
    argument_match: &'a ArgumentMatch,
) -> impl Iterator<Item = &'a RType> {
    arg_types
        .iter()
        .enumerate()
        .filter_map(|(index, argument_type)| {
            // Preserve actual call order because Map/mapply pass that
            // order on to the callback.
            (argument_match.dots.is_some()
                && argument_match
                    .param_for_arg
                    .get(index)
                    .is_some_and(Option::is_none))
            .then_some(argument_type)
        })
}

impl Checker {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn infer_higher_order_call(
        &mut self,
        name: &str,
        signature: &FunctionSig,
        base_list_apply: bool,
        args: &[Arg],
        arg_types: &[RType],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        let spec = signature.higher_order.as_ref()?;
        // The simplification controls have this meaning only for the base
        // apply contracts. Resolve the callee before callback
        // traversal, which can extend the lexical scope with callback data.
        let base_simplification = if !matches!(
            crate::semantic_lists::bare_name(name),
            "sapply" | "mapply" | "tapply"
        ) {
            Some(false)
        } else if !ry_typeshed::has_user_stub(&self.user_stubs, "base")
            && self.resolves_to_base(name, scope)
        {
            Some(true)
        } else if crate::semantic_lists::has_double_colon(name)
            || ry_typeshed::has_user_stub(&self.user_stubs, "base")
        {
            Some(false)
        } else {
            None
        };
        let forwarded_dots = args.iter().any(|argument| self.is_forwarded_dots(argument));
        // A discarding walk would emit nothing from it. Its return type
        // stands in for a second, discarding walk of the same literal,
        // which made each level of a callback nest walk all deeper levels
        // again (#896).
        let walked_return = if self.discarding {
            None
        } else {
            self.walk_callback_for_diagnostics(
                name,
                signature,
                base_list_apply,
                args,
                arg_types,
                scope,
            )
        };
        // A fold's initializer describes only the first invocation. Later
        // accumulators are callback results, and zero iterations return the
        // initializer/input directly. Neither one invocation nor an input
        // element establishes the final result (including accumulated output).
        if spec
            .callback_args
            .contains(&CallbackArg::AccumulatorAndElement)
        {
            return Some(RType::unknown());
        }
        let argument_match = match_params(&signature.params, args);
        let simplify = simplify_control(
            base_simplification,
            forwarded_dots,
            &signature.params,
            args,
            &argument_match,
        );
        let declared_length = match &signature.return_ {
            ReturnSpec::Concrete(ty) => json_length_to_length(JsonLength::parse(&ty.length)),
            ReturnSpec::Slot(_) => Length::Unknown,
        };
        let base_tapply =
            base_simplification == Some(true) && crate::semantic_lists::bare_name(name) == "tapply";
        Some(self.infer_ho_result(
            name,
            spec,
            declared_length,
            args,
            arg_types,
            &argument_match,
            scope,
            span,
            simplify,
            walked_return,
            signature.are_params_degraded(),
            base_list_apply,
            base_tapply,
        ))
    }

    /// Per-builtin result-type computation. Used by both pass 2 (pure,
    /// via `infer_discarding`) and pass 3 (diagnostic-emitting). This is
    /// the pass-3 entry point: it calls `self.infer` on data
    /// arguments (which may emit RY010 etc.) before computing the
    /// element type.
    #[allow(clippy::too_many_arguments)]
    fn infer_ho_result(
        &mut self,
        name: &str,
        spec: &HigherOrderSpec,
        declared_length: Length,
        args: &[Arg],
        arg_types: &[RType],
        argument_match: &ArgumentMatch,
        scope: &Scope,
        span: Span,
        simplify: Option<bool>,
        walked_return: Option<Option<RType>>,
        params_degraded: bool,
        base_list_apply: bool,
        base_tapply: bool,
    ) -> RType {
        let inputs =
            self.higher_order_input_types(spec, arg_types, argument_match, base_list_apply);
        let result_length = spec
            .result
            .length_arg
            .and_then(|i| matched_argument_type(arg_types, argument_match, i))
            .map(|ty| callback_input_type(ty, base_list_apply).length);
        let callback_runs = !inputs.is_empty()
            && !inputs.iter().any(|ty| {
                matches!(ty.length, Length::Zero | Length::Known(0)) || ty.mode == Mode::Function
            });
        let forwarded_dots = args.iter().any(|argument| self.is_forwarded_dots(argument));
        let input_from_dots = |formal: usize| {
            argument_bound_to_formal(args, argument_match, formal)
                .is_none_or(|arg| self.is_forwarded_dots(arg))
        };
        let dots_may_supply_empty_input = forwarded_dots
            && spec.callback_args.iter().any(|cb_arg| match cb_arg {
                CallbackArg::ElementOfArg0 | CallbackArg::ElementsOfArg0 => input_from_dots(0),
                CallbackArg::ElementOfArg1 => input_from_dots(1),
                CallbackArg::ElementsAfterCallback => true,
                _ => false,
            });
        let callback_types = inputs.iter().map(RType::element).collect::<Vec<_>>();
        let callback = argument_bound_to_formal(args, argument_match, spec.callback_position)
            .map(|argument| &argument.value);
        let pluck_returns = callback
            .filter(|_| callback_runs && self.is_purrr_callback_call(name))
            .and_then(|callback| {
                self.purrr_pluck_returns(
                    callback,
                    &inputs,
                    spec,
                    args,
                    arg_types,
                    argument_match,
                    scope,
                )
            });
        let callback_return = if let Some(returns) = &pluck_returns {
            returns.iter().cloned().reduce(RType::join)
        } else {
            callback
                .filter(|_| callback_runs)
                .and_then(|callback| match walked_return {
                    Some(walked) => walked,
                    None => {
                        let callback = self.unwrap_callback_identity(callback, scope);
                        if self.is_purrr_callback_call(name)
                            && let Some(rhs) = self.purrr_formula_rhs(callback, scope)
                        {
                            let purrr_types = inputs
                                .iter()
                                .map(purrr::purrr_callback_element_type)
                                .collect::<Vec<_>>();
                            return self.callback_literal_return(
                                &[],
                                &[Stmt::Expr(rhs.clone())],
                                &[],
                                &self.purrr_formula_scope(
                                    scope,
                                    &purrr_types,
                                    spec,
                                    args,
                                    arg_types,
                                    argument_match,
                                ),
                                self.closure_depth,
                            );
                        }
                        if self.is_purrr_callback_call(name)
                            && self.purrr_callback_has_bound_spec(callback, scope)
                        {
                            return None;
                        }
                        self.callback_return_type(callback, &callback_types, scope)
                    }
                })
        };
        // A stub degraded for version drift (#811) or trust threshold (#994)
        // does not enforce its callback parameter contract, nor does a call
        // whose unresolved iteration input may come from forwarded `...` (which
        // can be empty at runtime).
        if let Some(target) = spec
            .callback_return_mode
            .as_deref()
            .filter(|_| !params_degraded && !dots_may_supply_empty_input)
            .and_then(concrete_json_mode)
            // Exact outer schemas describe each actual iteration. A proven
            // bad row must not disappear when joined with valid rows.
            && let Some(actual) = pluck_returns.as_ref()
                .and_then(|returns| returns.iter().find(|actual| callback_result_rejected(actual, &target)))
                .or(callback_return.as_ref())
            && callback_result_rejected(actual, &target)
        {
            let bare_name = crate::semantic_lists::bare_name(name);
            self.emit(
                Severity::Error,
                span,
                "RY080",
                format!("`{bare_name}` requires a scalar `{target}` callback result, but the callback returns `{actual}`; R rejects this result"),
            );
        }
        match spec.result.kind {
            HigherOrderResultKind::ListOfCallbackReturn => {
                let length = result_length.unwrap_or(Length::Unknown);
                let mut result = RType::new(Mode::List, length);
                if spec.result.include_callback_schema {
                    if let Some(element_type) = callback_return
                        && !element_type.mode.is_unknown()
                    {
                        let n = match length {
                            Length::Known(n) if n > 0 => n,
                            _ => 1,
                        };
                        result = result.with_columns(Arc::new(ColumnSchema {
                            columns: (0..n)
                                .map(|i| (format!("[[{}]]", i + 1), element_type.clone()))
                                .collect(),
                            complete: matches!(length, Length::Known(_)),
                            locally_constructed: false,
                        }));
                    }
                }
                result
            }
            HigherOrderResultKind::VectorOf => {
                let mode = higher_order_mode(spec.result.mode.as_deref());
                if mode.is_unknown() {
                    return RType::unknown();
                }
                let length = result_length.unwrap_or(declared_length);
                RType::new(mode, length)
            }
            HigherOrderResultKind::SameAsArg0 => {
                let mut result = matched_argument_type(
                    arg_types,
                    argument_match,
                    spec.result.source_arg.unwrap_or(0),
                )
                .cloned()
                .unwrap_or_else(RType::unknown);
                if spec.result.unknown_length {
                    result.length = Length::Unknown;
                    if result.mode == Mode::List && !result.class.contains("data.frame") {
                        result.columns = None;
                    }
                }
                result
            }
            HigherOrderResultKind::CallbackReturn => {
                if let Some(index) = spec.result.source_arg {
                    matched_argument_type(arg_types, argument_match, index)
                        .map(RType::element)
                        .unwrap_or_else(RType::unknown)
                } else {
                    callback_return.unwrap_or_else(RType::unknown)
                }
            }
            HigherOrderResultKind::FirstArg => matched_argument_type(
                arg_types,
                argument_match,
                spec.result.source_arg.unwrap_or(0),
            )
            .cloned()
            .unwrap_or_else(RType::unknown),
            HigherOrderResultKind::Simplify => {
                if spec.callback_args == [CallbackArg::Unknown] {
                    return Self::ho_rapply(args, arg_types, argument_match);
                }
                if simplify != Some(true) {
                    return if simplify == Some(false) {
                        RType::new(Mode::List, Length::Unknown)
                    } else {
                        RType::unknown()
                    };
                }
                // Some contracts (tapply) have no source-length field.
                // Dispatch on X or INDEX can still skip the callback and return
                // a default value whose mode differs from the callback's return.
                let tapply_index_dispatches = base_tapply
                    && matched_argument_type(arg_types, argument_match, 1)
                        .is_none_or(tapply_index_may_dispatch);
                if inputs
                    .iter()
                    .any(|input| callback_input_may_dispatch(input, base_list_apply))
                    || tapply_index_dispatches
                    || result_may_be_empty(spec, result_length, &inputs)
                {
                    return RType::unknown();
                }
                match callback_return {
                    Some(ty)
                        if matches!(ty.length, Length::One)
                            && !ty.mode.is_unknown_or_non_vector()
                            && !matches!(ty.mode, Mode::List | Mode::Union) =>
                    {
                        let length = result_length.unwrap_or(Length::Unknown);
                        RType::new(ty.mode, length)
                    }
                    _ => RType::unknown(),
                }
            }
            HigherOrderResultKind::FunValueTemplate => {
                let template = spec
                    .result
                    .template_position
                    .and_then(|i| matched_argument_type(arg_types, argument_match, i))
                    .cloned()
                    .unwrap_or_else(RType::unknown);
                // R rejects a non-vector `FUN.VALUE`.
                let mode = if template.mode == Mode::Union || template.mode.is_known_non_vector() {
                    Mode::Opaque
                } else {
                    template.mode
                };
                let length = if matches!(template.length, Length::One) {
                    result_length.unwrap_or(Length::Unknown)
                } else {
                    Length::Unknown
                };
                RType::new(mode, length)
            }
            HigherOrderResultKind::CallbackIdentity => {
                self.ho_callback_identity(spec, args, argument_match, scope)
            }
        }
    }

    fn higher_order_input_types(
        &self,
        spec: &HigherOrderSpec,
        arg_types: &[RType],
        argument_match: &ArgumentMatch,
        base_list_apply: bool,
    ) -> Vec<RType> {
        let mut types = Vec::new();
        for callback_arg in &spec.callback_args {
            match callback_arg {
                CallbackArg::ElementOfArg0 => types.push(
                    matched_argument_type(arg_types, argument_match, 0)
                        .map(|ty| callback_input_type(ty, base_list_apply))
                        .unwrap_or_else(RType::unknown),
                ),
                CallbackArg::ElementOfArg1 => types.push(
                    matched_argument_type(arg_types, argument_match, 1)
                        .map(|ty| callback_input_type(ty, false))
                        .unwrap_or_else(RType::unknown),
                ),
                CallbackArg::ElementsOfArg0 => {
                    let input = matched_argument_type(arg_types, argument_match, 0)
                        .map(|ty| callback_input_type(ty, false));
                    if input
                        .as_ref()
                        .is_some_and(|ty| matches!(ty.length, Length::Zero | Length::Known(0)))
                    {
                        continue;
                    }
                    if let Some(schema) = input
                        .as_ref()
                        .and_then(|ty| ty.columns.as_ref())
                        .filter(|schema| schema.complete)
                    {
                        types.extend(
                            schema
                                .columns
                                .iter()
                                .map(|(_, ty)| callback_input_type(ty, false)),
                        );
                    } else {
                        types.push(RType::unknown());
                    }
                }
                CallbackArg::Unknown => types.push(RType::unknown()),
                CallbackArg::AccumulatorAndElement => {
                    types.extend([RType::unknown(), RType::unknown()]);
                }
                CallbackArg::ElementsAfterCallback => types.extend(
                    arguments_bound_to_dots(arg_types, argument_match)
                        .map(|ty| callback_input_type(ty, false)),
                ),
            }
        }
        types
    }

    /// If `expr` is a `purrr::in_parallel(.f)` / `in_parallel(.f)` call
    /// wrapping a function literal or name, return the inner `.f`.
    /// `in_parallel` is type-transparent (purrr >= 1.1.0), so callers
    /// that infer a callback's return type or walk its body should look
    /// through it. Returns the original expression unchanged otherwise or when
    /// a local binding masks the wrapper.
    pub(crate) fn unwrap_callback_identity<'a>(&self, expr: &'a Expr, scope: &Scope) -> &'a Expr {
        let Expr::Call { func, args, .. } = expr else {
            return expr;
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            return expr;
        };
        let Some((sig, owner_package)) = self.resolve_typeshed_sig_with_package(name) else {
            return expr;
        };
        let Some(spec) = sig.higher_order.as_ref() else {
            return expr;
        };
        if !matches!(spec.result.kind, HigherOrderResultKind::CallbackIdentity) {
            return expr;
        }
        let bare = crate::semantic_lists::bare_name(name);
        let masked = if crate::semantic_lists::has_triple_colon(name) {
            self.literal_bindings_may_be_shadowed([":::", "`:::`"], &HashSet::new(), scope)
        } else if crate::semantic_lists::has_double_colon(name) {
            self.literal_bindings_may_be_shadowed(["::", "`::`"], &HashSet::new(), scope)
        } else {
            let plain = bare.trim_matches('`');
            let quoted = format!("`{plain}`");
            let lexical = scope.is_lexical_function(plain)
                || scope.binding_may_be_callee(plain)
                || scope.is_lexical_function(&quoted)
                || scope.binding_may_be_callee(&quoted);
            let imported_elsewhere = self
                .imported_from
                .get(plain)
                .is_some_and(|pkg| Some(pkg.as_str()) != owner_package);
            // Inside the package that defines the wrapper itself (e.g. purrr's
            // own tests calling `in_parallel`), the single package-source
            // definition is the wrapper rather than a masking user function.
            let project_masks = |raw: &str| {
                self.fn_table.functions.binds(raw)
                    && !(owner_package.is_some()
                        && self.fn_table.functions.has_single_definition(raw)
                        && self.fn_table.functions.has_single_contract(raw)
                        && self
                            .fn_table
                            .functions
                            .live_named(raw)
                            .is_some_and(|f| f.source_package.as_deref() == owner_package))
            };
            lexical || imported_elsewhere || project_masks(plain) || project_masks(&quoted)
        };
        if masked {
            return expr;
        }
        let argument_match = match_params(&sig.params, args);
        argument_bound_to_formal(args, &argument_match, spec.callback_position)
            .map(|arg| &arg.value)
            .unwrap_or(expr)
    }

    /// `purrr::in_parallel(.f)`: a type-transparent wrapper (purrr >=
    /// 1.1.0). Returns `.f` unchanged so `map(sims, in_parallel(f))`
    /// checks identically to `map(sims, f)`. `.f` may be a function
    /// literal (returned as a function value) or a name (resolved via
    /// the scope/typeshed to a function value).
    pub(crate) fn ho_callback_identity(
        &mut self,
        spec: &HigherOrderSpec,
        args: &[Arg],
        argument_match: &ArgumentMatch,
        scope: &Scope,
    ) -> RType {
        let cb = match argument_bound_to_formal(args, argument_match, spec.callback_position) {
            Some(argument) => &argument.value,
            None => return RType::unknown(),
        };
        match cb {
            Expr::Function { .. } => RType::scalar(Mode::Function),
            Expr::Ident { name, .. } => {
                // A bound function value resolves to its type; an
                // unbound name that names a typeshed function resolves
                // to a function value; anything else is treated as a
                // function (in_parallel is transparent, and an unknown
                // callback is most plausibly a function from a package
                // we don't model).
                scope
                    .get(name)
                    .cloned()
                    .unwrap_or(RType::scalar(Mode::Function))
            }
            _ => RType::unknown(),
        }
    }

    /// Recursive simplification can return NULL, an atomic vector, or a list.
    /// Only literal list/replace controls establish a retained outer shape.
    fn ho_rapply(args: &[Arg], arg_types: &[RType], argument_match: &ArgumentMatch) -> RType {
        let Some(Expr::String(how, _)) =
            argument_bound_to_formal(args, argument_match, 4).map(|argument| &argument.value)
        else {
            return RType::unknown();
        };
        // R's match.arg() accepts unique nonempty prefixes of these modes.
        if how.is_empty() {
            return RType::unknown();
        }
        let input = matched_argument_type(arg_types, argument_match, 0);
        if "list".starts_with(how.as_str()) {
            return RType::new(Mode::List, input.map_or(Length::Unknown, |ty| ty.length));
        }
        if "replace".starts_with(how.as_str()) {
            if let Some(input) = input.filter(|ty| ty.mode == Mode::List) {
                return RType::new(Mode::List, input.length).with_class(input.class.clone());
            }
        }
        // replace also accepts expressions, whose runtime mode is not modeled.
        // unlist depends on recursive leaves, filtering, defaults, and callbacks.
        RType::unknown()
    }

    /// Infer the return type of a single callback invocation, given the
    /// argument types the higher-order function will pass to it.
    ///
    /// Covers four callback forms:
    ///   * `Expr::Function { params, body }` (anonymous literal): walk
    ///     the body with a scope containing the params bound to the
    ///     element types, collecting returns. Bounded by
    ///     `MAX_CLOSURE_DEPTH`.
    ///   * `Expr::Ident { name }` bound in scope to a
    ///     `Mode::Function` value with `fn_sig`: use the signature's
    ///     return type.
    ///   * `Expr::Ident { name }` referring to a user-fn: read its
    ///     refined return slot.
    ///   * `Expr::Ident { name }` referring to a typeshed function:
    ///     apply its signature with the element types as arguments.
    ///
    /// Returns `None` when the callback form is not recognized or the
    /// return type is opaque (caller falls back to the conservative
    /// per-builtin default).
    pub(crate) fn callback_return_type(
        &mut self,
        callback: &Expr,
        call_arg_types: &[RType],
        scope: &Scope,
    ) -> Option<RType> {
        // Look through a `purrr::in_parallel(.f)` / `in_parallel(.f)`
        // wrapper: it is type-transparent, so the callback's return is
        // the inner function's return.
        let callback = self.unwrap_callback_identity(callback, scope);
        match callback {
            Expr::Function { params, body, .. } => self.callback_literal_return(
                params,
                body,
                call_arg_types,
                scope,
                self.closure_depth,
            ),
            Expr::Ident { name, .. } => {
                // A qualified callback (`base::sqrt` passed to `sapply`)
                // never reads a local binding, and names a project
                // definition only from that package's sources.
                let callee = Callee::parse(name);
                let lookup_name = callee.member();
                // Bound closure value in scope?
                if !callee.is_qualified()
                    && let Some(t) = scope.get(lookup_name)
                {
                    if matches!(t.mode, Mode::Function) {
                        if let Some(sig) = &t.fn_sig {
                            return Some((*sig.return_type).clone());
                        }
                        return None;
                    }
                    if matches!(t.mode, Mode::Union)
                        && let Some(members) = &t.members
                        && !members.is_empty()
                        && members.iter().all(|member| member.mode == Mode::Function)
                    {
                        let returns = members.iter().map(|member| {
                            member
                                .fn_sig
                                .as_ref()
                                .map(|signature| (*signature.return_type).clone())
                                .unwrap_or_else(RType::unknown)
                        });
                        return Some(join_all(returns));
                    }
                }
                // User-defined function in the FnTable?
                let function = if callee.is_qualified() {
                    self.fn_table.functions.select(callee)
                } else {
                    self.fn_table.functions.live_named(lookup_name)
                };
                if let Some(f) = function {
                    let rt = self.read_return_slot(f.return_slot);
                    if !rt.mode.is_unknown() {
                        return Some(rt);
                    }
                    return None;
                }
                // Typeshed function?
                if let Some(sig) = self.resolve_typeshed_sig(name) {
                    return Some(self.apply_sig(&sig, call_arg_types, &[]));
                }
                None
            }
            _ => None,
        }
    }

    /// Walk an anonymous function literal's body to infer its return
    /// type, given the argument types the caller will pass: the shared
    /// [`Checker::walk_literal_returns`] walk with params bound from
    /// the call-site argument types instead of declared defaults.
    /// Used by `callback_return_type` for the inline-literal case.
    pub(crate) fn callback_literal_return(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        call_arg_types: &[RType],
        captured_scope: &Scope,
        depth: usize,
    ) -> Option<RType> {
        if depth >= MAX_CLOSURE_DEPTH {
            return None;
        }
        self.walk_literal_returns(params, body, captured_scope, depth, |scope| {
            for (i, p) in params.iter().enumerate() {
                let t = call_arg_types.get(i).cloned().unwrap_or(RType::unknown());
                scope.insert(p.name.clone(), t);
            }
        })
    }

    fn fold_callback_inputs(
        signature: &FunctionSig,
        args: &[Arg],
        arg_types: &[RType],
        argument_match: &ArgumentMatch,
    ) -> Vec<RType> {
        let unknown = || vec![RType::unknown(), RType::unknown()];
        // Dots can supply controls or shift positional matching.
        if args
            .iter()
            .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
        {
            return unknown();
        }
        let formal = |name| signature.params.iter().position(|param| param.name == name);
        let actual =
            |name| formal(name).and_then(|i| argument_bound_to_formal(args, argument_match, i));
        let (data, init, right) = if formal("right").is_some() {
            let right = match actual("right").map(|arg| &arg.value) {
                None | Some(Expr::Missing(_)) => Some(false),
                Some(Expr::Logical(value, _)) => Some(*value),
                _ => None,
            };
            (formal("x"), actual("init"), right)
        } else if formal(".dir").is_some() {
            let right = match actual(".dir").map(|arg| &arg.value) {
                None | Some(Expr::Missing(_)) => Some(false),
                Some(Expr::String(value, _)) if value == "forward" => Some(false),
                Some(Expr::String(value, _)) if value == "backward" => Some(true),
                _ => None,
            };
            (formal(".x"), actual(".init"), right)
        } else {
            return unknown();
        };
        let Some(input) = data.and_then(|i| matched_argument_type(arg_types, argument_match, i))
        else {
            return unknown();
        };
        if callback_input_may_dispatch(input, false) {
            return unknown();
        }
        let init_missing = init.is_none_or(|arg| matches!(arg.value, Expr::Missing(_)));
        if matches!(input.length, Length::Zero | Length::Known(0))
            || (init_missing && matches!(input.length, Length::One | Length::Known(1)))
        {
            return Vec::new();
        }
        // Keep the element operand precise, but never reuse the initializer
        // or input element as the loop-carried accumulator's type.
        match right {
            Some(false) => vec![RType::unknown(), input.clone()],
            Some(true) => vec![input.clone(), RType::unknown()],
            None => unknown(),
        }
    }

    /// Walk the callback body of a higher-order function call for
    /// diagnostics (RY010 unbound variables, RY040 type errors, etc.).
    /// Called from pass 3 (`infer_call`) before the type-computation
    /// path, which is pure. This ensures that errors inside the
    /// callback body are surfaced even though the type computation
    /// itself doesn't emit diagnostics.
    ///
    /// For each callback (inline anonymous function literal), we build
    /// a scope with the callback's params bound to the element types
    /// the higher-order function will pass, then walk the body's
    /// statements via `walk_body_returns` (which emits diagnostics) and
    /// return `Some` of the literal's return type. Named callbacks
    /// (user-fn, typeshed) don't need this: their bodies are walked
    /// during the user-fn fixpoint or are built-in.
    fn walk_callback_for_diagnostics(
        &mut self,
        name: &str,
        signature: &FunctionSig,
        base_list_apply: bool,
        args: &[Arg],
        arg_types: &[RType],
        scope: &mut Scope,
    ) -> Option<Option<RType>> {
        let spec = signature.higher_order.as_ref()?;
        if matches!(spec.result.kind, HigherOrderResultKind::CallbackIdentity) {
            return None;
        }
        let argument_match = match_params(&signature.params, args);
        let inputs = if spec.callback_args == [CallbackArg::AccumulatorAndElement] {
            Self::fold_callback_inputs(signature, args, arg_types, &argument_match)
        } else {
            self.higher_order_input_types(spec, arg_types, &argument_match, base_list_apply)
        };
        if inputs.is_empty()
            || inputs.iter().any(|ty| {
                matches!(ty.length, Length::Zero | Length::Known(0)) || ty.mode == Mode::Function
            })
        {
            return None;
        }
        let elem_types = inputs.iter().map(RType::element).collect::<Vec<_>>();
        let cb = &argument_bound_to_formal(args, &argument_match, spec.callback_position)?.value;
        // Look through a `purrr::in_parallel(.f)` wrapper so the inner
        // function's body is walked (in_parallel is type-transparent).
        let cb = self.unwrap_callback_identity(cb, scope);
        let formula_body = self
            .is_purrr_callback_call(name)
            .then(|| self.purrr_formula_rhs(cb, scope))
            .flatten()
            .map(|rhs| vec![Stmt::Expr(rhs.clone())]);
        let mut pushed_symbol_frame = false;
        let mut prev_discarding_for_cb: Option<bool> = None;
        let (body, mut fn_scope) = if let Expr::Function { params, body, span } = cb {
            let mut fn_scope = scope.function_execution_scope();
            for (i, p) in params.iter().enumerate() {
                let t = elem_types.get(i).cloned().unwrap_or(RType::unknown());
                fn_scope.insert(p.name.clone(), t);
            }
            if self.capturing_symbols() {
                if self.symbol_mark_fn_walked(*span) {
                    self.symbol_push_frame();
                    pushed_symbol_frame = true;
                    for p in params {
                        self.record_symbol_param(&p.name, p.span);
                    }
                } else {
                    // Already walked for symbol capture (e.g. during argument
                    // evaluation): suppress duplicate symbol recording here.
                    prev_discarding_for_cb = Some(std::mem::replace(&mut self.discarding, true));
                }
            }
            self.push_enclosing_formals(params, body, *span);
            if let Some(frame) = self.enclosing_formals.last_mut() {
                frame.body_writes = crate::collect::frame_writes(params, body);
                frame.eager_callback = true;
            }
            (body.as_slice(), fn_scope)
        } else if let Some(body) = &formula_body {
            let purrr_types = inputs
                .iter()
                .map(purrr::purrr_callback_element_type)
                .collect::<Vec<_>>();
            // `purrr_formula_scope` already enters the execution frame.
            let fn_scope = self.purrr_formula_scope(
                scope,
                &purrr_types,
                spec,
                args,
                arg_types,
                &argument_match,
            );
            if self.capturing_symbols() {
                self.symbol_push_frame();
                pushed_symbol_frame = true;
                for name in ["...", ".x", ".y", "."] {
                    self.symbol_mark_shadowed(name);
                }
            }
            let formula_span = span_of(cb);
            self.enclosing_formals.push(EnclosingFormals {
                names: [".x", ".y", "."].into_iter().map(str::to_string).collect(),
                has_dots: true,
                literal_defaults_only: true,
                possible_default_writes: crate::collect::WriteSet::default(),
                function_span: formula_span,
                authored_defaults: FxMap::default(),
                body_writes: crate::collect::frame_writes(&[], body),
                untracked_writes: crate::collect::untracked_frame_writes(&[], body),
                has_installer_write: self.frame_has_installer_write(&[], body),
                eager_callback: true,
            });
            (body.as_slice(), fn_scope)
        } else {
            return None;
        };
        let mut returns = Vec::new();
        let saved_executed_attachments = self.executed_attachments.clone();
        let saved_selective_bindings = self.selective_attached_bindings.clone();
        // Extend the enclosing `deferred_captures` set (like `infer_block_expr`)
        // without copying outer names into `fn_scope`: a direct read of a
        // later-bound enclosing name in this eager callback is still unbound,
        // while a nested closure returned from the callback may capture it.
        let enclosing_deferred = self.deferred_captures.last();
        let assigned = assigned_names_in_body(body);
        let extends_deferred = assigned
            .iter()
            .any(|name| !enclosing_deferred.is_some_and(|captures| captures.contains(name)));
        if extends_deferred {
            let mut captures = enclosing_deferred.cloned().unwrap_or_default();
            captures.extend(assigned);
            self.deferred_captures.push(captures);
        }
        let frame_tainted = self
            .enclosing_formals
            .last()
            .is_some_and(|frame| frame.has_installer_write);
        if frame_tainted {
            self.installer_tainted_frames += 1;
        }
        self.walk_body_returns(body, &mut fn_scope, &mut returns, 0);
        if frame_tainted {
            self.installer_tainted_frames -= 1;
        }
        if extends_deferred {
            self.deferred_captures.pop();
        }
        self.enclosing_formals.pop();
        if let Some(prev) = prev_discarding_for_cb {
            self.discarding = prev;
        }
        if pushed_symbol_frame {
            self.symbol_pop_frame();
        }
        self.executed_attachments = saved_executed_attachments;
        self.selective_attached_bindings = saved_selective_bindings;
        Some(known_join(returns))
    }

    /// Try S3 dispatch for a known generic. Returns `Some(rt)` if a
    /// method was found or a diagnostic was emitted (the caller should
    /// use the returned type directly). Returns `None` only when the
    /// caller should fall through to other resolution paths. The
    /// method-source ladder is shared with operator dispatch
    /// (`infer/binop.rs`); the miss tail is not.
    ///
    /// Design note: we deliberately return `Option<RType>` rather than
    /// `RType` because the caller (`infer_call`) may still want to
    /// consult the user-fn table or the typeshed for non-S3 forms (e.g.
    /// when the first arg is opaque).
    pub(crate) fn try_s3_dispatch(
        &mut self,
        generic: &str,
        arg_types: &[RType],
        span: Span,
    ) -> Option<RType> {
        let first = arg_types.first().cloned()?;
        let cv = first.class;
        if !cv.has_known_class() {
            // No known class (either empty or unknown): nothing for S3
            // dispatch to do. The caller will try user-fn/typeshed
            // resolution against the bare name.
            if cv.is_unknown() && self.capturing_uses() {
                self.record_s3_candidates(span, &s3_dispatch_generics(generic));
            }
            return None;
        }
        let generics = s3_dispatch_generics(generic);
        // R tries each class in order. For every class, the specific generic
        // wins over its group generic (e.g. `abs.foo` before `Math.foo`).
        for class in cv.names.iter().take(cv.len as usize).flatten() {
            if &**class == "default" {
                continue;
            }
            for candidate in &generics {
                match self.s3_lookup_method(candidate, class) {
                    Some(S3MethodSource::Registered) => return Some(RType::unknown()),
                    Some(S3MethodSource::Project(slot)) => {
                        self.record_s3_slot(span, candidate, class, slot, &cv);
                        let result = self.s3_specific_or_group_return(*candidate == generic, slot);
                        return Some(dispatch_result(cv.guarded, result));
                    }
                    Some(S3MethodSource::Stub(sig)) => {
                        let result = self.apply_sig(&sig, arg_types, &[]);
                        if self.capturing_uses() {
                            self.record_call_origin(span, crate::use_facts::TypeOrigin::Stub);
                        }
                        return Some(dispatch_result(cv.guarded, result));
                    }
                    None => {}
                }
            }
        }
        self.s3_dispatch_miss(generic, &generics, &cv, span)
    }

    /// One `(generic, class)` rung of the method-source ladder:
    /// external registrations, the project fn table, the base typeshed,
    /// then package typesheds. Shared with the operator dispatch in
    /// `infer/binop.rs` so the two paths cannot disagree about which
    /// methods exist.
    pub(crate) fn s3_lookup_method(&self, generic: &str, class: &str) -> Option<S3MethodSource> {
        let key = (generic.to_string(), class.to_string());
        if self.external_s3_methods.contains(&key) {
            return Some(S3MethodSource::Registered);
        }
        if let Some(slot) = self.fn_table.s3_methods.get(&key) {
            return Some(S3MethodSource::Project(*slot));
        }
        if self.is_user_generic(generic) {
            let method = format!("{generic}.{class}");
            if let Some(function) = self.fn_table.functions.live_named(&method) {
                return Some(S3MethodSource::Project(function.return_slot));
            }
            if self.fn_table.known_vars.contains(&method) {
                return Some(S3MethodSource::Registered);
            }
        }
        if self.typeshed_is_embedded_base() {
            if let Ok(base) = ry_typeshed::load_base_cached()
                && let Some(sig) = base.s3_methods.get(&key)
            {
                return Some(S3MethodSource::Stub(crate::resolve::StubSig::Static(sig)));
            }
        } else if let Some(sig) = self.typeshed.s3_methods.get(&key) {
            return Some(S3MethodSource::Stub(crate::resolve::StubSig::Owned(
                Box::new(sig.clone()),
            )));
        }
        let lookup_pkg = |pkg: &str| -> Option<S3MethodSource> {
            if let Some(user_stub) = self.user_stubs.get(pkg) {
                user_stub.s3_methods.get(&key).map(|sig| {
                    S3MethodSource::Stub(crate::resolve::StubSig::Owned(Box::new(sig.clone())))
                })
            } else {
                ry_typeshed::load_package(pkg)
                    .and_then(|t| t.s3_methods.get(&key))
                    .map(|sig| S3MethodSource::Stub(crate::resolve::StubSig::Static(sig)))
            }
        };
        for pkg in &self.bare_search_path {
            let pkg = pkg.as_str();
            if !self.attachment_pending(pkg)
                && self.package_may_declare_s3(pkg)
                && let Some(found) = lookup_pkg(pkg)
            {
                return Some(found);
            }
        }
        let is_prioritized =
            |pkg: &str| self.bare_loaded.contains(pkg) && !self.attachment_pending(pkg);
        self.find_in_available_packages(ry_typeshed::packages_with_s3_methods(), |pkg| {
            if is_prioritized(pkg) || !self.package_may_declare_s3(pkg) {
                return None;
            }
            lookup_pkg(pkg)
        })
    }

    /// A project method's return: a specific method (`abs.foo` called
    /// as `abs`) has an inferable return; a group method (`Math.foo`)
    /// only promises that the operation is supported, not its shape.
    pub(crate) fn s3_specific_or_group_return(&self, specific: bool, slot: usize) -> RType {
        if specific {
            self.read_return_slot(slot)
        } else {
            RType::unknown()
        }
    }

    /// The call path's post-walk miss tail; operators never reach it,
    /// because a primitive operator is its own fallback in R (issue
    /// #165): a miss there is silent and modeled by the caller's
    /// storage-mode rules. Here, a `<generic>.default` method is a real
    /// dispatch target, so a miss with one stays silent. Otherwise we
    /// report RY050 only for generics with a project-defined method:
    /// an un-stubbed dependency may own a foreign class, while a local
    /// method proves this project owns the dispatch surface.
    fn s3_dispatch_miss(
        &mut self,
        generic: &str,
        generics: &[&str],
        cv: &ClassVector,
        span: Span,
    ) -> Option<RType> {
        let default = generics.iter().find_map(|candidate| {
            self.s3_lookup_method(candidate, "default")
                .map(|source| (*candidate, source))
        });
        if let Some((candidate, source)) = default {
            // R's group dispatch for a Math/Summary member has no `default`
            // fallback: a miss runs the internal primitive.
            if let S3MethodSource::Project(slot) = source
                && s3_group_generic(generic).is_none()
            {
                self.record_s3_slot(span, candidate, "default", slot, cv);
            }
            return Some(RType::unknown());
        }
        let has_known_s3_method =
            self.fn_table.s3_methods.keys().any(|(known_generic, _)| {
                generics.iter().any(|candidate| known_generic == candidate)
            }) || self.has_user_generic_method(generic);
        if !has_known_s3_method {
            return None;
        }
        // Math/Summary members have built-in fallbacks. An unrelated local
        // group method cannot make a class-specific method mandatory. Keep
        // the result opaque: the local inventory cannot rule out registered
        // methods, and their return types need not match the primitive.
        // A guarded or truncated class vector is partial: a method for an
        // unlisted class may still be selected.
        if s3_group_generic(generic).is_some()
            || cv.guarded
            || usize::from(cv.len) >= cv.names.len()
        {
            return Some(RType::unknown());
        }
        // The generic has no dispatch target for this class. Emit RY050
        // and return opaque so callers don't trip further diagnostics on
        // the result.
        let classes = cv
            .names
            .iter()
            .take(cv.len as usize)
            .flatten()
            .map(|class| class.as_ref())
            .collect::<Vec<_>>()
            .join(", ");
        self.emit(
            Severity::Warning,
            span,
            "RY050",
            format!(
                "S3 generic `{}` called on value with classes [{}] but no matching method is defined",
                generic, classes,
            ),
        );
        Some(RType::unknown())
    }
}

/// One method-source hit in the S3 dispatch ladder shared by call and
/// operator dispatch.
pub(crate) enum S3MethodSource {
    /// Registered through package metadata, or a project method bound to a
    /// non-literal value: not analyzable, so dispatch can only conclude
    /// opaque.
    Registered,
    /// A project-defined method (`generic.class <- function(...)`) and
    /// its refined return slot.
    Project(usize),
    /// A stub signature from the base typeshed or a package typeshed.
    Stub(crate::resolve::StubSig),
}

/// The generics dispatch tries for `generic`: itself, then its group.
pub(crate) fn s3_dispatch_generics(generic: &str) -> Vec<&str> {
    std::iter::once(generic)
        .chain(s3_group_generic(generic))
        .collect()
}

/// S3 group generics used by ordinary function calls. Operator expressions
/// are handled in `infer/binop.rs`; these names cover calls such as
/// `abs(x)` and `sum(x)` dispatching to `Math.foo` / `Summary.foo`.
///
/// The member sets live in the semantic registry
/// ([`crate::semantic_lists::S3_MATH_GENERICS`] and
/// [`crate::semantic_lists::S3_SUMMARY_GENERICS`]), where the coherence
/// tests pin each member to the embedded base typeshed.
pub(crate) fn s3_group_generic(generic: &str) -> Option<&'static str> {
    if crate::semantic_lists::S3_MATH_GENERICS.contains(&generic) {
        Some("Math")
    } else if crate::semantic_lists::S3_SUMMARY_GENERICS.contains(&generic) {
        Some("Summary")
    } else {
        None
    }
}

/// Whether an ordinary function call can dispatch through an S3 generic. The
/// classification combines the base stub's `s3_generics`, the registered
/// Math/Summary group members, and the standalone `mean` generic. Callers may
/// add rule-specific fallbacks at their callsite, such as RY105's `length`
/// exception. `mean.<class>` dispatches, while `Summary.<class>` does not;
/// once r-typeshed registers `mean` in `s3_generics` (issue #41), this
/// fallback can be removed.
pub(crate) fn is_dispatch_capable_generic(
    globals: &ry_typeshed::Globals,
    function_name: &str,
) -> bool {
    globals
        .s3_generics
        .iter()
        .any(|generic| generic == function_name)
        || s3_group_generic(function_name).is_some()
        || function_name == "mean"
}

fn higher_order_mode(mode: Option<&str>) -> Mode {
    match mode.and_then(JsonMode::parse) {
        Some(JsonMode::Logical) => Mode::Logical,
        Some(JsonMode::Integer) => Mode::Integer,
        Some(JsonMode::Double) => Mode::Double,
        Some(JsonMode::Character) => Mode::Character,
        _ => Mode::Opaque,
    }
}
