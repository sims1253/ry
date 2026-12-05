//! R argument matching, evaluation modes, and call diagnostics.

use super::*;

mod checks;
mod reflection;
#[cfg(test)]
mod tests;

#[cfg(test)]
use checks::closest_parameter;
use reflection::PinnedConstant;
pub(crate) use reflection::index_formal_reads;
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArgumentMatch {
    /// Formal parameter index for each actual argument. `None` means the
    /// argument was unmatched (or was absorbed by `...`).
    pub(crate) param_for_arg: Vec<Option<usize>>,
    pub(crate) bound_params: Vec<bool>,
    pub(crate) unmatched_named: Vec<usize>,
    pub(crate) dots: Option<usize>,
}

impl ArgumentMatch {
    /// The actual argument bound to formal parameter `formal_index`,
    /// if any: the reverse of `param_for_arg`. Repeated names
    /// (`f(x = 1, x = 2)`, a runtime error in R) bind the first actual.
    pub(crate) fn arg_for_param(&self, formal_index: usize) -> Option<usize> {
        self.param_for_arg
            .iter()
            .position(|bound| *bound == Some(formal_index))
    }

    /// Whether every actual bound to its own formal, as R requires before
    /// it evaluates a call.
    pub(crate) fn is_one_to_one(&self) -> bool {
        self.param_for_arg.iter().all(Option::is_some)
            && self.bound_params.iter().filter(|bound| **bound).count() == self.param_for_arg.len()
    }
}

/// Match R call arguments in the same three passes as `match.call`: exact
/// names, unambiguous partial names, then unnamed arguments positionally.
/// Partial and positional matching stop at `...`; exact names may still bind
/// formals declared after it.
pub(crate) fn match_arguments(param_names: &[&str], args: &[Arg]) -> ArgumentMatch {
    match_source_names(
        param_names,
        args.iter().map(|argument| argument.name.as_deref()),
    )
}

fn is_quoted_formal(name: &str) -> bool {
    name.len() >= 2
        && matches!(
            (name.as_bytes()[0], name.as_bytes()[name.len() - 1]),
            (b'`', b'`') | (b'"', b'"') | (b'\'', b'\'')
        )
}

/// Decode a source-spelled formal name using the same escape rules as parser
/// lowering (`decode_r_quoted_name`), leaving plain identifiers borrowed.
fn decode_formal_name(name: &str) -> std::borrow::Cow<'_, str> {
    if is_quoted_formal(name)
        && let Some(decoded) = ry_core::parser::decode_r_quoted_name(name)
    {
        return std::borrow::Cow::Owned(decoded);
    }
    std::borrow::Cow::Borrowed(name)
}

/// [`match_argument_names`] over source-spelled formals and already-decoded
/// argument tags: R matches a quoted formal (`` `x` ``, `` `\x61` ``) by its
/// decoded semantic name, while `Arg.name` was already decoded during lowering
/// so tags are passed through unchanged (avoiding double-unquoting a tag such
/// as `'"x"'`).
pub(crate) fn match_source_names<'a>(
    param_names: &[&str],
    names: impl Iterator<Item = Option<&'a str>> + Clone,
) -> ArgumentMatch {
    // Most formals are plain identifiers; borrow them as they are.
    if param_names.iter().all(|name| !is_quoted_formal(name)) {
        return match_argument_names(param_names, names);
    }
    let decoded: Vec<std::borrow::Cow<'_, str>> = param_names
        .iter()
        .map(|name| decode_formal_name(name))
        .collect();
    let borrowed: Vec<&str> = decoded.iter().map(std::borrow::Cow::as_ref).collect();
    match_argument_names(&borrowed, names)
}

pub(crate) fn match_argument_names<'a>(
    param_names: &[&str],
    names: impl Iterator<Item = Option<&'a str>> + Clone,
) -> ArgumentMatch {
    let dots = param_names.iter().position(|name| *name == "...");
    let partial_end = dots.unwrap_or(param_names.len());
    let mut result = ArgumentMatch {
        param_for_arg: vec![None; names.clone().count()],
        bound_params: vec![false; param_names.len()],
        unmatched_named: Vec::new(),
        dots,
    };

    // Pass 1: exact names match every formal, including formals after `...`.
    for (argument_index, name) in names.clone().enumerate() {
        let Some(name) = name else {
            continue;
        };
        if let Some(parameter_index) = param_names
            .iter()
            .position(|parameter| *parameter != "..." && *parameter == name)
        {
            result.param_for_arg[argument_index] = Some(parameter_index);
            result.bound_params[parameter_index] = true;
        }
    }

    // Pass 2: only a unique prefix of a pre-dots formal is a partial match.
    for (argument_index, name) in names.clone().enumerate() {
        if result.param_for_arg[argument_index].is_some() {
            continue;
        }
        let Some(name) = name else {
            continue;
        };
        let mut candidates =
            param_names[..partial_end]
                .iter()
                .enumerate()
                .filter(|(index, parameter)| {
                    !result.bound_params[*index] && parameter.starts_with(name)
                });
        let first = candidates.next().map(|(index, _)| index);
        if let Some(parameter_index) = first
            && candidates.next().is_none()
        {
            result.param_for_arg[argument_index] = Some(parameter_index);
            result.bound_params[parameter_index] = true;
        }
    }

    // Pass 3: unnamed actuals fill the remaining pre-dots formals in order.
    let mut next_parameter = 0;
    for (argument_index, name) in names.clone().enumerate() {
        if name.is_some() {
            if result.param_for_arg[argument_index].is_none() {
                result.unmatched_named.push(argument_index);
            }
            continue;
        }
        while next_parameter < partial_end && result.bound_params[next_parameter] {
            next_parameter += 1;
        }
        if next_parameter < partial_end {
            result.param_for_arg[argument_index] = Some(next_parameter);
            result.bound_params[next_parameter] = true;
            next_parameter += 1;
        }
    }
    result
}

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

/// Whether RY092 should defer its argument mode check: a classed or NULL
/// actual may dispatch to a method that accepts it.
pub(crate) fn generic_argument_may_dispatch(
    globals: &ry_typeshed::Globals,
    function_name: &str,
    actual: &RType,
) -> bool {
    let generic = crate::higher_order::is_dispatch_capable_generic(globals, function_name);
    generic && (actual.class.has_known_class() || actual.mode == Mode::Null)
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
        .and_then(|parameter_index| sig.params.get(parameter_index))
        .map(|param| param.name.as_str())
        .unwrap_or("...");
    sig.eval
        .get(parameter)
        .copied()
        .or_else(|| sig.eval.get("...").copied())
}

pub(crate) fn argument_eval_mode(
    sig: &FunctionSig,
    args: &[Arg],
    index: usize,
) -> Option<EvalMode> {
    eval_mode_for_arg(sig, &match_params(&sig.params, args), index)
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

/// Whether the matched formal processes tidy-evaluation injection syntax.
pub(crate) fn argument_supports_injection(
    sig: &FunctionSig,
    args: &[Arg],
    index: usize,
) -> Option<InjectionMode> {
    let bindings = match_params(&sig.params, args);
    bindings.param_for_arg[index]
        .or(bindings.dots)
        .and_then(|formal| sig.params.get(formal))
        .and_then(|param| sig.injection.get(&param.name).copied())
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
