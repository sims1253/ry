use super::*;

impl Checker {
    pub(crate) fn apply_sig(
        &mut self,
        sig: &FunctionSig,
        arg_types: &[RType],
        args: &[Arg],
    ) -> RType {
        let result = self.apply_sig_typed(sig, arg_types, args);
        if sig.is_return_degraded() {
            crate::nse::degraded_result(&result)
        } else {
            result
        }
    }

    fn apply_sig_typed(&mut self, sig: &FunctionSig, arg_types: &[RType], args: &[Arg]) -> RType {
        // Match named arguments to parameters so that `arg0` refers to
        // the first *parameter* (by name), not the first positional arg.
        // When `sig.params` is empty or only contains `...`, fall back
        // to raw positional indexing.
        let matched = if sig.params.is_empty()
            || sig.params.iter().all(|p| p.name == "...")
            // When the caller has argument *types* but no `Arg` slice
            // (e.g. `callback_return_type` inferring a typeshed callback
            // from the element types a higher-order function will pass),
            // named-arg matching has nothing to work from: use the types
            // positionally so `arg0`/`arg1`/... resolve correctly.
            || args.is_empty()
        {
            arg_types.to_vec()
        } else {
            match_args_to_params(&sig.params, args, arg_types)
        };
        let first = matched.first().cloned().unwrap_or(RType::unknown());
        match &sig.return_ {
            ReturnSpec::Slot(slot) => {
                let result = match slot {
                    ReturnSlot::Arg0 => first,
                    ReturnSlot::ConcatOfArgs => self.infer_c(args, arg_types),
                };
                match semantic_return_length(
                    sig.return_length.as_ref(),
                    &sig.params,
                    args,
                    arg_types,
                ) {
                    Some(length) => with_selected_elements(result, length),
                    None => result,
                }
            }
            ReturnSpec::Concrete(c) => {
                // An `input_mode` rule with several possible result modes
                // builds its union below, once the length is known.
                let mut input_modes = Vec::new();
                let mut union_return = false;
                let mode = if let Some(ReturnModeSpec::InputMode {
                    params,
                    modes,
                    empty,
                    drop_controls,
                }) = &sig.return_mode
                {
                    // Legacy vendored `range` (length "2" with empty fallback,
                    // before r-typeshed 0.7.0 adds explicit `drop_controls`)
                    // treats `finite` as a drop control; `min`/`max` (length
                    // "1") treat `finite = ...` as ordinary data.
                    let legacy_finite =
                        drop_controls.is_empty() && empty.is_some() && c.length == "2";
                    let data =
                        input_mode_data(sig, params, drop_controls, legacy_finite, args, arg_types);
                    input_modes = input_mode_result(
                        modes,
                        *empty,
                        &data,
                        input_mode_may_drop(sig, drop_controls, legacy_finite, args),
                    )
                    .unwrap_or_default();
                    match input_modes.as_slice() {
                        [mode] => *mode,
                        _ => Mode::Opaque,
                    }
                } else if let Some(mode) = concrete_json_mode(&c.mode) {
                    mode
                } else {
                    match JsonMode::parse(&c.mode) {
                        // A union is built below, once the length is known.
                        Some(JsonMode::Union) => {
                            union_return = true;
                            Mode::Opaque
                        }
                        // "arg0" as a mode spec: use the first param's mode.
                        Some(JsonMode::Arg0) => first.mode,
                        // "arg2" as a mode spec: use the third param's mode.
                        Some(JsonMode::Arg2) => {
                            matched.get(2).map(|t| t.mode).unwrap_or(Mode::Opaque)
                        }
                        // "yes_or_no": join of the second and third params'
                        // modes (for `ifelse(test, yes, no)`). The join may be
                        // a union; taking `.mode` drops the members and would
                        // build a malformed union below, so collapse a union
                        // mode to opaque.
                        Some(JsonMode::YesOrNo) => {
                            let yes = matched.get(1).cloned().unwrap_or(RType::unknown());
                            let no = matched.get(2).cloned().unwrap_or(RType::unknown());
                            let joined = yes.join(no).mode;
                            if matches!(joined, Mode::Union) {
                                Mode::Opaque
                            } else {
                                joined
                            }
                        }
                        _ => Mode::Opaque,
                    }
                };
                // The arg-N mode specs copy a param's mode verbatim; if a
                // caller passes a union there, that mode is `Mode::Union`
                // and would build a malformed union. Collapse to opaque. An
                // environment or language mode would lose its class here.
                let mode = if matches!(mode, Mode::Union) || mode.is_known_non_vector() {
                    Mode::Opaque
                } else {
                    mode
                };
                let length = match JsonLength::parse(&c.length) {
                    Some(JsonLength::Arg0) => first.length,
                    Some(JsonLength::Arg1) => {
                        matched.get(1).map(|t| t.length).unwrap_or(Length::Unknown)
                    }
                    Some(JsonLength::Arg2) => {
                        matched.get(2).map(|t| t.length).unwrap_or(Length::Unknown)
                    }
                    // Longest of all args' lengths (for paste/paste0/sprintf).
                    Some(JsonLength::LongestArg) => longest_arg_length(arg_types),
                    // `file.path` family: ?file.path returns a path for
                    // every element only when all arguments have positive
                    // length — any zero-length argument makes the result
                    // empty (unlike paste, which recycles "" for zeros), so
                    // an argument that may be empty leaves no lower bound.
                    Some(JsonLength::LongestArgOrZero) => {
                        if arg_types.iter().any(|ty| matches!(ty.length, Length::Zero)) {
                            Length::Zero
                        } else if arg_types.iter().any(|ty| ty.length.min_possible() == 0) {
                            Length::Unknown
                        } else {
                            longest_arg_length(arg_types)
                        }
                    }
                    // Number of arguments (for list()).
                    Some(JsonLength::NArgs) => Length::Known(args.len()),
                    Some(JsonLength::Test) => first.length,
                    // Literal lengths and a missing spec alike.
                    literal => json_length_to_length(literal),
                };
                let length = semantic_return_length(
                    sig.return_length.as_ref(),
                    &sig.params,
                    args,
                    arg_types,
                )
                .unwrap_or(length);
                if input_modes.len() > 1 {
                    let members: Vec<RType> = input_modes
                        .into_iter()
                        .map(|mode| RType::new(mode, length))
                        .collect();
                    return RType::union(Arc::from(members));
                }
                if union_return {
                    return json_rtype_with_length(c, length);
                }
                let mut result = RType::new(mode, length);
                if c.class.is_empty() && mode.is_unknown() {
                    // An opaque return without a class entry knows nothing
                    // about the class; absent metadata must not read as a
                    // proven-empty class vector (see `json_rtype_scalar`).
                    result.class = ClassVector::unknown();
                }
                if !c.class.is_empty() {
                    let refs: Vec<&str> = c.class.iter().map(String::as_str).collect();
                    result = result.with_class(ClassVector::from_slice(&refs));
                }
                if !c.columns.is_empty() {
                    let cols: Vec<(String, RType)> = c
                        .columns
                        .iter()
                        .map(|(name, child)| (name.clone(), json_rtype_scalar(child)))
                        .collect();
                    result = result.with_columns(Arc::new(ColumnSchema {
                        columns: cols,
                        complete: true,
                        locally_constructed: false,
                    }));
                }
                result
            }
        }
    }
}

