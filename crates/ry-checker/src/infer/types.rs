//! Type compatibility, literal shapes, and typeshed conversion.

use super::*;

pub(crate) fn equality_list_leaf_type(value: &RType) -> Option<RType> {
    if !matches!(value.mode, Mode::List) {
        return None;
    }
    let Some(schema) = value.columns.as_ref() else {
        return Some(RType::new(Mode::Opaque, value.length));
    };
    if !schema.complete {
        return Some(RType::new(Mode::Opaque, value.length));
    }
    let all_atomic = schema.columns.iter().all(|(_, leaf)| {
        matches!(
            leaf.mode,
            Mode::Logical
                | Mode::Integer
                | Mode::Double
                | Mode::Complex
                | Mode::Character
                | Mode::Raw
                | Mode::Null
        )
    });
    if !all_atomic {
        None
    } else if let Some(leaf) = schema.homogeneous_element_type() {
        Some(RType::new(leaf.mode, value.length))
    } else {
        Some(RType::new(Mode::Opaque, value.length))
    }
}

/// Wrappers that forward their first argument to an FFI primitive, so it is
/// a native routine symbol under the same convention. Unlike the primitives
/// these are ordinary R functions a user could redefine, so callers gate
/// them on `useDynLib(..., .registration = TRUE)` being declared.
///
/// `call_with_cleanup` is the cleancall wrapper vendored by purrr, cli and
/// rlang: `call_with_cleanup(map_impl, environment(), ...)`.
pub(crate) fn is_registered_ffi_wrapper(name: &str) -> bool {
    matches!(name, "call_with_cleanup")
}

/// Whether mode information permits a typed callback result. Numeric
/// conversions depend on values; opaque and union modes remain uncertain.
/// NULL's incompatibility is established separately by its zero length.
pub(crate) fn modes_compatible(mode: &Mode, target: &Mode) -> bool {
    if mode.is_unknown_or_non_vector() || matches!(mode, Mode::Union | Mode::Null) {
        return true;
    }
    match target {
        Mode::Double | Mode::Integer | Mode::Logical => numeric_family(*mode),
        Mode::Character => matches!(mode, Mode::Character),
        _ => true,
    }
}

/// Logical, integer, and double values can convert compatibly, depending
/// on their values. Mode-only checks cannot rule these conversions out.
/// Complex values are excluded because conversion can discard imaginary parts.
fn numeric_family(mode: Mode) -> bool {
    matches!(mode, Mode::Double | Mode::Integer | Mode::Logical)
}

/// Every storage mode a type may hold, unions flattened recursively.
/// Opaque participates as an ordinary mode (the permissive view used by
/// `types_intersect`); a union without a member list -- a state
/// `RType::union`'s contract forbids -- yields none.
pub(super) fn modes_of(ty: &RType) -> Vec<Mode> {
    match ty.mode {
        Mode::Union => ty
            .members
            .as_ref()
            .map(|members| members.iter().flat_map(modes_of).collect())
            .unwrap_or_default(),
        mode => vec![mode],
    }
}

/// `modes_of` restricted to fully knowable sets: `None` when the type,
/// any union member at any depth, or a member-less union is opaque.
/// `None` is a proof barrier -- callers treat it as "cannot decide",
/// never as evidence of a mismatch.
fn mode_set(ty: &RType) -> Option<Vec<Mode>> {
    let modes = modes_of(ty);
    (!modes.is_empty() && !modes.iter().any(|mode| mode.is_unknown_or_non_vector()))
        .then_some(modes)
}

/// Return the R source symbol for a binary operator, for use in
/// diagnostic messages.
pub(crate) fn op_symbol(op: BinOpKind) -> &'static str {
    match op {
        BinOpKind::Add => "+",
        BinOpKind::Sub => "-",
        BinOpKind::Mul => "*",
        BinOpKind::Div => "/",
        BinOpKind::Pow => "^",
        BinOpKind::Mod => "%%",
        BinOpKind::IDiv => "%/%",
        BinOpKind::Colon => ":",
        BinOpKind::Lt => "<",
        BinOpKind::Le => "<=",
        BinOpKind::Gt => ">",
        BinOpKind::Ge => ">=",
        BinOpKind::Eq => "==",
        BinOpKind::Ne => "!=",
        BinOpKind::And => "&",
        BinOpKind::AndAnd => "&&",
        BinOpKind::Or => "|",
        BinOpKind::OrOr => "||",
        BinOpKind::In => "%in%",
        BinOpKind::Assign => "<-",
        BinOpKind::SuperAssign => "<<-",
        BinOpKind::PipeForward => "%>%",
        BinOpKind::PipeNative => "|>",
        BinOpKind::PipeTee => "%T>%",
        BinOpKind::PipeAssign => "%<>%",
    }
}

