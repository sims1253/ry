use super::*;

mod class;
mod data_frame;
mod sig;

pub(crate) use data_frame::is_synthesized_list_slot_name;
pub(crate) use sig::semantic_return_length;

impl Checker {
    /// The literal-length constructor stage of `infer_call`: `vector`,
    /// `rep`, `seq`, and `seq.int` pin their result length from literal
    /// arguments; the typeshed entries for these names conservatively
    /// return `Length::Unknown`.
    pub(crate) fn infer_literal_length_call(
        &self,
        lookup_name: &str,
        args: &[Arg],
        arg_types: &[RType],
    ) -> Option<RType> {
        if lookup_name == "vector" {
            return Some(self.infer_vector(args));
        }
        if lookup_name == "rep" {
            return Some(self.infer_rep(args, arg_types));
        }
        if lookup_name == "seq" || lookup_name == "seq.int" {
            return Some(self.infer_seq(lookup_name, args, arg_types));
        }
        None
    }

    /// Return-value narrowing for `base::match.arg(arg, choices, several.ok = FALSE)` (#1018).
    ///
    /// Computes only the return value (never mutating `arg` in place) and
    /// respects R's runtime witnesses:
    /// - `match.arg(NULL, 1:3)` returns `integer(1)`, not `character`;
    /// - non-FALSE `several.ok` (including truthy strings like `"all"`) may
    ///   return multiple elements (`Length::Unknown`);
    /// - closed string-literal `choices` (explicit or from the enclosing
    ///   formal's `authored_defaults`) carry `#818` enum `string_values`.
    pub(crate) fn infer_match_arg_call(&self, args: &[Arg], arg_types: &[RType]) -> RType {
        if args.iter().any(|argument| self.is_forwarded_dots(argument)) {
            return RType::unknown();
        }
        let matched = match_arguments(&["arg", "choices", "several.ok"], args);
        if !matched.unmatched_named.is_empty() {
            return RType::unknown();
        }
        let length = match matched.arg_for_param(2) {
            None => Length::One,
            Some(index) if matches!(args[index].value, Expr::Logical(false, _)) => Length::One,
            Some(_) => Length::Unknown,
        };
        let arg_is_null = matched
            .arg_for_param(0)
            .is_some_and(|index| arg_types[index].mode == Mode::Null);
        let narrow_from_choices = |choices_ty: &RType| -> RType {
            if choices_ty.mode == Mode::Character {
                let mut result = RType::new(Mode::Character, length);
                if let Some(values) = choices_ty.string_values()
                    && !values.is_empty()
                {
                    result = result.with_string_values(values.iter().map(std::sync::Arc::as_ref));
                }
                return result;
            }
            if !choices_ty.mode.is_unknown() && arg_is_null {
                return RType::new(choices_ty.mode, length);
            }
            RType::unknown()
        };
        if let Some(choices_index) = matched.arg_for_param(1) {
            return narrow_from_choices(&arg_types[choices_index]);
        }
        if let Some(arg_index) = matched.arg_for_param(0)
            && let Expr::Ident { name: arg_name, .. } = &args[arg_index].value
            && let Some(frame) = self.enclosing_formals.last()
            && let Some(default_ty) = frame
                .authored_defaults
                .get(semantic_argument_name(arg_name))
        {
            return narrow_from_choices(default_ty);
        }
        if arg_is_null {
            RType::unknown()
        } else {
            RType::new(Mode::Character, length)
        }
    }