/// Whether `name` is an `input_mode` control argument (never data, and when
/// not literal `FALSE`, able to drop elements from the input). `na.rm` is a
/// formal of every dots-led Summary member; `finite` is a formal of
/// `range.default` (handled via `...` on the `range` generic).
fn is_input_mode_drop_control(name: &str, drop_controls: &[String], legacy_finite: bool) -> bool {
    name == "na.rm"
        || (legacy_finite && name == "finite")
        || drop_controls.iter().any(|control| control == name)
}

/// The data arguments an `input_mode` rule reads: those bound to a listed
/// formal, and for a listed `...` everything it absorbs except drop controls
/// such as `na.rm` and `finite`. Without call arguments (callback inference)
/// the types bind positionally.
fn input_mode_data(
    sig: &FunctionSig,
    params: &[String],
    drop_controls: &[String],
    legacy_finite: bool,
    args: &[Arg],
    arg_types: &[RType],
) -> Vec<RType> {
    let listed = |formal: &str| params.iter().any(|param| param == formal);
    if args.is_empty() {
        if listed("...") {
            return arg_types.to_vec();
        }
        return sig
            .params
            .iter()
            .zip(arg_types)
            .filter(|(param, _)| listed(&param.name))
            .map(|(_, ty)| ty.clone())
            .collect();
    }
    // `...` never binds a formal of its own: what it absorbs is unbound.
    let bindings = match_params(&sig.params, args);
    args.iter()
        .zip(arg_types)
        .zip(&bindings.param_for_arg)
        .filter(|((arg, _), formal)| match formal {
            Some(index) => listed(&sig.params[*index].name),
            None => {
                listed("...")
                    && arg.name.as_deref().is_none_or(|name| {
                        !is_input_mode_drop_control(name, drop_controls, legacy_finite)
                    })
            }
        })
        .map(|((_, ty), _)| ty.clone())
        .collect()
}

