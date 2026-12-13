//! R three-pass argument matching (`match.call` semantics): exact names,
//! unambiguous partial names, then unnamed positional arguments.

use crate::ast::Arg;

/// Result of matching a call's actual arguments against a function's formals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentMatch {
    /// Formal parameter index for each actual argument. `None` means the
    /// argument was unmatched (or was absorbed by `...`).
    pub param_for_arg: Vec<Option<usize>>,
    pub bound_params: Vec<bool>,
    pub unmatched_named: Vec<usize>,
    pub dots: Option<usize>,
}

impl ArgumentMatch {
    /// The actual argument bound to formal parameter `formal_index`,
    /// if any: the reverse of `param_for_arg`. Repeated names
    /// (`f(x = 1, x = 2)`, a runtime error in R) bind the first actual.
    pub fn arg_for_param(&self, formal_index: usize) -> Option<usize> {
        self.param_for_arg
            .iter()
            .position(|bound| *bound == Some(formal_index))
    }

    /// Whether every actual bound to its own formal, as R requires before
    /// it evaluates a call.
    pub fn is_one_to_one(&self) -> bool {
        self.param_for_arg.iter().all(Option::is_some)
            && self.bound_params.iter().filter(|bound| **bound).count() == self.param_for_arg.len()
    }
}

/// Match R call arguments in the same three passes as `match.call`: exact
/// names, unambiguous partial names, then unnamed arguments positionally.
/// Partial and positional matching stop at `...`; exact names may still bind
/// formals declared after it.
pub fn match_arguments(param_names: &[&str], args: &[Arg]) -> ArgumentMatch {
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
pub fn decode_formal_name(name: &str) -> std::borrow::Cow<'_, str> {
    if is_quoted_formal(name)
        && let Some(decoded) = crate::parser::decode_r_quoted_name(name)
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
pub fn match_source_names<'a>(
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

pub fn match_argument_names<'a>(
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