pub(crate) fn op_backticked(op: BinOpKind) -> &'static str {
    match op {
        BinOpKind::Add => "`+`",
        BinOpKind::Sub => "`-`",
        BinOpKind::Mul => "`*`",
        BinOpKind::Div => "`/`",
        BinOpKind::Pow => "`^`",
        BinOpKind::Mod => "`%%`",
        BinOpKind::IDiv => "`%/%`",
        BinOpKind::Colon => "`:`",
        BinOpKind::Lt => "`<`",
        BinOpKind::Le => "`<=`",
        BinOpKind::Gt => "`>`",
        BinOpKind::Ge => "`>=`",
        BinOpKind::Eq => "`==`",
        BinOpKind::Ne => "`!=`",
        BinOpKind::And => "`&`",
        BinOpKind::AndAnd => "`&&`",
        BinOpKind::Or => "`|`",
        BinOpKind::OrOr => "`||`",
        BinOpKind::In => "`%in%`",
        BinOpKind::Assign => "`<-`",
        BinOpKind::SuperAssign => "`<<-`",
        BinOpKind::PipeForward => "`%>%`",
        BinOpKind::PipeNative => "`|>`",
        BinOpKind::PipeTee => "`%T>%`",
        BinOpKind::PipeAssign => "`%<>%`",
    }
}

pub(crate) fn unary_op_backticked(op: UnaryOpKind) -> &'static str {
    match op {
        UnaryOpKind::Neg => "`-`",
        UnaryOpKind::Pos => "`+`",
        UnaryOpKind::Not => "`!`",
    }
}

/// Whether `expr` is a scalar literal constant: R evaluates it without
/// running code or reading a binding.
pub(crate) fn is_scalar_literal(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Logical(..)
            | Expr::Integer(..)
            | Expr::Double(..)
            | Expr::String(..)
            | Expr::Null(..)
            | Expr::Na(..)
    )
}

/// Whether `expr` is an integer or double literal.
pub(crate) fn is_numeric_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Integer(..) | Expr::Double(..))
}

/// Whether `op` is one of R's six comparison operators.
pub(crate) fn is_comparison(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::Lt
            | BinOpKind::Le
            | BinOpKind::Gt
            | BinOpKind::Ge
            | BinOpKind::Eq
            | BinOpKind::Ne
    )
}

/// Whether two narrowing types have a representable mode intersection.
/// This deliberately ignores length and class metadata: a guard such as
/// `is.list(x)` is about storage mode, and a default value's length/class
/// says nothing about values supplied by callers.
pub(super) fn types_intersect(left: &RType, right: &RType) -> bool {
    let left = modes_of(left);
    let right = modes_of(right);
    left.iter().any(|mode| right.contains(mode))
}

/// Result of trying to read a class literal from a `class = ...`
/// argument of `structure(...)`. `Unknown` covers dynamic expressions
/// (`class = my_var`, `class = some_call()`) which we cannot resolve at
/// compile time.
pub(crate) enum ClassLiteral {
    /// A single string literal, e.g. `class = "foo"`.
    Single(String),
    /// A `c(...)` of string literals, e.g. `class = c("foo", "bar")`.
    /// Non-string elements cause the whole vector to be reported as
    /// `Unknown` (R would coerce at runtime, but we play it safe).
    Multi(Vec<String>),
    /// Anything we can't statically read.
    Unknown,
}