/// Whether a drop control (`na.rm`, `finite`, or any declared `drop_controls`)
/// may drop every element: anything but an absent or literal `FALSE` value.
/// Uses R's formal binding (`match_params`) so positional and partial matches
/// on declared formal controls are recognized alongside `...`-absorbed names.
fn input_mode_may_drop(
    sig: &FunctionSig,
    drop_controls: &[String],
    legacy_finite: bool,
    args: &[Arg],
) -> bool {
    let bindings = match_params(&sig.params, args);
    args.iter()
        .zip(&bindings.param_for_arg)
        .any(|(arg, formal)| {
            let is_control = match formal {
                Some(index) => is_input_mode_drop_control(
                    &sig.params[*index].name,
                    drop_controls,
                    legacy_finite,
                ),
                None => arg.name.as_deref().is_some_and(|name| {
                    is_input_mode_drop_control(name, drop_controls, legacy_finite)
                }),
            };
            is_control && !matches!(arg.value, Expr::Logical(false, _))
        })
}

/// Resolve an `input_mode` rule to its possible result modes, or `None`
/// when the result mode is unknown. The data join on R's coercion ladder
/// (`max(TRUE, "a")` is character), so with union inputs the joined mode
/// can be any member at or above the highest input's lowest member. Any
/// other input mode, such as unknown, `NULL` or a list, leaves the result
/// unknown.
fn input_mode_result(
    modes: &std::collections::BTreeMap<AtomicMode, ry_typeshed::InputModeOutcome>,
    empty: Option<AtomicMode>,
    data: &[RType],
    may_drop: bool,
) -> Option<Vec<Mode>> {
    let mut floor = AtomicMode::Logical;
    let mut possible = std::collections::BTreeSet::from([AtomicMode::Logical]);
    for input in data {
        let members: &[RType] = match (&input.mode, &input.members) {
            (Mode::Union, Some(members)) => members,
            _ => std::slice::from_ref(input),
        };
        let mut lowest = AtomicMode::Character;
        for member in members {
            let mode = match member.mode {
                Mode::Logical => AtomicMode::Logical,
                Mode::Integer => AtomicMode::Integer,
                Mode::Double => AtomicMode::Double,
                Mode::Complex => AtomicMode::Complex,
                Mode::Character => AtomicMode::Character,
                _ => return None,
            };
            possible.insert(mode);
            lowest = lowest.min(mode);
        }
        floor = floor.max(lowest);
    }
    let all_empty = data.iter().all(|ty| ty.length.exact() == Some(0));
    let may_be_empty = may_drop || data.iter().all(|ty| ty.length.min_possible() == 0);
    let mut result = std::collections::BTreeSet::new();
    for joined in possible.into_iter().filter(|mode| *mode >= floor) {
        let outcomes = modes.get(&joined)?;
        for &mode in outcomes.modes() {
            match empty {
                Some(empty) if mode == AtomicMode::Integer && all_empty => {
                    result.insert(empty);
                }
                Some(empty) if mode == AtomicMode::Integer && may_be_empty => {
                    result.extend([mode, empty]);
                }
                _ => {
                    result.insert(mode);
                }
            }
        }
    }
    Some(
        result
            .into_iter()
            .map(|mode| match mode {
                AtomicMode::Logical => Mode::Logical,
                AtomicMode::Integer => Mode::Integer,
                AtomicMode::Double => Mode::Double,
                AtomicMode::Complex => Mode::Complex,
                AtomicMode::Character => Mode::Character,
            })
            .collect(),
    )
}

