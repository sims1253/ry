use super::*;

/// Single shared recursion cutoff for interprocedural force propagation.
/// The depth-0 -> depth-1 result reuse in `user_fn_force_summary` relies on
/// every cutoff check using this one definition.
const MAX_FORCE_PROPAGATION_DEPTH: usize = 4;
use crate::infer::callee::BaseEnvProof;

impl Checker {
    /// Infer an actual bound to a user formal that quotes or defuses it.
    /// `forced_by_default` marks a call that forces a defused formal
    /// through an omitted sibling's default (see [`omits_forcing_default`]).
    /// `None` leaves an ordinarily evaluated actual to the caller.
    pub(crate) fn infer_user_param_arg(
        &mut self,
        parameter: &UserParam,
        forced_by_default: bool,
        value: &Expr,
        scope: &Scope,
    ) -> Option<RType> {
        if parameter.quoting {
            // User functions that capture an argument with substitute(),
            // bquote(), or match.call()-style reflection receive the
            // expression unevaluated. Infer it without diagnostics so nested
            // operations and names cannot be mistaken for runtime R code.
            let mut quoted = scope.independent_execution_scope();
            self.infer_discarding(value, &mut quoted);
            return Some(RType::unknown());
        }
        if parameter.defused && !forced_by_default {
            let mut local = self.dplyr_data_mask_scope(scope, &RType::unknown());
            return Some(self.infer_with_injection(value, &mut local, Some(InjectionMode::Full)));
        }
        None
    }

    pub(crate) fn is_forwarded_dots(&self, argument: &Arg) -> bool {
        let Expr::Ident { name, span } = &argument.value else {
            return false;
        };
        // Lowering removes parentheses. Only the original direct symbol is
        // expanded by R; `f((...))` passes an ordinary expression instead.
        ry_core::parser::decode_r_quoted_name(name)
            .as_deref()
            .unwrap_or(name.as_str())
            == "..."
            && argument.span.end == span.end
            && self.source.get(span.start..span.end) == Some(name.as_str())
    }