/// Read a class literal from the `class = ...` argument of `structure`.
/// Recognizes `"foo"`, `c("foo")`, and `c("a", "b", ...)`. Mixed-type
/// vectors, non-literal values, and anything else become `Unknown`
/// rather than producing a wrong class.
pub(crate) fn parse_class_literal(e: &Expr) -> ClassLiteral {
    match e {
        Expr::String(s, _) => ClassLiteral::Single(s.clone()),
        Expr::Call { func, args, .. } => {
            if let Expr::Ident { name, .. } = func.as_ref() {
                if name == "c" {
                    let mut names: Vec<String> = Vec::new();
                    for a in args {
                        match &a.value {
                            Expr::String(s, _) => names.push(s.clone()),
                            _ => return ClassLiteral::Unknown,
                        }
                    }
                    if names.is_empty() {
                        return ClassLiteral::Unknown;
                    }
                    return ClassLiteral::Multi(names);
                }
            }
            ClassLiteral::Unknown
        }
        _ => ClassLiteral::Unknown,
    }
}

/// Whether `ty` (or any member of a union) represents a `factor` (integer
/// storage with `"factor"` in its class vector). Many non-generic R string
/// functions (`toupper`, `grep`, `gsub`, `substr`, `paste`) coerce factors
/// via `as.character()`, so ordinary argument-mode checking treats factors
/// as compatible with `character`; strict runtime assertions (`standalone_check_provably_rejects`)
/// keep exact mode checks because `rlang::check_string(factor("a"))` errors.
fn has_factor_member(ty: &RType) -> bool {
    if ty.mode == Mode::Union {
        ty.members
            .as_deref()
            .is_some_and(|members| members.iter().any(has_factor_member))
    } else {
        ty.mode == Mode::Integer && ty.class.contains("factor")
    }
}

pub(crate) fn types_provably_incompatible(actual: &RType, expected: &RType) -> bool {
    let Some(actual_modes) = mode_set(actual) else {
        return false;
    };
    let Some(expected_modes) = mode_set(expected) else {
        return false;
    };
    if expected_modes.contains(&Mode::Character) && has_factor_member(actual) {
        return false;
    }
    !actual_modes.iter().any(|actual_mode| {
        expected_modes
            .iter()
            .any(|expected_mode| compatible_mode_pair(*actual_mode, *expected_mode))
    })
}

/// Whether every value represented by `actual` is rejected by a standalone
/// checker accepting `expected`. Unlike ordinary argument compatibility,
/// standalone checks are exact assertions: their length and class constraints
/// are runtime preconditions, and numeric modes are not interchangeable.
pub(crate) fn standalone_check_provably_rejects(actual: &RType, expected: &RType) -> bool {
    /// `modes_of`'s walk keeping full `RType`s: standalone assertions
    /// are exact, so each member's length and class are preconditions
    /// too. A member-less union degrades to the union itself.
    fn members(rtype: &RType) -> Vec<&RType> {
        if rtype.mode == Mode::Union {
            match rtype.members.as_deref() {
                Some(union_members) => union_members.iter().flat_map(|m| members(m)).collect(),
                None => vec![rtype],
            }
        } else {
            vec![rtype]
        }
    }

    fn length_bounds(length: Length) -> (usize, Option<usize>) {
        match length {
            Length::Zero => (0, Some(0)),
            Length::One => (1, Some(1)),
            Length::Known(n) => (n, Some(n)),
            Length::Nonempty => (1, None),
            Length::AtLeast(n) => (n, None),
            Length::Unknown => (0, None),
        }
    }

    fn lengths_overlap(actual: Length, expected: Length) -> bool {
        let (min_a, max_a) = length_bounds(actual);
        let (min_b, max_b) = length_bounds(expected);
        max_b.is_none_or(|upper| min_a <= upper) && max_a.is_none_or(|upper| min_b <= upper)
    }

    fn classes_overlap(actual: &RType, expected: &RType) -> bool {
        if !expected.class.has_known_class() {
            return true;
        }
        if actual.class.is_unknown() {
            return true;
        }
        if actual.class.is_classless() {
            return false;
        }
        let expected_names: Vec<&str> = expected.class.as_names().collect();
        match expected.class.openness {
            ry_core::types::ClassOpenness::Exact if !expected.class.guarded => {
                actual.class.satisfies_exact(&expected_names) != Some(false)
            }
            ry_core::types::ClassOpenness::Prefix => {
                actual.class.satisfies_prefix(&expected_names) != Some(false)
            }
            ry_core::types::ClassOpenness::Contains => {
                if actual.class.is_exact() {
                    expected_names
                        .iter()
                        .all(|name| actual.class.contains(name))
                } else {
                    actual.class.len > 0
                }
            }
            ry_core::types::ClassOpenness::Exact => {
                expected_names
                    .iter()
                    .any(|name| actual.class.contains(name))
                    || (!actual.class.is_exact() && actual.class.len > 0)
            }
        }
    }

    fn enum_values_overlap(actual: &RType, expected: &RType) -> bool {
        let (Some(actuals), Some(allowed)) = (actual.string_values(), expected.string_values())
        else {
            return true;
        };
        if actual.length.min_possible() == 0 {
            return true;
        }
        actuals.iter().any(|v| allowed.contains(v))
    }

    fn shapes_overlap(actual: &RType, expected: &RType) -> bool {
        let modes_overlap = actual.mode.is_unknown_or_non_vector()
            || expected.mode.is_unknown_or_non_vector()
            || actual.mode == expected.mode;
        modes_overlap
            && lengths_overlap(actual.length, expected.length)
            && classes_overlap(actual, expected)
            && enum_values_overlap(actual, expected)
    }

    !members(actual).into_iter().any(|actual| {
        members(expected)
            .into_iter()
            .any(|expected| shapes_overlap(actual, expected))
    })
}