pub(crate) fn semantic_return_length(
    semantics: Option<&ReturnLengthSpec>,
    signature_params: &[ParamSpec],
    args: &[Arg],
    arg_types: &[RType],
) -> Option<Length> {
    let semantics = semantics?;
    // Callback inference supplies argument types without source arguments.
    // Formal semantic binding is unavailable there, so retain the declared
    // return-length fallback instead of treating the callback as argumentless.
    if args.is_empty() && !arg_types.is_empty() {
        return None;
    }
    let bindings = match_params(signature_params, args);
    let bound_args = |param: &str| {
        signature_params
            .iter()
            .position(|candidate| candidate.name == param)
            .into_iter()
            .flat_map(|parameter_index| {
                bindings.param_for_arg.iter().enumerate().filter_map(
                    move |(argument_index, bound)| {
                        (*bound == Some(parameter_index)).then_some(argument_index)
                    },
                )
            })
    };
    match semantics {
        ReturnLengthSpec::ParamValue {
            param,
            default_length,
        } => Some(size_argument_length(
            bound_args(param).next().map(|index| &args[index].value),
            *default_length,
        )),
        ReturnLengthSpec::ZeroIfAnyParamZero { params } => {
            if params
                .iter()
                .flat_map(|param| bound_args(param))
                .filter_map(|index| arg_types.get(index))
                .any(|ty| matches!(ty.length, Length::Zero))
            {
                Some(Length::Zero)
            } else {
                Some(Length::Unknown)
            }
        }
        ReturnLengthSpec::SameEmptiness { param } => Some(
            match bound_args(param)
                .next()
                .and_then(|index| arg_types.get(index))
                .map(|ty| ty.length)
            {
                Some(Length::Zero | Length::Known(0)) => Length::Zero,
                Some(Length::One | Length::Known(_) | Length::Nonempty | Length::AtLeast(_)) => {
                    Length::Nonempty
                }
                _ => Length::Unknown,
            },
        ),
        // An unbound parameter proves nothing about its default's length.
        ReturnLengthSpec::ZeroIfAllParamsZero { params } => {
            if params.iter().all(|param| {
                let mut bound = bound_args(param).peekable();
                bound.peek().is_some()
                    && bound.all(|index| {
                        arg_types
                            .get(index)
                            .is_some_and(|ty| matches!(ty.length, Length::Zero))
                    })
            }) {
                Some(Length::Zero)
            } else {
                Some(Length::Unknown)
            }
        }
        ReturnLengthSpec::RecycledValues(spec) => {
            let value_types: Vec<_> = args
                .iter()
                .zip(arg_types)
                .enumerate()
                .filter(|(index, _)| {
                    let bound = bindings.param_for_arg[*index]
                        .and_then(|parameter| signature_params.get(parameter))
                        .map(|parameter| parameter.name.as_str());
                    bound.is_some_and(|name| spec.value_params.iter().any(|value| value == name))
                        // Unmatched arguments after `...` are captured by
                        // it, while exact controls after `...` were bound in
                        // the first matching pass and are excluded above.
                        || (bound.is_none()
                            && bindings.dots.is_some()
                            && spec.value_params.iter().any(|value| value == "..."))
                })
                .map(|(_, (_, ty))| ty.clone())
                .collect();
            // Controls and values share the same formal binding result.
            // `control_params` is semantic: only a declared control may
            // influence a recycled-values rule.
            let bound_control = |param: &str| {
                spec.control_params
                    .iter()
                    .any(|control| control == param)
                    .then(|| bound_args(param).next())
                    .flatten()
            };
            if let Some(collapse) = &spec.collapse
                && let Some(index) = bound_control(&collapse.param)
            {
                // `collapse = NULL` leaves the recycled vector intact. An
                // unknown control is not evidence of a scalar result.
                if matches!(arg_types[index].mode, Mode::Null) {
                    // Fall through to ordinary recycled-value length.
                } else if !arg_types[index].mode.is_unknown_or_non_vector()
                    && arg_types[index].mode != Mode::Union
                {
                    return Some(Length::One);
                } else {
                    return Some(Length::Unknown);
                }
            }
            if spec.any_value_zero.as_deref() == Some("zero") {
                if value_types.is_empty() {
                    return Some(Length::Unknown);
                }
                if value_types
                    .iter()
                    .any(|ty| matches!(ty.length, Length::Zero))
                {
                    return Some(Length::Zero);
                }
                if value_types.iter().any(|ty| ty.length.min_possible() == 0) {
                    return Some(Length::Unknown);
                }
                return Some(longest_arg_length(&value_types));
            }
            if let Some(recycle0) = &spec.recycle0
                && let Some(index) = bound_control(&recycle0.param)
                && !matches!(args[index].value, Expr::Logical(false, _))
            {
                // A `recycle0` that may be TRUE empties the result on a
                // zero-length value, so a possibly-empty one leaves no bound.
                if matches!(args[index].value, Expr::Logical(true, _))
                    && value_types
                        .iter()
                        .any(|ty| matches!(ty.length, Length::Zero))
                {
                    return Some(Length::Zero);
                }
                if value_types.iter().any(|ty| ty.length.min_possible() == 0) {
                    return Some(Length::Unknown);
                }
            }
            if value_types.is_empty()
                || value_types
                    .iter()
                    .all(|ty| matches!(ty.length, Length::Zero))
            {
                Some(Length::Zero)
            } else {
                Some(longest_arg_length(&value_types))
            }
        }
    }
}