    pub(crate) fn infer_c(&mut self, args: &[Arg], arg_types: &[RType]) -> RType {
        if arg_types.is_empty() {
            return RType::new(Mode::Null, Length::Zero);
        }
        let mut mode = Mode::Null;
        let mut total_len = Some(0usize);
        let mut min_total = 0usize;
        for t in arg_types {
            mode = mode.combine_result(if t.mode == Mode::Union {
                Mode::Opaque
            } else {
                t.mode
            });
            // The exact total may be gone, but the sum of proven lower
            // bounds is a sound lower bound for the concatenation.
            min_total = min_total.saturating_add(t.length().min_possible());
            match t.length() {
                Length::Zero => {}
                Length::One => total_len = total_len.and_then(|total| total.checked_add(1)),
                Length::Known(n) => total_len = total_len.and_then(|total| total.checked_add(n)),
                Length::Nonempty | Length::AtLeast(_) | Length::Unknown => total_len = None,
            }
        }
        let length = if args
            .iter()
            .any(|a| matches!(a.value, Expr::Unknown(_) | Expr::Missing(_)))
        {
            Length::Unknown
        } else {
            match total_len {
                Some(total) => Length::Known(total),
                None => Length::lower_bound(min_total),
            }
        };
        let mut result = RType::new(mode, length);
        // A fully observed unclassed numeric concatenation keeps its value
        // proof (excluding logical inputs whose numeric bounds are not tracked).
        if matches!(mode, Mode::Integer | Mode::Double)
            && arg_types.iter().all(|t| {
                matches!(t.mode, Mode::Integer | Mode::Double) && t.value_facts().all_values_known
            })
            && arg_types
                .iter()
                .all(|t| !t.class().is_unknown() && !t.class().has_known_class())
        {
            result.set_value_facts(
                arg_types
                    .iter()
                    .map(|t| t.value_facts())
                    .reduce(ry_core::types::ValueFacts::merge_vector)
                    .unwrap_or_default(),
            );
        } else if mode == Mode::Logical
            && arg_types
                .iter()
                .all(|t| !t.class().is_unknown() && !t.class().has_known_class())
        {
            if arg_types.iter().all(|t| t.value_facts().all_values_known) {
                result.set_value_facts(
                    arg_types
                        .iter()
                        .map(|t| t.value_facts())
                        .reduce(ry_core::types::ValueFacts::merge_vector)
                        .unwrap_or_default(),
                );
            } else {
                let mut facts = result.value_facts();
                if arg_types.iter().any(|t| t.value_facts().prior_na) {
                    facts.prior_na = true;
                }
                if arg_types
                    .iter()
                    .any(|t| t.value_facts().new_na != ry_core::types::NewNaProvenance::None)
                {
                    facts.new_na = ry_core::types::NewNaProvenance::Possible;
                }
                result.set_value_facts(facts);
            }
        }
        if mode == Mode::Character
            && !args.iter().any(|a| {
                matches!(a.value, Expr::Unknown(_) | Expr::Missing(_))
                    || matches!(&a.value, Expr::Ident { name, .. } if semantic_argument_name(name) == "...")
                    || matches!(a.name.as_deref(), Some("recursive" | "use.names"))
            })
            && arg_types.iter().all(|t| {
                !t.class().is_unknown()
                    && !t.class().has_known_class()
                    && (t.mode == Mode::Null
                        || (t.mode == Mode::Character
                            && t.string_values().is_some()
                            && !t.value_facts().prior_na
                            && t.value_facts().new_na == ry_core::types::NewNaProvenance::None))
            })
        {
            let values: Vec<&str> = arg_types
                .iter()
                .filter_map(|t| t.string_values())
                .flatten()
                .map(std::sync::Arc::as_ref)
                .collect();
            if !values.is_empty() {
                result = result.with_string_values(values);
            }
        }
        if mode.is_unknown() {
            result.with_class(ClassVector::unknown())
        } else {
            result
        }
    }

    /// Infer the type of `list(...)`: a list whose length equals the
    /// argument count, plus a column schema from named args (positional
    /// args get R's auto-generated `[[i]]` names). The schema is built
    /// even when only some args are named, mirroring R's
    /// `list(a = 1, "x")` producing names `c("a", "2")`; it is what
    /// powers `df$col` / `df[["col"]]` resolution downstream.
    pub(crate) fn infer_list(&mut self, arg_types: &[RType], args: &[Arg]) -> RType {
        // `...` expands to however many arguments the caller supplied,
        // including none, so only the other arguments are counted (#864).
        let fixed = args
            .iter()
            .filter(|arg| !self.is_forwarded_dots(arg))
            .count();
        let length = if args.iter().any(|arg| self.is_forwarded_dots(arg)) {
            Length::lower_bound(fixed)
        } else {
            Length::Known(arg_types.len())
        };
        let base = RType::new(Mode::List, length);
        let mut schema = build_named_schema(arg_types, args).unwrap_or(ColumnSchema {
            columns: Vec::new(),
            complete: true,
            locally_constructed: true,
        });
        schema.locally_constructed = true;
        // `...` (and parser-opaque splice forms) can contribute arbitrary
        // fields at runtime. An explicit canonical `[[N]]` name collides with
        // synthetic positional keys (`[[1]]`). Preserve fields we can see, but
        // never treat the result as a closed record.
        if args.iter().any(|arg| {
            self.is_forwarded_dots(arg)
                || matches!(&arg.value, Expr::Unknown(_) | Expr::Missing(_))
                || arg
                    .name
                    .as_deref()
                    .is_some_and(is_synthesized_list_slot_name)
        }) {
            schema.complete = false;
        }
        base.with_columns(Arc::new(schema))
    }