fn compatible_mode_pair(actual: Mode, expected: Mode) -> bool {
    actual == expected || (numeric_family(actual) && numeric_family(expected))
}

pub(crate) fn expected_type_label(expected: &RType) -> String {
    let Some(modes) = mode_set(expected) else {
        return "unknown".to_string();
    };
    // "numeric" is message wording, not a coercion promise: it covers
    // the wider logical..complex ladder R's own docs call numeric (see
    // `numeric_family`).
    if modes.len() >= 3
        && modes
            .iter()
            .all(|mode| numeric_family(*mode) || matches!(mode, Mode::Complex))
    {
        return "numeric".to_string();
    }
    modes
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" or ")
}

/// If `e` is a literal expression (`42`, `"x"`, `TRUE`, `NULL`, `NA`),
/// return the mode that calling it would error with.
/// Non-literal callees return `None` so the caller stays silent.
pub(crate) fn literal_callee_mode(e: &Expr) -> Option<Mode> {
    let t = infer_literal_default(e);
    (!t.mode.is_unknown()).then_some(t.mode)
}

/// Compute the longest known length among a slice of argument types.
/// Used by `paste` / `paste0` / `sprintf` / `data.frame` which recycle
/// shorter inputs to the longest argument length. Tracks exact interval
/// bounds `[min, max]` so zero-length inputs stay zero and known lower
/// bounds survive `Unknown` / `Nonempty` peers (#923).
pub(crate) fn longest_arg_length(arg_types: &[RType]) -> Length {
    if arg_types.is_empty() {
        return Length::Zero;
    }
    let mut min_len: usize = 0;
    let mut max_len: Option<usize> = Some(0);
    for t in arg_types {
        let (lo, hi) = match t.length {
            Length::Zero => (0, Some(0)),
            Length::One => (1, Some(1)),
            Length::Known(n) => (n, Some(n)),
            Length::Nonempty => (1, None),
            Length::AtLeast(n) => (n, None),
            Length::Unknown => (0, None),
        };
        min_len = min_len.max(lo);
        max_len = match (max_len, hi) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
    }
    match (min_len, max_len) {
        (0, Some(0)) => Length::Zero,
        (1, Some(1)) => Length::One,
        (n, Some(m)) if n == m => Length::Known(n),
        (0, None) => Length::Unknown,
        (1, None) => Length::Nonempty,
        (n, None) => Length::AtLeast(n),
        (n, Some(_)) => Length::AtLeast(n),
    }
}

