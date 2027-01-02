//! R argument matching, evaluation modes, and call diagnostics.

use super::*;

mod checks;
mod reflection;

pub(crate) use reflection::FormalReadTracker;
use reflection::PinnedConstant;
pub(crate) use ry_core::args::{
    ArgumentMatch, decode_formal_name, match_argument_names, match_arguments, match_source_names,
};

/// The formal-parameter view RY090/RY091 reporting needs, shared by
/// typeshed `ParamSpec`s and collected `UserParam`s so one code path
/// serves stub and user calls.
pub(crate) trait CallFormal {
    fn name(&self) -> &str;
    fn required(&self) -> bool;
}

impl CallFormal for ParamSpec {
    fn name(&self) -> &str {
        &self.name
    }
    fn required(&self) -> bool {
        self.required
    }
}

impl CallFormal for UserParam {
    fn name(&self) -> &str {
        &self.name
    }
    fn required(&self) -> bool {
        self.required
    }
}

struct ReturnMaskedFormal<'a> {
    name: &'a str,
    required: bool,
}

impl CallFormal for ReturnMaskedFormal<'_> {
    fn name(&self) -> &str {
        self.name
    }
    fn required(&self) -> bool {
        self.required
    }
}

/// `match_arguments` over a signature's formal specs: collect the formal
/// names once and run R's three-pass matching. Callers that need the
/// names themselves (message text, eval-mode lookup) keep their own
/// `param_names()` vector.
pub(crate) fn match_params(params: &[ParamSpec], args: &[Arg]) -> ArgumentMatch {
    let names: Vec<&str> = params.iter().map(|param| param.name.as_str()).collect();
    match_arguments(&names, args)
}

/// Return the actual argument bound to a formal under ordinary R matching.
/// Semantic metadata must use this rather than raw call positions.
pub(crate) fn bound_argument_index(
    params: &[ParamSpec],
    args: &[Arg],
    formal: &str,
) -> Option<usize> {
    bound_argument_index_matched(params, &match_params(params, args), formal)
}

/// `bound_argument_index` over an argument match already computed for
/// this call, so a site that consults several formals matches once.
pub(crate) fn bound_argument_index_matched(
    params: &[ParamSpec],
    bindings: &ArgumentMatch,
    formal: &str,
) -> Option<usize> {
    bindings.arg_for_param(params.iter().position(|param| param.name == formal)?)
}

pub(crate) fn match_args_to_params(
    sig_params: &[ParamSpec],
    args: &[Arg],
    arg_types: &[RType],
) -> Vec<RType> {
    let bindings = match_params(sig_params, args);
    let mut matched = vec![RType::unknown(); sig_params.len()];
    for (formal_index, slot) in matched.iter_mut().enumerate() {
        if let Some(argument_type) = bindings
            .arg_for_param(formal_index)
            .and_then(|argument_index| arg_types.get(argument_index))
        {
            *slot = argument_type.clone();
        }
    }
    matched
}

/// Whether a call with these bindings omits a formal whose default forces
/// the defused `parameter` first (#790), so R evaluates its actual. A
/// forwarded `...` may supply any formal, so then none counts as omitted.
/// An empty actual (`f(x, label = )`) still runs the default.
pub(crate) fn omits_forcing_default(
    params: &[UserParam],
    bindings: &ArgumentMatch,
    args: &[Arg],
    parameter: &UserParam,
) -> bool {
    !parameter.forcing_defaults.is_empty()
        && !args
            .iter()
            .any(|argument| matches!(&argument.value, Expr::Ident { name, .. } if name == "..."))
        && params.iter().enumerate().any(|(index, formal)| {
            parameter.forcing_defaults.contains(&formal.name)
                && bindings
                    .arg_for_param(index)
                    .is_none_or(|actual| matches!(args[actual].value, Expr::Missing(_)))
        })
}

fn type_may_dispatch_or_null(ty: &RType) -> bool {
    ty.class().has_known_class()
        || ty.mode == Mode::Null
        || (ty.mode == Mode::Union
            && ty
                .members()
                .is_some_and(|members| members.iter().any(type_may_dispatch_or_null)))
}

/// Whether RY092 should defer its argument mode check: a classed or NULL
/// actual (including inside a union) may dispatch to a method that accepts it.
pub(crate) fn generic_argument_may_dispatch(
    typeshed: &crate::BaseTypeshed,
    function_name: &str,
    actual: &RType,
) -> bool {
    let generic = crate::higher_order::is_dispatch_capable_generic(typeshed, function_name);
    generic && type_may_dispatch_or_null(actual)
}

/// Eval mode declared for the argument at `index`.
///
/// `bindings` comes from one `match_params` call shared by the whole call
/// site, so a loop over arguments does not re-match per argument.
pub(crate) fn eval_mode_for_arg(
    sig: &FunctionSig,
    bindings: &ArgumentMatch,
    index: usize,
) -> Option<EvalMode> {
    let parameter = bindings
        .param_for_arg
        .get(index)?
        .or(bindings.dots)
        .and_then(|parameter_index| sig.params.get(parameter_index))
        .map(|param| param.name.as_str())?;
    sig.eval.get(parameter).copied()
}

/// Find the data argument by formal binding, including named arguments.
/// Without an explicit source, only an unmasked first formal supplies data.
/// Quoting helpers such as `vars(...)` have no data argument.
pub(crate) fn data_mask_source_arg(sig: &FunctionSig, args: &[Arg]) -> Option<usize> {
    let source = if let Some(source) = sig.data_mask_source.as_deref() {
        source
    } else {
        if sig.schema_effect != Some(SchemaEffect::Join)
            && !sig
                .eval
                .values()
                .any(|mode| matches!(mode, EvalMode::DataMask | EvalMode::TidySelect))
        {
            return None;
        }
        let first = sig.params.first()?;
        if first.name == "..."
            || sig
                .eval
                .get(&first.name)
                .is_some_and(|mode| *mode != EvalMode::Normal)
        {
            return None;
        }
        &first.name
    };
    let bindings = match_params(&sig.params, args);
    bound_argument_index_matched(&sig.params, &bindings, source)
}

/// Whether the matched formal processes tidy-evaluation injection syntax,
/// reusing a precomputed [`ArgumentMatch`] for the call site.
#[inline]
pub(crate) fn argument_supports_injection_matched(
    sig: &FunctionSig,
    bindings: &ArgumentMatch,
    index: usize,
) -> Option<InjectionMode> {
    if sig.injection.is_empty() {
        return None;
    }
    bindings.param_for_arg[index]
        .or(bindings.dots)
        .and_then(|formal| sig.params.get(formal))
        .and_then(|param| sig.injection.get(&param.name).copied())
}

/// Whether the matched formal processes tidy-evaluation injection syntax.
pub(crate) fn argument_supports_injection(
    sig: &FunctionSig,
    args: &[Arg],
    index: usize,
) -> Option<InjectionMode> {
    if sig.injection.is_empty() {
        return None;
    }
    let bindings = match_params(&sig.params, args);
    argument_supports_injection_matched(sig, &bindings, index)
}

impl Checker {
    pub(crate) fn infer_with_injection(
        &mut self,
        expr: &Expr,
        scope: &mut Scope,
        enabled: Option<InjectionMode>,
    ) -> RType {
        let previous = scope.tidy_injection;
        scope.tidy_injection = enabled.max(previous);
        let result = self.infer(expr, scope);
        scope.tidy_injection = previous;
        result
    }
}