    // Infer the result type of `vector(mode, length)`: pin the mode and
    // length from literal arguments when possible.
    pub(crate) fn infer_vector(&self, args: &[Arg]) -> RType {
        let bindings = match_arguments(&["mode", "length"], args);
        let mode_expr = bindings.arg_for_param(0).map(|index| &args[index].value);
        let mode = match mode_expr {
            Some(Expr::String(mode, _)) => match mode.as_str() {
                "logical" => Mode::Logical,
                "integer" => Mode::Integer,
                "numeric" | "double" => Mode::Double,
                "complex" => Mode::Complex,
                "character" => Mode::Character,
                "raw" => Mode::Raw,
                "list" | "expression" => Mode::List,
                _ => Mode::Opaque,
            },
            None => Mode::Logical,
            _ => Mode::Opaque,
        };

        let length =
            size_argument_length(bindings.arg_for_param(1).map(|index| &args[index].value), 0);

        RType::new(mode, length)
    }

    /// Infer `rep(x, times, length.out, each)`: length is
    /// `length(x) * times * each` with unsupplied counts defaulting to 1,
    /// keeping `x`'s mode, class, and schema. A literal `length.out` wins
    /// over both counts, as in R. Arguments bind with R's exact, partial,
    /// then positional matching (`rep(x, 2, 3)` is `length.out = 3`,
    /// `rep(x, len = 3)` too). Counts are read from the raw AST, not the
    /// inferred `RType`, because the type lattice discards the runtime
    /// value (a supplied non-literal means `Length::Unknown`).
    pub(crate) fn infer_rep(&self, args: &[Arg], arg_types: &[RType]) -> RType {
        let matched = match_arguments(&["x", "times", "length.out", "each"], args);
        let mut x_type = matched
            .arg_for_param(0)
            .and_then(|i| arg_types.get(i).cloned())
            .unwrap_or(RType::unknown());
        // Repeating a list changes element positions and duplicates entries, so
        // the input's exact column schema no longer describes the result.
        if x_type.mode == Mode::List && !x_type.class().contains("data.frame") {
            x_type.set_columns(None);
        }
        if !matched.is_one_to_one() {
            let value_facts = if x_type.length().may_be_empty() {
                ry_core::types::ValueFacts::default()
            } else {
                x_type.value_facts()
            };
            return x_type
                .with_length(Length::Unknown)
                .with_value_facts(value_facts);
        }
        let count_arg = |param| {
            matched
                .arg_for_param(param)
                .map(|i| extract_literal_int(&args[i].value))
        };
        // R ignores `length.out = NA`; any other supplied `length.out`
        // fixes the length on its own. A zero-length atomic `x` pads with
        // `NA`, but `NULL` stays `NULL`, so only a proven non-NULL vector
        // takes the requested length.
        let length_out = matched
            .arg_for_param(2)
            .filter(|&i| !matches!(args[i].value, Expr::Na(..)));
        if let Some(i) = length_out {
            let length = match extract_literal_int(&args[i].value) {
                Some(n) if n >= 0 && x_type.mode == Mode::Null => x_type.length(),
                Some(n) if n >= 0 && (x_type.mode.is_atomic() || x_type.mode == Mode::List) => {
                    match n {
                        0 => Length::Zero,
                        1 => Length::One,
                        n => Length::Known(n as usize),
                    }
                }
                _ => Length::Unknown,
            };
            // Padding a possibly empty vector to a non-zero length introduces `NA`,
            // so any proven non-NA facts on `x_type` no longer hold.
            let value_facts = if x_type.length().may_be_empty()
                && !matches!(length, Length::Zero | Length::Known(0))
            {
                ry_core::types::ValueFacts::default()
            } else {
                x_type.value_facts()
            };
            return x_type.with_length(length).with_value_facts(value_facts);
        }
        // Track `times` / `each` as `Option<Option<i64>>`:
        //   * outer None      -> not supplied (use default 1)
        //   * outer Some(None) -> supplied but non-literal (Unknown)
        //   * outer Some(Some(n)) -> supplied literal value n
        let times = count_arg(1);
        let each = count_arg(3);
        // Resolve `times` and `each` through the shared count resolver.
        // Unsupplied -> 1; a non-literal or negative literal -> the length is
        // unknown (R errors or recycles in ways we can't model, so we stay
        // conservative rather than pin a wrong length).
        let Some(times_n) = rep_count(times) else {
            return x_type.with_length(Length::Unknown);
        };
        let Some(each_n) = rep_count(each) else {
            return x_type.with_length(Length::Unknown);
        };
        // Compute the total length, normalizing so we never emit
        // `Length::Known(0)` (which violates the `Known(n > 1)`
        // invariant) or `Length::Known(1)` (use `Length::One` instead).
        // A zero total (e.g. `rep(x, times = 0)`) becomes `Length::Zero`.
        let length = match x_type.length() {
            Length::Zero => Length::Zero,
            Length::One => {
                let total = times_n.saturating_mul(each_n);
                match total {
                    0 => Length::Zero,
                    1 => Length::One,
                    n => Length::Known(n),
                }
            }
            Length::Known(xn) => {
                let total = xn.saturating_mul(times_n).saturating_mul(each_n);
                match total {
                    0 => Length::Zero,
                    1 => Length::One,
                    n => Length::Known(n),
                }
            }
            // Repetition scales a proven lower bound unless a count of
            // zero empties the result (unknown counts returned early).
            Length::AtLeast(xn) => {
                let total = xn.saturating_mul(times_n).saturating_mul(each_n);
                if total == 0 {
                    Length::Zero
                } else {
                    Length::lower_bound(total)
                }
            }
            Length::Nonempty => {
                if times_n > 0 && each_n > 0 {
                    Length::Nonempty
                } else {
                    Length::Zero
                }
            }
            Length::Unknown => Length::Unknown,
        };
        x_type.with_length(length)
    }