/// Build a `ColumnSchema` from a `list(...)` / `data.frame(...)` argument
/// list. Each named arg becomes a column keyed by its name; positional
/// args get R's auto-generated `[[i]]` names (1-indexed). Returns `None`
/// if there are no args at all (an empty list has no useful schema).
///
/// The arg-type vector and the arg list must be the same length; if they
/// differ (which shouldn't happen but we guard anyway) we zip by the
/// shorter one to avoid index panics.
pub(crate) fn build_named_schema(arg_types: &[RType], args: &[Arg]) -> Option<ColumnSchema> {
    if args.is_empty() {
        return None;
    }
    let mut positional = 0usize;
    let mut columns: Vec<(String, RType)> = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        let ty = arg_types.get(i).cloned().unwrap_or(RType::unknown());
        let name = match a.name.as_deref() {
            Some(n) if !n.is_empty() => n.to_owned(),
            _ => {
                // R auto-generates `[[1]]`, `[[2]], ... for unnamed list
                // elements. We count only unnamed slots (named args do
                // not consume positional indices in R's `list()`, but
                // they do in `data.frame()`; for v1 we use a simple
                // running counter over all args, which matches the
                // common case and avoids surprising schema gaps).
                positional += 1;
                format!("[[{}]]", positional)
            }
        };
        columns.push((name, ty));
    }
    Some(ColumnSchema {
        columns,
        complete: true,
        locally_constructed: false,
    })
}

#[inline]
pub(crate) fn is_quoted_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 2
        && matches!(
            (bytes[0], bytes[bytes.len() - 1]),
            (b'"', b'"') | (b'\'', b'\'') | (b'`', b'`')
        )
}

#[inline]
pub(crate) fn semantic_argument_name(name: &str) -> &str {
    if is_quoted_name(name) {
        &name[1..name.len() - 1]
    } else {
        name
    }
}

/// Format `{quote}{name}{quote}` into a stack buffer for ordinary-length names
/// so hot lookup probes avoid heap allocation.
#[inline]
pub(crate) fn with_quoted<R>(quote: u8, name: &str, f: impl FnOnce(&str) -> R) -> R {
    let len = name.len();
    if len + 2 <= 64 {
        let mut buf = [0u8; 64];
        buf[0] = quote;
        buf[1..1 + len].copy_from_slice(name.as_bytes());
        buf[1 + len] = quote;
        let quoted = std::str::from_utf8(&buf[..len + 2]).expect("ASCII quote around UTF-8");
        f(quoted)
    } else {
        let mut owned = String::with_capacity(len + 2);
        owned.push(quote as char);
        owned.push_str(name);
        owned.push(quote as char);
        f(&owned)
    }
}