    /// Non-firing policy for schema calls:
    /// - RY090 stays silent for `...`, successful exact/partial matches, and
    ///   legacy inference-only signatures without completeness metadata.
    /// - RY091 stays silent for every non-required or successfully bound
    ///   parameter.
    /// - RY092 stays silent without a declared type, for opaque/unknown
    ///   actuals, whenever a union has any compatible overlap, and for R's
    ///   logical/integer/double coercion family.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_typeshed_call_arguments(
        &mut self,
        function_name: &str,
        qualified: bool,
        signature: &FunctionSig,
        args: &[Arg],
        arg_types: &[RType],
        arg_origins: &[Option<crate::value_origin::ValueOrigin>],
        call_span: Span,
    ) {
        let mut bindings = match_params(&signature.params, args);
        // `...` accepts every otherwise-unmatched actual argument. Without
        // it, report only named arguments; excess positionals are outside
        // this rule's deliberately narrow scope.
        let mut supports_unknown_argument_check = signature.complete_params.unwrap_or_else(|| {
            signature
                .params
                .iter()
                .any(|param| param.required || param.default.is_some() || param.type_.is_some())
        });
        // An unqualified call whose generic has in-scope S3 methods may
        // dispatch to a method with extra formals or `...` instead of a
        // narrower same-named base stub (e.g., `intersect.tbl_lazy`, #346).
        if !qualified
            && supports_unknown_argument_check
            && bindings.dots.is_none()
            && !bindings.unmatched_named.is_empty()
        {
            match self.s3_method_arity_support(function_name) {
                crate::resolve::S3MethodAritySupport::None => {}
                crate::resolve::S3MethodAritySupport::Open => {
                    supports_unknown_argument_check = false;
                }
                crate::resolve::S3MethodAritySupport::Methods(method_formals) => {
                    let method_matches: Vec<ArgumentMatch> = method_formals
                        .iter()
                        .map(|formals| {
                            let names: Vec<&str> = formals.iter().map(String::as_str).collect();
                            match_arguments(&names, args)
                        })
                        .collect();
                    bindings.unmatched_named.retain(|&arg_index| {
                        !method_matches
                            .iter()
                            .any(|matched| matched.param_for_arg[arg_index].is_some())
                    });
                }
            }
        }
        self.check_call_arity(
            function_name,
            &signature.params,
            None,
            args,
            &bindings,
            supports_unknown_argument_check,
            call_span,
        );

        // A stub degraded for version drift (#811) or trust threshold (#994)
        // checks no parameter type. Check whether a parameter type claim exists
        // first so entries without parameter types do not spuriously record
        // degraded use.
        for (argument_index, parameter_index) in bindings.param_for_arg.iter().enumerate() {
            let Some(parameter_index) = *parameter_index else {
                continue;
            };
            let parameter = &signature.params[parameter_index];
            let Some(expected_json) = parameter.type_.as_ref() else {
                continue;
            };
            if signature.are_params_degraded() {
                continue;
            }
            let expected = json_rtype_to_rtype(expected_json);
            let Some(actual) = arg_types.get(argument_index) else {
                continue;
            };
            if generic_argument_may_dispatch(&self.typeshed.globals, function_name, actual) {
                continue;
            }
            if types_provably_incompatible(actual, &expected) {
                let mut related = Vec::new();
                if let Some(Some(origin)) = arg_origins.get(argument_index) {
                    origin.push_related(&mut related);
                }
                self.emit_related(
                    Severity::Error,
                    args[argument_index].span,
                    "RY092",
                    format!(
                        "argument `{}` to `{function_name}` is `{}`, expected {}",
                        parameter.name,
                        actual.mode,
                        expected_type_label(&expected)
                    ),
                    related,
                );
            } else if let Some((actual_label, allowed_label)) =
                enum_argument_provably_invalid(actual, &expected)
            {
                let mut related = Vec::new();
                if let Some(Some(origin)) = arg_origins.get(argument_index) {
                    origin.push_related(&mut related);
                }
                self.emit_related(
                    Severity::Error,
                    args[argument_index].span,
                    "RY092",
                    format!(
                        "argument `{}` to `{function_name}` is {actual_label}, which is not one of the allowed values ({allowed_label})",
                        parameter.name,
                    ),
                    related,
                );
            }
            // RY110: a stub-declared parameter type is also the
            // downstream mode demand a vacuous-all guard needs.
            self.check_vacuous_guard_demand(function_name, &expected, &args[argument_index]);
        }
    }

    /// RY111: a call argument passes the reserved-word literal `TRUE` or
    /// `FALSE` for a formal an enclosing function also exposes under the
    /// identical name -- silently hardcoding instead of forwarding the
    /// caller's value. The founding fixture is haven @ f067fb2,
    /// `R/labelled.R:111`: `median.haven_labelled <- function(x,
    /// na.rm = TRUE, ...) { ... median(vec_data(x), na.rm = TRUE, ...) }`
    /// -- a caller's explicit `na.rm = FALSE` is silently ignored
    /// (runtime-verified in #361: returns 2.5 where base
    /// `median(c(1:4, NA), na.rm = FALSE)` returns NA).
    ///
    /// Three precision gates keep the rule narrow, all three required by
    /// issue #361, plus the dead-formal gate the tidyverse corpus
    /// forced:
    ///
    /// * *identical name, twice*: the written tag must exactly name a
    ///   formal of an enclosing function (innermost frame outward -- any
    ///   caller-facing binding of that name is dead at this site) AND a
    ///   formal of the callee under the resolution `check_call_arguments`
    ///   itself applies (a collected user signature, else the typeshed
    ///   stub; a lexical callable's formals are unknown and stay silent).
    ///   Partial tags (`na.r = TRUE`) never fire: only the exact spelling
    ///   distinguishes the mechanical mistake from a deliberate
    ///   renaming-and-defaulting idiom, where the enclosing formal has a
    ///   different name and the constant is the documented behavior.
    /// * *dead formal*: the owning function must never read the formal
    ///   anywhere in its body (an `if (p)` guard, a `f(p)` validation, a
    ///   `k = p` forward at another call, `missing(p)`, a read inside a
    ///   `return(...)` value, a sibling formal's default (`force = p`),
    ///   or a capturing closure's read -- [`index_formal_reads`]). Reads
    ///   attribute to the innermost function owning the name, so a nested
    ///   closure redeclaring it does not discharge the outer formal (a
    ///   `for` loop's identically-named variable shadows it for its body
    ///   subtree the same way), and a plain assignment target is a
    ///   *write* of the promise, not a read of the caller's value. A read
    ///   demonstrates the author handles the caller's value, so
    ///   per-site constants are chosen child semantics; without one, the
    ///   formal exists only in the signature, and the constant silently
    ///   replaces the caller's entire control over it -- haven's exact
    ///   shape. An argument-reflection call (`match.call()`, `sys.call()`,
    ///   `environment()`, `mget()` -- `semantic_lists::ARGUMENT_REFLECTION`)
    ///   may forward every formal without naming it, so it counts as a
    ///   read of all. `parent.frame()` reaches the caller, not the
    ///   arguments, and does not count (shiny's `observeEvent` pins
    ///   `autoDestroy = TRUE` beside `parent.frame()` defaults).
    /// * *literal value*: `TRUE`/`FALSE` are reserved words, so the
    ///   constant cannot be a rebinding (`T`/`F` are ordinary identifiers
    ///   and stay silent). `NA` is excluded -- a typed hole, not a
    ///   hardcoded policy. `NULL` and single strings are literals too, but
    ///   a lone pin of one is often deliberate (a method supporting one
    ///   value keeps the generic's formal), so they fire only when the
    ///   same call pins two or more dead formals: a copied signature that
    ///   was never forwarded, as in insight 1.7.0's `get_predicted.gamlss`
    ///   dropping `data`, `predict` and `ci` (#974). Numeric constants stay
    ///   silent. Forwarding the formal (`na.rm = na.rm`) and every other
    ///   non-literal expression stay silent by the same gate.
    /// * *known callee formal*: without a resolvable signature the literal
    ///   may land in `...` and travel anywhere, so the destination -- and
    ///   with it the claim -- is unknown; RY090's dots humility applies.
    ///
    /// The check is O(args) over a cheap syntactic filter (named `TRUE`/
    /// `FALSE` actuals inside a function body) and only then consults the
    /// callee's formal list, so the `scaling_project_size` perf budget is
    /// untouched.
    pub(crate) fn check_constant_shadowed_arguments(
        &mut self,
        function_name: &str,
        callee: ResolvedCallee<'_>,
        args: &[Arg],
    ) {
        if self.discarding || self.enclosing_formals.is_empty() {
            return;
        }
        // Gate 1 (cheap, syntactic): a named TRUE/FALSE, NULL or string actual whose tag
        // names an enclosing formal, and -- the dead-formal half -- whose
        // owning function never reads that formal anywhere in its body.
        // `...` binds no name a call site could resolve to, and backticked
        // spellings normalize like RY090's. A body that reads the formal
        // (an `if (p)` guard, a `f(p)` validation, a `k = p` forward,
        // `missing(p)`) demonstrably handles the caller's value, so a
        // per-site constant there is chosen child semantics, not the
        // shadowing mistake: the corpus's deliberate idioms (dbplyr's
        // sql_render methods forwarding `subquery` at their own wrapper,
        // stringr's `if (ignore_case)` early return before a fixed
        // `regex(...)`, tibble's `quiet = quiet` at the user-facing
        // call) all read the formal and stay quiet. haven's founding
        // fixture reads `na.rm` nowhere: the formal exists only in the
        // signature, which is exactly the dead binding the constant
        // then silently replaces.
        let owning_frame = |tag: &str| {
            self.enclosing_formals
                .iter()
                .rev()
                .find(|frame| {
                    frame
                        .names
                        .iter()
                        .any(|formal| semantic_argument_name(formal) == tag)
                })
                .filter(|frame| {
                    !self
                        .formal_reads
                        .get(&frame.function_span)
                        .is_some_and(|reads| reads.contains(tag))
                })
        };
        let candidates: Vec<(&str, PinnedConstant, Span, Span)> = args
            .iter()
            .filter_map(|argument| {
                let tag = argument.name.as_deref()?;
                if tag.is_empty() || tag == "..." {
                    return None;
                }
                let owner_span = owning_frame(tag)?.function_span;
                match &argument.value {
                    Expr::Logical(value, span) => {
                        Some((tag, PinnedConstant::Logical(*value), *span, owner_span))
                    }
                    Expr::Null(span) => Some((tag, PinnedConstant::Null, *span, owner_span)),
                    Expr::String(value, span) => Some((
                        tag,
                        PinnedConstant::String(value.as_str()),
                        *span,
                        owner_span,
                    )),
                    _ => None,
                }
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        // Gate 2: the callee must actually have that formal, under the
        // call-head selection, captured before its arguments ran.
        let callee_formals: Option<Vec<&str>> = match callee {
            ResolvedCallee::User(user_function) => Some(
                user_function
                    .params
                    .iter()
                    .map(|parameter| parameter.name.as_str())
                    .collect(),
            ),
            ResolvedCallee::Stub(signature) => Some(
                signature
                    .params
                    .iter()
                    .map(|parameter| parameter.name.as_str())
                    .collect(),
            ),
            ResolvedCallee::Unknown => None,
        };
        let Some(callee_formals) = callee_formals else {
            return;
        };
        // Exact-name binding only: the tag must equal a callee formal's
        // own name, so a partial match (`na.r` for `na.rm`) -- whose
        // runtime effect is R's matching rules, not the shadowing
        // mistake -- stays silent.
        let pinned: Vec<_> = candidates
            .into_iter()
            .filter(|(tag, ..)| {
                callee_formals
                    .iter()
                    .any(|formal| semantic_argument_name(formal) == *tag)
            })
            .collect();
        // A lone `NULL` or string pin is often a deliberate one: a method
        // that supports a single value keeps the generic's formal for
        // compatibility (`get_data.phylolm(source = "frame")`). Two or more
        // dead formals of the *same* enclosing function pinned in one call
        // is a copied signature that was never forwarded, as in insight's
        // `get_predicted.gamlss` (#974, #1014). Count distinct formals per
        // owning frame: a repeated tag (`ci = NULL, ci = NULL`, which R
        // rejects) pins one formal, and unrelated formals from distinct
        // nested functions do not combine into a copied signature.
        let mut distinct_per_owner: FxMap<Span, FxSet<&str>> = FxMap::default();
        for (tag, _, _, owner_span) in &pinned {
            distinct_per_owner
                .entry(*owner_span)
                .or_default()
                .insert(*tag);
        }
        for (tag, value, span, owner_span) in pinned {
            let copied_signature = distinct_per_owner
                .get(&owner_span)
                .is_some_and(|tags| tags.len() >= 2);
            let constant = match value {
                PinnedConstant::Logical(true) => "TRUE".to_owned(),
                PinnedConstant::Logical(false) => "FALSE".to_owned(),
                PinnedConstant::Null if copied_signature => "NULL".to_owned(),
                // Quote the source spelling: the parsed value may hold
                // decoded escapes or, for an invalid byte, raw source.
                PinnedConstant::String(text) if copied_signature => self
                    .source_text(span)
                    .map_or_else(|| format!("{text:?}"), str::to_owned),
                PinnedConstant::Null | PinnedConstant::String(_) => continue,
            };
            self.emit(
                Severity::Warning,
                span,
                "RY111",
                format!(
                    "argument `{tag} = {constant}` to `{function_name}` is a constant shadowing \
                     the identically-named formal of an enclosing function, so the caller's \
                     `{tag}` value is silently ignored; forward it as `{tag} = {tag}` instead"
                ),
            );
        }
    }

    pub(crate) fn check_user_call_arguments(
        &mut self,
        function_name: &str,
        function: &UserFn,
        origin: Option<&UserFn>,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
    ) {
        let names: Vec<&str> = function
            .params
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect();
        let bindings = match_arguments(&names, args);
        let return_masked = self.return_may_be_masked_for(function.source_package.as_deref());
        let single_definition =
            origin.is_some() || self.fn_table.functions.has_single_definition(function_name);
        let lexical_local = !self.enclosing_formals.is_empty()
            && origin.is_some()
            && scope.get(function_name).is_some()
            && function.source_path == self.path;
        let forwards_dots = args.iter().any(|argument| self.is_forwarded_dots(argument));
        let params: Vec<ReturnMaskedFormal<'_>> = function
            .params
            .iter()
            .enumerate()
            .map(|(index, parameter)| {
                let base_required = if return_masked {
                    parameter.required_without_return
                        && (origin.is_some()
                            || self
                                .fn_table
                                .functions
                                .param_agrees_without_return(function_name, index))
                } else {
                    parameter.required
                };
                let missing_here = if forwards_dots {
                    args.iter().any(|argument| {
                        argument
                            .name
                            .as_deref()
                            .is_some_and(|name| name == decode_formal_name(&parameter.name))
                            && matches!(argument.value, Expr::Missing(_))
                    })
                } else {
                    !bindings.bound_params[index]
                        || bindings.arg_for_param(index).is_some_and(|arg_index| {
                            matches!(args[arg_index].value, Expr::Missing(_))
                        })
                };
                let required = base_required
                    || (missing_here
                        && single_definition
                        && !parameter.defaulted
                        && parameter.name != "..."
                        && !parameter.quoting
                        && !parameter.defused
                        && !parameter.unforced
                        && !parameter.missing_only
                        && self.user_fn_must_force_formal(
                            function,
                            &parameter.name,
                            return_masked,
                            lexical_local,
                            0,
                            scope,
                            &mut FxSet::default(),
                        ));
                ReturnMaskedFormal {
                    name: &parameter.name,
                    required,
                }
            })
            .collect();
        self.check_call_arity(
            function_name,
            &params,
            origin,
            args,
            &bindings,
            true,
            call_span,
        );
    }

    /// Per-formal 4-bit summary of [`Self::user_fn_must_force_formal`] across
    /// `(depth = 0 | depth = 1) x (return_masked = false | true)` for
    /// caller-visible signature comparison (#1025, #1084).
    pub(crate) fn user_fn_force_summary(&self, function: &UserFn) -> Vec<u8> {
        let scope = Scope::default();
        let default_writes = if function.source_params.iter().any(|p| p.default.is_some()) {
            crate::collect::default_local_writes(&function.source_params)
        } else {
            crate::collect::WriteSet::default()
        };
        let (enclosing_bindings, has_installer) = self.enclosing_frame_bindings(function);
        let bound_names = function.bound_names();
        let needs_return_masked = !function.local_return_masked && bound_names.has_bare_return;
        let use_method_dispatch_param = crate::collect::force_flow::use_method_dispatch_formal(
            &function.source_params,
            &function.body,
            bound_names,
        )
        .and_then(|(index, required_symbol)| {
            (!has_installer
                && !enclosing_bindings.may_write(required_symbol)
                && self.base_symbol_proof(function, required_symbol, false, &scope)
                    == BaseEnvProof::ProvenBase
                && !self.source_file_masks_base_symbol(function, required_symbol))
            .then_some(index)
        });
        function
            .params
            .iter()
            .enumerate()
            .map(|(index, parameter)| {
                if parameter.name == "..."
                    || parameter.quoting
                    || parameter.defused
                    || parameter.unforced
                    || parameter.missing_only
                    || default_writes.may_write(semantic_argument_name(&parameter.name))
                {
                    return 0u8;
                }
                let mut visited = FxSet::default();
                let max_depth_false = std::cell::Cell::new(0usize);
                let d0_false = self.user_fn_must_force_formal_with_ctx(
                    function,
                    &parameter.name,
                    false,
                    false,
                    0,
                    &scope,
                    &enclosing_bindings,
                    has_installer,
                    &mut visited,
                    Some(&max_depth_false),
                );
                let (d0_true, max_depth_true) = if needs_return_masked {
                    visited.clear();
                    let max_depth = std::cell::Cell::new(0usize);
                    let res = self.user_fn_must_force_formal_with_ctx(
                        function,
                        &parameter.name,
                        true,
                        false,
                        0,
                        &scope,
                        &enclosing_bindings,
                        has_installer,
                        &mut visited,
                        Some(&max_depth),
                    );
                    (res, max_depth.get())
                } else {
                    (d0_false, max_depth_false.get())
                };
                let (d1_false, d1_true) = if use_method_dispatch_param == Some(index) {
                    (true, true)
                } else {
                    let d1_f = if max_depth_false.get() < MAX_FORCE_PROPAGATION_DEPTH {
                        d0_false
                    } else {
                        visited.clear();
                        self.user_fn_must_force_formal_with_ctx(
                            function,
                            &parameter.name,
                            false,
                            false,
                            1,
                            &scope,
                            &enclosing_bindings,
                            has_installer,
                            &mut visited,
                            None,
                        )
                    };
                    let d1_t = if !needs_return_masked {
                        d1_f
                    } else if max_depth_true < MAX_FORCE_PROPAGATION_DEPTH {
                        d0_true
                    } else {
                        visited.clear();
                        self.user_fn_must_force_formal_with_ctx(
                            function,
                            &parameter.name,
                            true,
                            false,
                            1,
                            &scope,
                            &enclosing_bindings,
                            has_installer,
                            &mut visited,
                            None,
                        )
                    };
                    (d1_f, d1_t)
                };
                (u8::from(d0_false))
                    | (u8::from(d0_true) << 1)
                    | (u8::from(d1_false) << 2)
                    | (u8::from(d1_true) << 3)
            })
            .collect()
    }

    /// Interprocedural force propagation (#360): whether calling `function`
    /// with a missing promise for `formal_name` must force it through a proven
    /// unmasked strict base/typeshed call (`ForceSpec::SoleArgument` or strict
    /// sole-`x` base builtin), an S3 `UseMethod()` dispatch, or a bounded
    /// transitive chain of unambiguous project wrapper functions.
    #[allow(clippy::too_many_arguments)]
    fn user_fn_must_force_formal(
        &self,
        function: &UserFn,
        formal_name: &str,
        return_masked: bool,
        lexical_local: bool,
        depth: usize,
        scope: &Scope,
        visited: &mut FxSet<(*const Stmt, String)>,
    ) -> bool {
        if depth > MAX_FORCE_PROPAGATION_DEPTH {
            return false;
        }
        if function.source_params.iter().any(|p| p.default.is_some())
            && crate::collect::default_local_writes(&function.source_params)
                .may_write(semantic_argument_name(formal_name))
        {
            return false;
        }
        let (enclosing_bindings, has_installer) = self.enclosing_frame_bindings(function);
        self.user_fn_must_force_formal_with_ctx(
            function,
            formal_name,
            return_masked,
            lexical_local,
            depth,
            scope,
            &enclosing_bindings,
            has_installer,
            visited,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn user_fn_must_force_formal_with_ctx(
        &self,
        function: &UserFn,
        formal_name: &str,
        return_masked: bool,
        lexical_local: bool,
        depth: usize,
        scope: &Scope,
        enclosing_bindings: &crate::collect::WriteSet,
        has_installer: bool,
        visited: &mut FxSet<(*const Stmt, String)>,
        max_depth_seen: Option<&std::cell::Cell<usize>>,
    ) -> bool {
        if let Some(tracker) = max_depth_seen {
            tracker.set(tracker.get().max(depth));
        }
        if depth > MAX_FORCE_PROPAGATION_DEPTH {
            return false;
        }
        let visit_key = (
            std::sync::Arc::as_ptr(&function.body).cast::<Stmt>(),
            semantic_argument_name(formal_name).to_string(),
        );
        if !visited.insert(visit_key.clone()) {
            return false;
        }
        let effective_return_masked = return_masked || function.local_return_masked;
        // Inside a callee called with a promise (depth > 0), `UseMethod("g")`
        // forces the first formal's promise to determine its dispatch class
        // even when `g.default` or `g.NULL` exists. At depth 0 (a direct call
        // with the first formal omitted), R dispatches on class `"NULL"`
        // instead of raising a missing-argument error.
        if depth > 0
            && let Some((index, required_symbol)) =
                crate::collect::force_flow::use_method_dispatch_formal(
                    &function.source_params,
                    &function.body,
                    function.bound_names(),
                )
            && function.params.get(index).is_some_and(|param| {
                semantic_argument_name(&param.name) == semantic_argument_name(formal_name)
            })
            && !has_installer
            && !enclosing_bindings.may_write(required_symbol)
            && !(lexical_local && scope.get(required_symbol).is_some())
            && self.base_symbol_proof(function, required_symbol, lexical_local, scope)
                == BaseEnvProof::ProvenBase
            && !self.source_file_masks_base_symbol(function, required_symbol)
        {
            visited.remove(&visit_key);
            return true;
        }
        let visited_cell = std::cell::RefCell::new(visited);
        let call_forces = |func: &Expr, call_args: &[Arg], wanted: &str| -> bool {
            self.call_expr_must_force_formal(
                function,
                func,
                call_args,
                wanted,
                effective_return_masked,
                lexical_local,
                depth,
                scope,
                enclosing_bindings,
                has_installer,
                &visited_cell,
                max_depth_seen,
            )
        };
        let result = crate::collect::force_flow::block_must_force_with_calls(
            &function.body,
            formal_name,
            true,
            effective_return_masked,
            &call_forces,
        );
        visited_cell.into_inner().remove(&visit_key);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn call_expr_must_force_formal(
        &self,
        caller: &UserFn,
        func: &Expr,
        call_args: &[Arg],
        wanted: &str,
        return_masked: bool,
        lexical_local: bool,
        depth: usize,
        scope: &Scope,
        enclosing_bindings: &crate::collect::WriteSet,
        has_installer: bool,
        visited: &std::cell::RefCell<&mut FxSet<(*const Stmt, String)>>,
        max_depth_seen: Option<&std::cell::Cell<usize>>,
    ) -> bool {
        let Expr::Ident {
            name: raw_callee, ..
        } = func
        else {
            return false;
        };
        if call_args.is_empty()
            || call_args
                .iter()
                .all(|argument| expr_cannot_force(&argument.value, wanted))
        {
            return false;
        }
        let nested_call_forces = |inner_func: &Expr, inner_args: &[Arg], inner_wanted: &str| {
            self.call_expr_must_force_formal(
                caller,
                inner_func,
                inner_args,
                inner_wanted,
                return_masked,
                lexical_local,
                depth,
                scope,
                enclosing_bindings,
                has_installer,
                visited,
                max_depth_seen,
            )
        };
        let arg_forces = |expr: &Expr| -> bool {
            !expr_cannot_force(expr, wanted)
                && crate::collect::force_flow::expression_must_force_with_calls(
                    expr,
                    wanted,
                    true,
                    return_masked,
                    &nested_call_forces,
                )
        };
        if let Some((pkg_raw, bare_raw)) = crate::semantic_lists::rsplit_double_colon(raw_callee) {
            let op = if crate::semantic_lists::has_triple_colon(raw_callee) {
                ":::"
            } else {
                "::"
            };
            let pkg = pkg_raw.trim_end_matches(':');
            let bare = semantic_argument_name(bare_raw);
            let check_op_unmasked = || {
                !(caller.bound_names().binds(op)
                    || has_installer
                    || enclosing_bindings.may_write(op)
                    || (lexical_local && scope.get(op).is_some())
                    || self.base_symbol_proof(caller, op, lexical_local, scope)
                        != BaseEnvProof::ProvenBase
                    || self.source_file_masks_base_symbol(caller, op))
            };
            if pkg == "base" {
                let arg_expr = if bare == "UseMethod" {
                    use_method_explicit_object_arg(call_args)
                } else {
                    sole_forced_base_arg(&self.typeshed, bare, call_args)
                };
                let Some(arg_expr) = arg_expr else {
                    return false;
                };
                if expr_cannot_force(arg_expr, wanted) || !check_op_unmasked() {
                    return false;
                }
                return arg_forces(arg_expr);
            }
            if caller.source_package.as_deref() == Some(pkg)
                && let Some(callee_fn) = self.fn_table.functions.select_in(
                    Callee::Qualified {
                        package: pkg,
                        member: bare,
                    },
                    Some(pkg),
                )
            {
                if !check_op_unmasked() {
                    return false;
                }
                return self.project_callee_forces_wanted(
                    callee_fn,
                    call_args,
                    depth,
                    scope,
                    visited,
                    max_depth_seen,
                    &arg_forces,
                );
            }
            if let Some(sig) = self
                .package_typeshed(pkg)
                .and_then(|stub| stub.functions.get(bare))
                && let Some(arg_expr) = sole_forced_stub_arg(sig, call_args)
            {
                if expr_cannot_force(arg_expr, wanted) || !check_op_unmasked() {
                    return false;
                }
                return arg_forces(arg_expr);
            }
            return false;
        }

        let bare = semantic_argument_name(raw_callee);
        if bare == "UseMethod" {
            let Some(arg_expr) = use_method_explicit_object_arg(call_args) else {
                return false;
            };
            if expr_cannot_force(arg_expr, wanted)
                || caller.bound_names().binds("UseMethod")
                || has_installer
                || enclosing_bindings.may_write("UseMethod")
                || (lexical_local && scope.get("UseMethod").is_some())
                || self.base_symbol_proof(caller, "UseMethod", lexical_local, scope)
                    != BaseEnvProof::ProvenBase
                || self.source_file_masks_base_symbol(caller, "UseMethod")
            {
                return false;
            }
            return arg_forces(arg_expr);
        }
        if self.fn_table.functions.binds(bare) {
            if caller.bound_names().binds(bare)
                || has_installer
                || enclosing_bindings.may_write(bare)
                || (lexical_local && scope.get(bare).is_some())
                || self.fn_table.may_install_bindings
                || self.fn_table.has_escaped_binding_names
                || self.fn_table.unrecorded_global_literals.contains(bare)
                || !self.fn_table.functions.has_single_definition(bare)
            {
                return false;
            }
            let Some(callee_fn) = self
                .fn_table
                .functions
                .select_in(Callee::Bare(bare), caller.source_package.as_deref())
            else {
                return false;
            };
            if self
                .fn_table
                .was_rebound_after_capture(&callee_fn.source_path, callee_fn.definition_span)
            {
                return false;
            }
            return self.project_callee_forces_wanted(
                callee_fn,
                call_args,
                depth,
                scope,
                visited,
                max_depth_seen,
                &arg_forces,
            );
        }
        let Some(arg_expr) = sole_forced_base_arg(&self.typeshed, bare, call_args) else {
            return false;
        };
        if expr_cannot_force(arg_expr, wanted)
            || caller.bound_names().binds(bare)
            || has_installer
            || enclosing_bindings.may_write(bare)
            || (lexical_local && scope.get(bare).is_some())
            || self.base_symbol_proof(caller, bare, lexical_local, scope)
                != BaseEnvProof::ProvenBase
            || self.source_file_masks_base_symbol(caller, bare)
        {
            return false;
        }
        arg_forces(arg_expr)
    }

    /// Cross-file guard: if `caller` lives in another file whose namespace
    /// imports or bare attachments may mask `symbol`, do not assume `symbol`
    /// resolves to `base`.
    fn source_file_masks_base_symbol(&self, caller: &UserFn, symbol: &str) -> bool {
        if caller.source_path == self.path {
            return false;
        }
        let Some(search_path) = self.file_search_paths.get(&caller.source_path) else {
            return false;
        };
        if search_path
            .imported_from
            .get(symbol)
            .is_some_and(|pkg| pkg != "base")
        {
            return true;
        }
        search_path
            .bare_loaded
            .iter()
            .any(|pkg| match self.package_typeshed(pkg) {
                Some(stub) if !stub.partial => {
                    stub.functions.contains_key(symbol) || stub.datasets.contains_key(symbol)
                }
                _ => true,
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn project_callee_forces_wanted(
        &self,
        callee_fn: &UserFn,
        call_args: &[Arg],
        depth: usize,
        scope: &Scope,
        visited: &std::cell::RefCell<&mut FxSet<(*const Stmt, String)>>,
        max_depth_seen: Option<&std::cell::Cell<usize>>,
        arg_forces: &dyn Fn(&Expr) -> bool,
    ) -> bool {
        if call_args
            .iter()
            .any(|argument| self.is_forwarded_dots(argument))
        {
            return false;
        }
        let names: Vec<&str> = callee_fn
            .params
            .iter()
            .map(|param| param.name.as_str())
            .collect();
        let matched = match_arguments(&names, call_args);
        let callee_return_masked =
            self.return_may_be_masked_for(callee_fn.source_package.as_deref());
        // Lazily compute callee-invariant default writes and enclosing-frame
        // bindings at most once per recursive callee, only if a parameter
        // actually reaches the recursive check below the depth cutoff.
        let mut callee_ctx: Option<(crate::collect::WriteSet, crate::collect::WriteSet, bool)> =
            None;
        let next_depth = depth + 1;
        for (param_index, param) in callee_fn.params.iter().enumerate() {
            if param.name == "..."
                || param.quoting
                || param.defused
                || param.unforced
                || param.missing_only
            {
                continue;
            }
            let Some(arg_index) = matched.arg_for_param(param_index) else {
                continue;
            };
            if !arg_forces(&call_args[arg_index].value) {
                continue;
            }
            let directly_required = if callee_return_masked {
                param.required_without_return
            } else {
                param.required
            };
            if directly_required {
                return true;
            }
            if let Some(tracker) = max_depth_seen {
                tracker.set(tracker.get().max(next_depth));
            }
            if next_depth > MAX_FORCE_PROPAGATION_DEPTH {
                continue;
            }
            let (default_writes, enclosing_bindings, has_installer) = callee_ctx
                .get_or_insert_with(|| {
                    let defaults = if callee_fn.source_params.iter().any(|p| p.default.is_some()) {
                        crate::collect::default_local_writes(&callee_fn.source_params)
                    } else {
                        crate::collect::WriteSet::default()
                    };
                    let (enclosing, installer) = self.enclosing_frame_bindings(callee_fn);
                    (defaults, enclosing, installer)
                });
            if default_writes.may_write(semantic_argument_name(&param.name)) {
                continue;
            }
            let mut visited_guard = visited.borrow_mut();
            if self.user_fn_must_force_formal_with_ctx(
                callee_fn,
                &param.name,
                callee_return_masked,
                false,
                next_depth,
                scope,
                enclosing_bindings,
                *has_installer,
                &mut visited_guard,
                max_depth_seen,
            ) {
                return true;
            }
        }
        false
    }

    /// Shared arity reporting over one argument match: RY090 for named
    /// actuals no formal matched, RY091 for required formals without a
    /// supplied value. The typeshed and user-function checks differ only in their
    /// formals source and unknown-argument gating. `origin` is the definition
    /// the call provably reaches (`CallHead::bound_definition`); only then do
    /// findings point at its formals.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_call_arity<P: CallFormal>(
        &mut self,
        function_name: &str,
        params: &[P],
        origin: Option<&UserFn>,
        args: &[Arg],
        bindings: &ArgumentMatch,
        report_unknown: bool,
        call_span: Span,
    ) {
        let names: Vec<&str> = params.iter().map(|param| param.name()).collect();
        let required: Vec<bool> = params.iter().map(|param| param.required()).collect();
        let formal =
            |index: usize, message: String| declared_formal(origin, &names, index, message);
        self.emit_unknown_arguments(
            function_name,
            &names,
            args,
            bindings,
            report_unknown,
            &formal,
        );
        self.emit_missing_required(
            function_name,
            &names,
            &required,
            args,
            bindings,
            call_span,
            &formal,
        );
    }

    fn emit_unknown_arguments(
        &mut self,
        function_name: &str,
        names: &[&str],
        args: &[Arg],
        bindings: &ArgumentMatch,
        enabled: bool,
        formal: &dyn Fn(usize, String) -> Vec<crate::Related>,
    ) {
        if !enabled || bindings.dots.is_some() {
            return;
        }
        let forwards_dots = args.iter().any(|argument| self.is_forwarded_dots(argument));
        for argument_index in &bindings.unmatched_named {
            let argument = &args[*argument_index];
            // R expands the dots actuals and ignores the tag on the dots expression.
            if self.is_forwarded_dots(argument) {
                continue;
            }
            let argument_name = argument.name.as_deref().unwrap_or_default();
            // Expanded exact names can change which partial matches are valid.
            if forwards_dots
                && names
                    .iter()
                    .any(|name| decode_formal_name(name).starts_with(argument_name))
            {
                continue;
            }
            let suggestion = closest_parameter(argument_name, names);
            let hint = suggestion
                .map(|name| format!("; did you mean `{name}`?"))
                .unwrap_or_default();
            let message = format!("unknown argument `{argument_name}` to `{function_name}`{hint}");
            let related = suggestion
                .and_then(|name| names.iter().position(|formal| *formal == name))
                .map(|index| formal(index, format!("`{}` is declared here", names[index])))
                .unwrap_or_default();
            // Renaming the argument changes which formal it binds: unsafe.
            let token = argument.span.start..argument.span.start + argument_name.len();
            self.emit_fixable(
                Severity::Warning,
                argument.span,
                "RY090",
                message,
                related,
                |source, path| {
                    // Only where every tag and formal is a plain name does
                    // the matcher bind as R does (quoted, backticked,
                    // escaped, and raw spellings decode differently). Then
                    // the one formal in range must be unbound, so the
                    // rename cannot match twice or unbind another.
                    // Forwarded `...` may already supply any formal, and a
                    // quoted symbol such as `` `\x2e..` `` may spell it.
                    let quoted_symbol = args.iter().any(|other| {
                        matches!(&other.value, Expr::Ident { name, .. } if name.starts_with('`'))
                    });
                    if forwards_dots
                        || quoted_symbol
                        || !names
                            .iter()
                            .all(|name| *name == "..." || crate::fixes::plain_name(name))
                        || !args
                            .iter()
                            .filter_map(|other| other.name.as_deref())
                            .all(crate::fixes::plain_name)
                    {
                        return None;
                    }
                    let name = crate::fixes::sole_candidate(
                        argument_name,
                        names.iter().copied().filter(|name| *name != "..."),
                    )
                    .filter(|name| Some(*name) == suggestion)
                    .filter(|name| {
                        names
                            .iter()
                            .position(|formal| formal == name)
                            .is_some_and(|index| !bindings.bound_params[index])
                    })?;
                    let message = format!("rename argument `{argument_name}` to `{name}`");
                    crate::fixes::rename(source, path, token, argument_name, name, message)
                },
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_missing_required(
        &mut self,
        function_name: &str,
        names: &[&str],
        required: &[bool],
        args: &[Arg],
        bindings: &ArgumentMatch,
        call_span: Span,
        formal: &dyn Fn(usize, String) -> Vec<crate::Related>,
    ) {
        let forwards_dots = args.iter().any(|argument| self.is_forwarded_dots(argument));
        for (parameter_index, required) in required.iter().enumerate() {
            // Forwarded actuals can fill unmatched slots or change positional and
            // partial matches. Only an exact named hole pins a missing formal.
            let missing = if forwards_dots {
                args.iter().any(|argument| {
                    argument
                        .name
                        .as_deref()
                        .is_some_and(|name| name == decode_formal_name(names[parameter_index]))
                        && matches!(argument.value, Expr::Missing(_))
                })
            } else {
                !bindings.bound_params[parameter_index]
                    || bindings
                        .arg_for_param(parameter_index)
                        .is_some_and(|index| matches!(args[index].value, Expr::Missing(_)))
            };
            if *required && missing {
                let name = names[parameter_index];
                self.emit_related(
                    Severity::Warning,
                    call_span,
                    "RY091",
                    format!("missing required argument `{name}` in call to `{function_name}`"),
                    formal(
                        parameter_index,
                        format!("`{name}` is declared here without a default value"),
                    ),
                );
            }
        }
    }
}

/// Where `origin` declares formal `index`, when its source formal is the one
/// the arity check matched by name.
fn declared_formal(
    origin: Option<&UserFn>,
    names: &[&str],
    index: usize,
    message: String,
) -> Vec<crate::Related> {
    origin
        .and_then(|function| {
            let param = function
                .source_params
                .get(index)
                .filter(|param| param.name == names[index])?;
            Some(crate::Related {
                path: function.source_path.clone(),
                span: Span {
                    end: param.span.start + param.name.len(),
                    ..param.span
                },
                message,
            })
        })
        .into_iter()
        .collect()
}

pub(super) fn closest_parameter<'a>(argument: &str, parameters: &'a [&str]) -> Option<&'a str> {
    let mut closest = None;
    let mut minimum_distance = usize::MAX;
    let mut minimum_is_tied = false;

    for parameter in parameters.iter().copied().filter(|name| *name != "...") {
        let distance = crate::fixes::edit_distance(argument, parameter);
        if distance > 2 {
            continue;
        }
        match distance.cmp(&minimum_distance) {
            std::cmp::Ordering::Less => {
                closest = Some(parameter);
                minimum_distance = distance;
                minimum_is_tied = false;
            }
            std::cmp::Ordering::Equal => minimum_is_tied = true,
            std::cmp::Ordering::Greater => {}
        }
    }

    if minimum_is_tied { None } else { closest }
}

/// Extract the sole forced argument of a typeshed function carrying
/// `ForceSpec::SoleArgument` (#360).
fn sole_forced_stub_arg<'a>(signature: &FunctionSig, args: &'a [Arg]) -> Option<&'a Expr> {
    let ry_typeshed::ForceSpec::SoleArgument { param, allow_named } = signature.force.as_ref()?;
    let [argument] = args else { return None };
    if argument
        .name
        .as_ref()
        .is_some_and(|name| !allow_named || name != param)
    {
        return None;
    }
    Some(&argument.value)
}

/// Extract the sole forced argument of a proven `base` builtin: either a stub
/// carrying `ForceSpec::SoleArgument` or a verified strict sole-`x` base
/// builtin (`toupper`, `tolower`, `nchar`, `nzchar`, `class`, `names`, `dim`,
/// `nrow`, `ncol`, `is.*`, `as.*`, `unlist`).
fn sole_forced_base_arg<'a>(
    typeshed: &ry_typeshed::Typeshed,
    name: &str,
    args: &'a [Arg],
) -> Option<&'a Expr> {
    if let Some(signature) = typeshed.functions.get(name)
        && let Some(expr) = sole_forced_stub_arg(signature, args)
    {
        return Some(expr);
    }
    if is_strict_sole_x_base_builtin(name) {
        let [argument] = args else { return None };
        if argument
            .name
            .as_ref()
            .is_none_or(|arg_name| arg_name == "x")
        {
            return Some(&argument.value);
        }
    }
    None
}

fn is_strict_sole_x_base_builtin(name: &str) -> bool {
    matches!(
        name,
        "toupper"
            | "tolower"
            | "nchar"
            | "nzchar"
            | "class"
            | "names"
            | "dim"
            | "nrow"
            | "ncol"
            | "is.character"
            | "is.numeric"
            | "is.logical"
            | "is.integer"
            | "is.double"
            | "is.list"
            | "is.atomic"
            | "is.environment"
            | "is.na"
            | "as.character"
            | "as.integer"
            | "as.numeric"
            | "as.logical"
            | "as.double"
            | "as.list"
            | "unlist"
    )
}

/// Fast O(1) syntactic filter for expressions that `expression_must_force`
/// (and `arg_forces`) can never report as forcing `wanted`.
#[inline]
fn expr_cannot_force(expr: &Expr, wanted: &str) -> bool {
    match expr {
        Expr::Ident { name, .. } => name != wanted || semantic_argument_name(name) == "...",
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Function { .. }
        | Expr::Missing(_)
        | Expr::Unknown(_) => true,
        _ => false,
    }
}

/// Extract the explicit second (`object`) argument of `UseMethod(generic, object)`.
fn use_method_explicit_object_arg(args: &[Arg]) -> Option<&Expr> {
    let matched = match_arguments(&["generic", "object"], args);
    matched.arg_for_param(1).map(|idx| &args[idx].value)
}