    /// Infer the result type of `seq(from, to, by)` / `seq.int(...)`.
    /// Literal forms pin the length exactly: `|to - from| / |by| + 1`
    /// (R rounds to the nearest whole step in range), `length.out = n`
    /// when supplied (it wins over `by`, as R documents), or
    /// `|to - from| + 1` when `by` is absent (R defaults it to +/-1).
    /// Otherwise the length is `Length::Unknown`. The mode depends on
    /// values (see [`seq_call_mode`]); one the checker cannot prove is
    /// `integer | double`.
    pub(crate) fn infer_seq(&self, lookup_name: &str, args: &[Arg], arg_types: &[RType]) -> RType {
        // `seq.default`'s formals; `seq.int` takes the same ones. The
        // `SEQ_*` indices below point into this list.
        let bindings = match_arguments(
            &["from", "to", "by", "length.out", "along.with", "..."],
            args,
        );
        // An actual that `...` absorbs (a forwarded `...`, an extra
        // positional) can stand for any formal.
        if args.len() != arg_types.len() || bindings.param_for_arg.iter().any(Option::is_none) {
            return integer_or_double_type(Length::Unknown);
        }
        let literal = |formal: usize| {
            bindings
                .arg_for_param(formal)
                .map(|i| extract_literal_int(&args[i].value))
        };
        let from_val = literal(SEQ_FROM).flatten();
        let to_val = literal(SEQ_TO).flatten();
        let by_literal = literal(SEQ_BY);
        let lo_literal = literal(SEQ_LENGTH_OUT);
        let along_supplied = bindings.bound_params[SEQ_ALONG_WITH];

        // A supplied `length.out`, `by` or `along.with` that isn't a
        // literal leaves the length unknown. (`from`/`to` are handled
        // below: `extract_literal_int` returns None for them, which makes
        // the formula fall through to Unknown.)
        let length = if along_supplied
            || matches!(lo_literal, Some(None))
            || matches!(by_literal, Some(None))
        {
            Length::Unknown
        } else if let Some(Some(n)) = lo_literal {
            // `length.out` wins over `by` when both are present.
            if n >= 0 {
                Length::Known(n as usize)
            } else {
                Length::Unknown
            }
        } else if let (Some(f), Some(t)) = (from_val, to_val) {
            match by_literal.flatten() {
                // by == 0: R errors at runtime; model as Unknown.
                Some(0) => Length::Unknown,
                Some(b) => {
                    let diff = (t - f).unsigned_abs() as usize;
                    let step = b.unsigned_abs() as usize;
                    Length::Known(diff / step + 1)
                }
                // by not supplied: R defaults to +/-1.
                None => Length::Known((t - f).unsigned_abs() as usize + 1),
            }
        } else {
            Length::Unknown
        };
        let supplied = std::array::from_fn(|formal| {
            bindings
                .arg_for_param(formal)
                .map(|i| (&args[i].value, &arg_types[i]))
        });
        match seq_call_mode(lookup_name == "seq.int", supplied, lo_literal.flatten()) {
            NumericMode::Integer => RType::new(Mode::Integer, length),
            NumericMode::Double => RType::new(Mode::Double, length),
            NumericMode::IntegerOrDouble => integer_or_double_type(length),
            NumericMode::Unknown => RType::unknown(),
        }
    }
}