/// Whether an argument's closed string-literal set (`enum`) is provably
/// disjoint from a stub parameter's allowed enum values (#818).
pub(crate) fn enum_argument_provably_invalid(
    actual: &RType,
    expected: &RType,
) -> Option<(String, String)> {
    let allowed = expected.string_values()?;
    if allowed.is_empty() {
        return None;
    }
    fn collect_actual_strings<'a>(ty: &'a RType, out: &mut Vec<&'a str>) -> bool {
        if ty.mode == Mode::Union {
            let Some(members) = ty.members.as_deref() else {
                return false;
            };
            return !members.is_empty() && members.iter().all(|m| collect_actual_strings(m, out));
        }
        if ty.mode != Mode::Character || ty.class.has_known_class() || ty.length.min_possible() == 0
        {
            return false;
        }
        let Some(vals) = ty.string_values() else {
            return false;
        };
        if vals.is_empty() {
            return false;
        }
        out.extend(vals.iter().map(AsRef::as_ref));
        true
    }
    let mut actual_vals = Vec::new();
    if !collect_actual_strings(actual, &mut actual_vals) {
        return None;
    }
    if actual_vals
        .iter()
        .any(|val| allowed.iter().any(|ok| ok.as_ref() == *val))
    {
        return None;
    }
    actual_vals.sort_unstable();
    actual_vals.dedup();
    let actual_label = if actual_vals.len() == 1 {
        format!("{:?}", actual_vals[0])
    } else {
        format!(
            "one of {}",
            actual_vals
                .iter()
                .map(|v| format!("{v:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let allowed_label = allowed
        .iter()
        .map(|v| format!("{:?}", v.as_ref()))
        .collect::<Vec<_>>()
        .join(", ");
    Some((actual_label, allowed_label))
}

/// Convert a dataset type and its immediate column types from the typeshed.
pub(crate) fn json_rtype_to_rtype(jt: &JsonRType) -> RType {
    let base = json_rtype_scalar(jt);
    if jt.columns.is_empty() {
        return base;
    }
    // Build the column schema. We recurse via a single-level helper so
    // a dataset's `columns.<col>.columns` (which is empty in practice)
    // does not trigger further nesting.
    let cols: Vec<(String, RType)> = jt
        .columns
        .iter()
        .map(|(name, child)| (name.clone(), json_rtype_scalar(child)))
        .collect();
    let schema = Arc::new(ColumnSchema {
        columns: cols,
        complete: true,
        locally_constructed: false,
    });
    base.with_columns(schema)
}

/// Map a parsed `JsonLength` to the checker's `Length`. Literal lengths
/// map exactly; every arg-derived spec (`arg0`, `longest_arg`, ...) and a
/// missing spec map to `Length::Unknown`, so callers that resolve those
/// specs contextually must do so before falling back to this.
pub(crate) fn json_length_to_length(spec: Option<JsonLength>) -> Length {
    match spec {
        Some(JsonLength::Known(0)) => Length::Zero,
        Some(JsonLength::Known(1)) => Length::One,
        Some(JsonLength::Known(value)) => Length::Known(value),
        _ => Length::Unknown,
    }
}

pub(crate) fn json_rtype_scalar(jt: &JsonRType) -> RType {
    json_rtype_with_length(jt, json_length_to_length(JsonLength::parse(&jt.length)))
}

/// `json_rtype_scalar` with a length the caller already resolved, such as
/// a call's `arg0` length; a union gives it to every member.
pub(crate) fn json_rtype_with_length(jt: &JsonRType, length: Length) -> RType {
    let scalar = |mode: Mode| {
        let class = if !jt.class.is_empty() {
            let refs: Vec<_> = jt.class.iter().map(String::as_str).collect();
            let base = ClassVector::from_slice(&refs);
            match jt.class_openness {
                Some(ry_typeshed::JsonClassOpenness::Exact) if jt.class.len() <= 4 => {
                    base.with_openness(ry_core::types::ClassOpenness::Exact)
                }
                Some(
                    ry_typeshed::JsonClassOpenness::Exact | ry_typeshed::JsonClassOpenness::Prefix,
                ) => base.with_openness(ry_core::types::ClassOpenness::Prefix),
                Some(ry_typeshed::JsonClassOpenness::Contains) => {
                    base.with_openness(ry_core::types::ClassOpenness::Contains)
                }
                None => base,
            }
        } else if mode.is_unknown() {
            ClassVector::unknown()
        } else {
            ClassVector::empty()
        };
        let mut rtype = RType::new(mode, length).with_class(class);
        if mode == Mode::Character && !jt.enum_values.is_empty() {
            rtype = rtype.with_string_values(jt.enum_values.iter().map(String::as_str));
        }
        rtype
    };
    if matches!(JsonMode::parse(&jt.mode), Some(JsonMode::Union)) {
        let members: Vec<_> = jt
            .members
            .iter()
            .filter_map(|member| concrete_json_mode(member))
            .map(scalar)
            .collect();
        if members.is_empty() {
            RType::unknown()
        } else {
            RType::union(Arc::from(members))
        }
    } else {
        scalar(concrete_json_mode(&jt.mode).unwrap_or(Mode::Opaque))
    }
}

/// Map a typeshed mode string to the concrete `Mode` it names. Returns
/// `None` for `union`, the compound arg-derived specs, and unrecognized
/// strings; callers decide their own fallback for those.
pub(crate) fn concrete_json_mode(mode: &str) -> Option<Mode> {
    Some(match JsonMode::parse(mode)? {
        JsonMode::Logical => Mode::Logical,
        JsonMode::Integer => Mode::Integer,
        JsonMode::Double => Mode::Double,
        JsonMode::Character => Mode::Character,
        JsonMode::Complex => Mode::Complex,
        JsonMode::Raw => Mode::Raw,
        JsonMode::List => Mode::List,
        JsonMode::Null => Mode::Null,
        JsonMode::Function => Mode::Function,
        JsonMode::Opaque => Mode::Opaque,
        _ => return None,
    })
}