/// A slot result whose elements a `return_length` rule re-counts (`head`,
/// `unique`, set operations): mode and class carry over, but facts about the
/// whole value no longer hold, except that a nonempty selection from a fully
/// known, NA-free constant vector still holds exactly that value. A data
/// frame keeps its columns, and so its length, while the selection changes
/// its row count; any other record loses its shape, since its elements are
/// what was selected.
pub(crate) fn with_selected_elements(mut value: RType, length: Length) -> RType {
    let facts = value.value_facts();
    let constant = facts.all_values_known
        && !facts.prior_na
        && facts.new_na == ry_core::types::NewNaProvenance::None
        && facts.numeric_bounds.is_some_and(|(low, high)| low == high);
    if !(constant && matches!(length, Length::One | Length::Nonempty)) {
        value.set_value_facts(facts.for_subset());
    }
    if let Some(schema) = value.columns().cloned()
        && value.class().contains("data.frame")
    {
        let mut schema = (*schema).clone();
        for (_, column) in &mut schema.columns {
            column.set_length(Length::Unknown);
            let sub = column.value_facts().for_subset();
            column.set_value_facts(sub);
        }
        value.set_columns(Some(Arc::new(schema)));
    } else {
        value.set_columns(None);
        value.set_length(length);
    }
    value
}

/// Resolve a `rep` repetition count.
///
/// `None` (argument not supplied) is R's default of 1. A supplied non-literal
/// or negative literal has no count we can pin, so it yields `None` and the
/// caller reports an unknown length.
fn rep_count(value: Option<Option<i64>>) -> Option<usize> {
    match value {
        None => Some(1),
        Some(Some(n)) if n >= 0 => Some(n as usize),
        Some(_) => None,
    }
}

/// Indices of `seq.default`'s formals, as matched in [`Checker::infer_seq`].
const SEQ_FROM: usize = 0;
const SEQ_TO: usize = 1;
const SEQ_BY: usize = 2;
const SEQ_LENGTH_OUT: usize = 3;
const SEQ_ALONG_WITH: usize = 4;

/// The storage mode of a `seq()` / `seq.int()` call, following
/// `seq.default`:
///
/// - `seq(n)` is `1L:n` for a numeric scalar `n`, and `seq(from, to)` is
///   `from:to`, so both reuse the value-sensitive rule of `:`
///   ([`RType::seq`]): `seq(1, 10)` is integer, `seq(1.5, 10)` double.
/// - With `by`, the result keeps integer storage only when `from`, `to`
///   and `by` are all integer or logical (`seq(1, 10, by = 2)` is double).
///   `seq.int` also keeps it for whole doubles (`seq.int(1, 10, by = 1)`
///   is integer), so only `seq` proves double from double endpoints.
/// - `seq(length.out = n)` and `seq(along.with = x)` alone are
///   `seq_len()`. `seq` with a positive literal `length.out` and double
///   endpoints is double; `seq.int(1, 10, length.out = 4)` is integer.
///
/// Anything else depends on values the checker does not track.
fn seq_call_mode(
    seq_int: bool,
    supplied: [Option<(&Expr, &RType)>; SEQ_ALONG_WITH + 1],
    length_out: Option<i64>,
) -> NumericMode {
    let [from, to, by, length_out_arg, along_with] = supplied;
    let length_out_supplied = length_out_arg.is_some();
    let along_with = along_with.is_some();
    // `is.logint()` in `seq.default`: integer or logical storage that is
    // not an object.
    let logint = |(_, ty): (&Expr, &RType)| {
        matches!(ty.mode, Mode::Integer | Mode::Logical) && ty.class().is_classless()
    };
    let plain_double =
        |(_, ty): (&Expr, &RType)| ty.mode == Mode::Double && ty.class().is_classless();
    // `f1:f2` with two factor endpoints is their interaction, and inferred
    // classes are not proof that a value is no factor; a literal is.
    let literal = |(expr, _): (&Expr, &RType)| {
        matches!(
            expr,
            Expr::Integer(..) | Expr::Double(..) | Expr::Logical(..)
        )
    };
    let colon = |from: RType, to: RType, non_factor: bool| match from.seq(to, non_factor).mode {
        Mode::Integer => NumericMode::Integer,
        Mode::Double => NumericMode::Double,
        Mode::Union => NumericMode::IntegerOrDouble,
        _ => NumericMode::Unknown,
    };
    let one = RType::scalar(Mode::Integer);
    match (from, to, by, length_out_supplied, along_with) {
        (None, None, None, true, false) | (None, None, None, false, true) => NumericMode::Integer,
        (Some(from), None, None, false, false) => colon(one, from.1.clone(), true),
        (None, Some(to), None, false, false) => colon(one, to.1.clone(), true),
        (Some(from), Some(to), None, false, false) => {
            colon(from.1.clone(), to.1.clone(), literal(from) || literal(to))
        }
        (Some(from), Some(to), Some(by), false, false) => {
            if logint(from) && logint(to) && logint(by) {
                NumericMode::Integer
            } else if !seq_int && plain_double(from) && plain_double(to) {
                NumericMode::Double
            } else {
                NumericMode::IntegerOrDouble
            }
        }
        (from, to, None, true, false)
            if !seq_int
                && length_out.is_some_and(|n| n > 0)
                && (from.is_some() || to.is_some())
                && from.is_none_or(plain_double)
                && to.is_none_or(plain_double) =>
        {
            NumericMode::Double
        }
        _ => NumericMode::IntegerOrDouble,
    }
}

/// The storage mode a numeric result can take when R picks it from values
/// the checker may not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumericMode {
    Integer,
    Double,
    IntegerOrDouble,
    Unknown,
}

/// `integer | double` at `length`, for a result whose storage mode depends
/// on values the checker does not know.
fn integer_or_double_type(length: Length) -> RType {
    RType::union(Arc::from(vec![
        RType::new(Mode::Integer, length),
        RType::new(Mode::Double, length),
    ]))
}

/// R truncates numeric sizes towards zero; dynamic and invalid sizes stay unknown.
fn size_argument_length(value: Option<&Expr>, default: usize) -> Length {
    let number = match value {
        None => return json_length_to_length(Some(JsonLength::Known(default))),
        Some(Expr::Integer(n, _)) => *n as f64,
        Some(Expr::Double(n, _)) => *n,
        Some(Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr,
            ..
        }) => match expr.as_ref() {
            Expr::Integer(n, _) => -(*n as f64),
            Expr::Double(n, _) => -*n,
            _ => return Length::Unknown,
        },
        _ => return Length::Unknown,
    };
    if !number.is_finite() || number.trunc() < 0.0 || number >= usize::MAX as f64 {
        return Length::Unknown;
    }
    json_length_to_length(Some(JsonLength::Known(number.trunc() as usize)))
}
