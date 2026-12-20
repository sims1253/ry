use super::*;

mod sequence;
mod superassign;
mod table;
#[cfg(test)]
mod tests;

pub(crate) use sequence::{extract_literal_int, is_non_negative_scalar_index};
use sequence::{literal_negative_exclusion_length, positive_numeric_index};
#[cfg(test)]
pub(crate) use superassign::{NSE_SYMBOL_FNS, SuperassignmentWrites};
pub(crate) use superassign::{
    assigned_names_in_body, dispatchable_null_operand, infer_literal_default,
    insert_s3_dispatch_context, is_nse_symbol_fn, is_operator_generic, is_operator_symbol,
    is_return_call, known_null_arithmetic_operand, nested_superassignment_writes, span_of,
    superassignment_writes, superassignment_writes_in_expr,
};
use table::{merge_subscript_assignments, table_index_receiver};

fn atomic_mode(member: &RType) -> bool {
    member.mode.is_atomic() && member.columns.is_none()
}

/// The conservative `$`/`[[` fallback when no schema resolves the access:
/// for list-like bases return opaque since the element type is unknowable;
/// for other types return a length-1 value of the base mode. A union base
/// would build a malformed union, so it degrades to opaque.
fn conservative_element_type(bt: &RType) -> RType {
    if bt.mode.is_unknown_or_non_vector()
        || matches!(bt.mode, Mode::List | Mode::Function | Mode::Union)
    {
        RType::unknown()
    } else {
        RType::new(bt.mode, Length::One)
    }
}

/// The type a schema proves for a `[[` element it does not record: the
/// common element type, when the schema lists every element or summarizes
/// them by position (an `lapply()` result of unknown length). Named fields
/// written to an opaque value or environment say nothing about the other
/// elements (#689).
fn unrecorded_element_type(schema: &ColumnSchema) -> Option<RType> {
    if schema.complete || schema.is_positional() {
        schema.homogeneous_element_type()
    } else {
        None
    }
}

pub(super) fn dollar_receiver_is_definitely_atomic(receiver: &RType) -> bool {
    match receiver.mode {
        Mode::Union => receiver
            .members
            .as_ref()
            .is_some_and(|members| !members.is_empty() && members.iter().all(atomic_mode)),
        _ => atomic_mode(receiver),
    }
}

pub(super) fn dollar_atomic_receiver_may_dispatch(receiver: &RType) -> bool {
    if receiver.mode == Mode::Union {
        // structure() can attach the dispatch class to the union itself.
        return receiver.class != ClassVector::empty()
            || receiver
                .members
                .as_ref()
                .is_some_and(|members| members.iter().any(dollar_atomic_receiver_may_dispatch));
    }
    atomic_mode(receiver) && receiver.class != ClassVector::empty()
}

/// A human-readable description of the receiver's mode(s) for the RY061
/// message. For a single type this is just the mode name; for a union
/// the member modes are listed so the user can see which types combined.
pub(super) fn dollar_receiver_mode_description(receiver: &RType) -> String {
    if receiver.mode == Mode::Union {
        if let Some(members) = &receiver.members {
            let modes: Vec<String> = members.iter().map(|m| m.mode.to_string()).collect();
            return modes.join("` or `");
        }
    }
    receiver.mode.to_string()
}

impl Checker {
    /// Whether `generic` (`$`, `is.numeric`) on `receiver` may dispatch to an
    /// S3 method. R tries `<generic>.<class>` for each class and otherwise
    /// uses the primitive. Only a fully known class vector with no method in
    /// the stub inventory, the project, its registrations, its imports or the
    /// enclosing scope proves the primitive runs; an unknown package on the
    /// search path or a project that may install bindings could supply one.
    pub(super) fn s3_method_may_apply(
        &self,
        generic: &str,
        receiver: &RType,
        scope: &Scope,
    ) -> bool {
        if self.fn_table.may_install_bindings
            || scope.has_open_search_path()
            || self
                .loaded
                .iter()
                .any(|package| !self.package_has_complete_exports(package))
        {
            return true;
        }
        let members = receiver.members.iter().flat_map(|members| members.iter());
        std::iter::once(receiver)
            .chain(members)
            .any(|ty| self.class_may_have_method(generic, &ty.class, scope))
    }

    pub(super) fn class_may_have_method(
        &self,
        generic: &str,
        cv: &ClassVector,
        scope: &Scope,
    ) -> bool {
        // Four slots hold a longer class vector truncated (`from_slice`), so
        // a full vector may hide the class whose method R selects.
        if cv.is_unknown() || cv.guarded || cv.len as usize >= cv.names.len() {
            return true;
        }
        cv.names.iter().take(cv.len as usize).any(|class| {
            let Some(class) = class else {
                return true;
            };
            let method = format!("{generic}.{class}");
            let named = |name: &String| semantic_argument_name(name) == method;
            // A local or enclosing binding counts, as for `UseMethod`
            // (`caller_method_may_shadow`); `$` methods are spelled `` `$.cls` ``.
            scope.bindings.keys().any(named)
                || self.s3_lookup_method(generic, class).is_some()
                || self.fn_table.functions.names().any(named)
                || self.fn_table.known_vars.iter().any(named)
                || self.fn_table.registered_s3_methods.iter().any(named)
                || self.known_vars.iter().any(named)
                || self.imported_from.keys().any(named)
                || self.external_bindings.iter().any(named)
        })
    }

    /// Resolve the type of a subset/extract expression given the base
    /// type, the kind of index (`[`, `[[`, `$`), and the (already
    /// lowered) argument list.
    ///
    /// * `df$col` (`Dollar`): the column name lives on `args[0].name`.
    ///   With a column schema, return that column's type (RY060 on a
    ///   miss); without one, degrade conservatively: opaque for
    ///   list-like bases, else a length-1 value of `bt`'s mode.
    /// * `df[["col"]]` (`Double`): same idea, but the name comes from a
    ///   string-literal positional argument. Non-string-literal args
    ///   fall through to the conservative default.
    /// * `df[i]` or `df[i, j]` (`Single`): two-index selection on a
    ///   schema'd frame resolves the column's type (`drop = FALSE`
    ///   yields a one-column frame); otherwise returns `bt`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn infer_index(
        &mut self,
        bt: RType,
        kind: IndexKind,
        args: &[Arg],
        span: Span,
        default_null_receiver: bool,
        receiver_origin: Option<&crate::value_origin::ValueOrigin>,
        scope: &mut Scope,
    ) -> RType {
        // A parameter's NULL default describes only the omitted-argument
        // call shape. When it is the direct receiver of `$` or `[[`, callers
        // may instead provide a list-like value, so keep the access opaque.
        // Directly assigned NULL deliberately retains the normal NULL result.
        if default_null_receiver
            && matches!(kind, IndexKind::Dollar | IndexKind::Double)
            && matches!(bt.mode, Mode::Null)
        {
            return RType::unknown();
        }
        self.check_mixed_sign_sequence_index(&bt, kind, args, scope);
        match kind {
            IndexKind::Slot => {
                // `.Data` access can be valid even for atomic receivers.
                // Explicit accessor overrides are handled before receiver
                // inference; proven S4 slot and S7 property declarations supply
                // their declared types (#1018). Slot names are data.
                if let Some(ty) = self.infer_s4_slot_type(&bt, args, scope) {
                    return ty;
                }
                if let Some(ty) = self.infer_s7_property_type(&bt, args, scope) {
                    return ty;
                }
                RType::unknown()
            }
            IndexKind::Dollar => {
                // `$` dispatches on classed atomic values. The pooled method
                // table cannot prove which method applies here, its return
                // type, or its writes to the caller. Without any method a
                // classed atomic errors like a plain one (`Sys.Date()$x`).
                if dollar_atomic_receiver_may_dispatch(&bt)
                    && self.s3_method_may_apply("$", &bt, scope)
                {
                    scope.invalidate_unknown_effects();
                    return RType::unknown();
                }
                // RY061: `$` on an atomic vector is a runtime error in R
                // ("$ operator is invalid for atomic vectors"). Only flag
                // when we're confident the type is atomic (not opaque,
                // not list, not function, not NULL). List-like types
                // without a schema are fine -- the column might exist
                // dynamically -- and atomic types *with* a schema are
                // already covered by the schema lookup / RY060 below.
                if dollar_receiver_is_definitely_atomic(&bt) {
                    let mut related = Vec::new();
                    if let Some(origin) = receiver_origin {
                        origin.push_related(&mut related);
                    }
                    self.emit_related(
                        Severity::Error,
                        span,
                        "RY061",
                        format!(
                            "$ operator is invalid for atomic vectors of mode `{}`",
                            dollar_receiver_mode_description(&bt)
                        ),
                        related,
                    );
                    return RType::unknown();
                }
                // The parser records `$col` as a single arg with
                // `name = Some("col")` and a synthesized `value` of
                // `Expr::Ident { name: "col" }`. The value is NOT a
                // real expression to be inferred: doing so would emit a
                // spurious RY010 on the column name. So we deliberately
                // do not call `infer` on it.
                let col = dollar_argument_name(args);
                if let Some(name) = col {
                    if let Some(schema) = &bt.columns {
                        if let Some(t) = schema.get(name) {
                            return t;
                        }
                        // RY060 for a `$` schema miss only on data frames.
                        // In R, `list(a=1)$missing` returns NULL (no
                        // error); only data frames make a missing `$`
                        // name a hard error worth flagging. Mirror the `[[`-with-string guard below.
                        if bt.class.contains("data.frame") && schema.complete {
                            // A base data.frame uses list `$`, which
                            // partially matches a unique prefix (#753). A
                            // tibble's `$.tbl_df` returns NULL instead, and
                            // any other class may bring its own `$`.
                            if bt.class == ClassVector::single("data.frame")
                                && let Some(t) = schema.unique_prefix_match(name)
                            {
                                return t;
                            }
                            // The name token, in its source spelling (which
                            // may be quoted), is recorded on `args[0].span`.
                            let token = Some(args[0].span.start..args[0].span.end);
                            self.emit_undefined_column(name, schema, span, token, receiver_origin);
                            // Fall through to the conservative default so
                            // downstream code still has *a* type to work
                            // with after the diagnostic.
                        } else if matches!(bt.mode, Mode::List) && bt.class == ClassVector::empty()
                        {
                            // Plain list `$` partially matches a unique
                            // prefix and yields NULL on a miss. Only a
                            // complete local `list(...)` record lists every
                            // name: elsewhere an unlisted field could match
                            // exactly or make the prefix ambiguous (#689).
                            let closed = schema.complete && schema.locally_constructed;
                            if let Some(t) = schema.unique_prefix_match(name) {
                                return if closed { t } else { RType::unknown() };
                            }
                            if closed {
                                return RType::new(Mode::Null, Length::Zero);
                            }
                        }
                    }
                }
                // No schema (or column not found after RY060): the
                // conservative default.
                conservative_element_type(&bt)
            }
            IndexKind::Double => {
                // `df[["col"]]` or `x[[i]]`: the index can be a string
                // literal (column name) or an integer literal (positional
                // index). For string literals we look up by column name
                // ONLY on data frames (class data.frame). For plain
                // lists, string access is dynamic and we don't flag it.
                let arg_expr = args.first().map(|a| &a.value);
                if let Some(Expr::String(name, literal)) = arg_expr {
                    if let Some(schema) = &bt.columns {
                        if let Some(t) = schema.get(name) {
                            return t;
                        }
                        // Only emit RY060 for data frames, not plain lists.
                        // Lists created by lapply etc. have internal
                        // [[N]] schemas; string access is dynamic.
                        if bt.class.contains("data.frame") && schema.complete {
                            let token = Some(literal.start..literal.end);
                            self.emit_undefined_column(name, schema, span, token, receiver_origin);
                        }
                    }
                    return conservative_element_type(&bt);
                }
                // Integer or double literal index: look up `[[N]]` in
                // the schema. In R, `1` is a double, `1L` is an integer;
                // both are valid indices for `[[`, so we handle both.
                let int_idx = match arg_expr {
                    Some(Expr::Integer(i, _)) => Some(*i as f64),
                    Some(Expr::Double(f, _)) => Some(*f),
                    _ => None,
                };
                if let Some(idx) = int_idx {
                    if let Some(schema) = &bt.columns {
                        // `list()` keys only unnamed elements as `[[N]]`, so
                        // the key is the position only when no element is
                        // named. A partly named local list reads position N,
                        // unless an earlier element may be NULL: `x$a <- NULL`
                        // drops `a` and shifts the rest.
                        let element = if schema.is_positional() {
                            schema.get(&format!("[[{}]]", idx as i64))
                        } else if schema.locally_constructed
                            && schema.complete
                            && idx >= 1.0
                            && idx.fract() == 0.0
                            && schema.columns.iter().take(idx as usize).all(|(_, t)| {
                                !t.mode.is_unknown() && !matches!(t.mode, Mode::Null | Mode::Union)
                            })
                        {
                            schema.columns.get(idx as usize - 1).map(|(_, t)| t.clone())
                        } else {
                            None
                        };
                        if let Some(t) = element {
                            return t;
                        }
                        // Index not in schema: if all elements have the
                        // same type (homogeneous list from lapply etc.),
                        // return that common type. Otherwise opaque.
                        if let Some(common) = unrecorded_element_type(schema) {
                            return common;
                        }
                    }
                    // No schema or heterogeneous: opaque is safer than
                    // `bt.element()` (which returns list<1> for lists).
                    return RType::unknown();
                }
                // Non-literal arg: infer it for diagnostics, then return
                // the conservative default. A union base would build a
                // malformed union, so degrade to opaque.
                if let Some(a) = args.first() {
                    self.infer(&a.value, scope);
                }
                if let Some(schema) = &bt.columns {
                    if let Some(common) = unrecorded_element_type(schema) {
                        if !bt.class.contains("data.frame") || schema.complete {
                            return common;
                        }
                    }
                }
                conservative_element_type(&bt)
            }
            IndexKind::Single => {
                // `x[i]` / `x[i, j]` on a data.table-shaped receiver (a
                // `data.table` class or an opaque value such as an
                // `fread()` result) evaluates its index arguments
                // in a data mask over the receiver's columns (#369): a
                // column named like a scope function (`month`, `table`,
                // `count`) resolves as a column, and a receiver without
                // usable column knowledge keeps bare names opaque rather
                // than borrowing a scope function's type. Base data.frame
                // receivers, plain lists, and atomic receivers keep eager
                // index evaluation — base R does not data-mask `[`.
                if !table_index_receiver(&bt) {
                    return self.infer_single_index(bt, args, scope);
                }
                let mut mask = self.table_index_mask_scope(scope, &bt);
                let result = self.infer_single_index(bt.clone(), args, &mut mask);
                merge_subscript_assignments(scope, &mask, args, &bt);
                result
            }
        }
    }

    /// Infer `x[...]` with the index arguments evaluated in `index_scope`:
    /// the caller's scope, or a table mask over the receiver.
    fn infer_single_index(&mut self, bt: RType, args: &[Arg], index_scope: &mut Scope) -> RType {
        // A row index may select only part of each column.
        let rows_selected = args.len() >= 2 && !matches!(args[0].value, Expr::Missing(_));
        let subset = |ty: RType| if rows_selected { subset_facts(ty) } else { ty };
        // `df[i, j]` selects a column when `j` is scalar and the
        // default `drop = TRUE` is in effect.  A data frame's own
        // length is its number of columns, not its row count, so
        // returning `bt` here would make `df[, 1]` look like a
        // length-ncol vector.  Prefer the schema's column type,
        // which `infer_data_frame` has already widened to the frame
        // row count.
        if bt.class.contains("data.frame") && args.len() >= 2 {
            let column_arg = &args[1];
            // A plain tibble's `[` keeps its class and drops only on an
            // explicit `drop = TRUE`. Other subclasses are not modelled.
            let tibble = bt.class == ClassVector::from_slice(&["tbl_df", "tbl", "data.frame"]);
            // `drop` by name, else positionally as the third unnamed argument.
            let drop = args
                .iter()
                .find(|arg| arg.name.as_deref() == Some("drop"))
                .or_else(|| args.iter().filter(|arg| arg.name.is_none()).nth(2));
            let drop_false = match drop {
                Some(arg) => matches!(arg.value, Expr::Logical(false, _)),
                None => tibble,
            };
            let column = match &column_arg.value {
                Expr::String(name, _) => bt
                    .columns
                    .as_ref()
                    .and_then(|schema| schema.get(name))
                    .map(|ty| (name.clone(), ty)),
                Expr::Integer(index, _) if *index >= 1 => bt
                    .columns
                    .as_ref()
                    .and_then(|schema| schema.columns.get(*index as usize - 1))
                    .cloned(),
                Expr::Double(index, _) if *index >= 1.0 && index.fract() == 0.0 => bt
                    .columns
                    .as_ref()
                    .and_then(|schema| schema.columns.get(*index as usize - 1))
                    .cloned(),
                _ => None,
            };
            let _ = self.infer_table_index_args(args, &bt, index_scope);
            if let Some((name, column)) = column {
                let column = subset(column);
                if !drop_false {
                    return column;
                }
                // A tibble stays a tibble, so its `$` still never
                // partial-matches.
                let class = if tibble {
                    bt.class.clone()
                } else {
                    ClassVector::single("data.frame")
                };
                return RType::new(Mode::List, Length::One)
                    .with_class(class)
                    .with_columns(Arc::new(ColumnSchema {
                        columns: vec![(name, column)],
                        complete: true,
                        locally_constructed: false,
                    }));
            }
            // A scalar but dynamic column index still drops to a
            // vector. Its mode and row count are not knowable.
            if !drop_false && is_non_negative_scalar_index(&column_arg.value) {
                return RType::unknown();
            }
            return subset(bt);
        }
        if matches!(bt.mode, Mode::List) && args.len() >= 2 {
            if let Some(column) = args.iter().find_map(|arg| match &arg.value {
                Expr::String(column, _) => Some(column),
                _ => None,
            }) {
                let _ = self.infer_table_index_args(args, &bt, index_scope);
                if let Some(schema) = &bt.columns {
                    if let Some(column_type) = schema.get(column) {
                        return subset(column_type);
                    }
                    if !schema.complete {
                        return RType::unknown();
                    }
                }
                return RType::unknown();
            }
        }
        // For one-dimensional vector subsetting, result length is
        // controlled by the index rather than the source. Logical
        // masks select by their TRUE count, and numeric indices may
        // exclude or select nothing, so retain a length only when R's
        // index mode makes that length provable.
        let index_types = self.infer_table_index_args(args, &bt, index_scope);
        if let Some(members) = &bt.members {
            if args.len() != 1
                || members
                    .iter()
                    .any(|member| !member.class.known || member.class.len > 0)
            {
                return RType::unknown();
            }
            return members
                .iter()
                .map(|member| {
                    subset_vector(member, &index_types[0], &args[0].value)
                        .unwrap_or_else(RType::unknown)
                })
                .reduce(RType::join)
                .unwrap_or_else(RType::unknown);
        }
        if args.len() == 1
            && let Some(result) = subset_vector(&bt, &index_types[0], &args[0].value)
        {
            return result;
        }
        if bt.mode.is_unknown_or_non_vector() {
            RType::unknown()
        } else {
            bt
        }
    }

    /// Emit RY060 for a column access whose name is not in the schema.
    /// Lists the first 5 available column names so the user has
    /// something to act on. With the name's source `token`, a unique
    /// close column becomes an unsafe rename fix.
    pub(crate) fn emit_undefined_column(
        &mut self,
        col: &str,
        schema: &ColumnSchema,
        span: Span,
        token: Option<std::ops::Range<usize>>,
        receiver_origin: Option<&crate::value_origin::ValueOrigin>,
    ) {
        let names = schema.names();
        let preview: Vec<&str> = names.iter().take(5).cloned().collect();
        let available = if names.len() > 5 {
            format!("{}, ...", preview.join(", "))
        } else if preview.is_empty() {
            "(none)".to_string()
        } else {
            preview.join(", ")
        };
        let mut related = Vec::new();
        if let Some(origin) = receiver_origin {
            origin.push_related(&mut related);
        }
        self.emit_fixable(
            Severity::Error,
            span,
            "RY060",
            format!(
                "column `{}` not found in data frame schema; available columns: {}",
                col, available
            ),
            related,
            |source, path| {
                let token = token?;
                let new = crate::fixes::sole_candidate(col, names.iter().copied())?;
                let message = format!("replace `{col}` with column `{new}`");
                crate::fixes::rename(source, path, token, col, new, message)
            },
        );
    }
}

/// Whether a unary operator applied to `operand` inside a `[` subscript
/// argument is a documented data.table select form rather than a base-R
/// operand error (issue #367).
///
/// `[.data.table` interprets `-<character>` and `!<character>` in the
/// column-selector (`j`) argument as column drops, `!<character>` /
/// `!<list>` in the row-filter (`i`) argument as key exclusion /
/// not-join, and both `-<character>` and `!<character>` on `.SDcols` as
/// selection inversion. Base R has no negative or negated character
/// subscript: `v[-c("a")]` and `v[!"a"]` error with "invalid argument
/// to unary operator" / "invalid argument type" (oracle-verified), so
/// the forms are admitted only when the receiver is not provably a base
/// object. Many data.table receivers are opaque to inference: `fread()`
/// results, and parameters flowing into package code.
pub(crate) fn select_subscript_form(
    context: Option<&SelectSubscript>,
    op: UnaryOpKind,
    operand: Mode,
) -> bool {
    let Some(context) = context else {
        return false;
    };
    if base_subscript_receiver(&context.receiver) {
        return false;
    }
    match (op, context.role) {
        // `-<character>` is a documented column drop in `j` and a
        // documented `.SDcols` inversion; data.table gives it no select
        // meaning in `i` or any other argument.
        (UnaryOpKind::Neg, SelectSlotRole::J | SelectSlotRole::Sdcols) => {
            operand == Mode::Character
        }
        // `!<character>` / `!<list>` selects keys/rows in `i` and drops
        // columns in `j`; `.SDcols` takes the same character inversion
        // but no list form.
        (UnaryOpKind::Not, SelectSlotRole::I | SelectSlotRole::J) => {
            matches!(operand, Mode::Character | Mode::List)
        }
        (UnaryOpKind::Not, SelectSlotRole::Sdcols) => operand == Mode::Character,
        _ => false,
    }
}

/// Whether `receiver` is provably an object whose `[` follows base R
/// subscript rules and therefore cannot interpret data.table select
/// forms: a classless atomic vector or list, or a plain `data.frame`.
/// Anything else stays quiet — opaque values, unions with a non-base
/// member, and any classed receiver other than a plain `data.frame`:
/// a known class such as `Date` has no modeled `[` method here, and an
/// unmodeled class dispatch may give `-`/`!` subscripts their own
/// meaning.
fn base_subscript_receiver(receiver: &RType) -> bool {
    if receiver.class.contains("data.table") {
        return false;
    }
    let classless = receiver.class.known && receiver.class.len == 0;
    match receiver.mode {
        Mode::Integer
        | Mode::Double
        | Mode::Logical
        | Mode::Complex
        | Mode::Raw
        | Mode::Character => classless,
        // Plain lists and base data.frames: a negative or negated
        // character subscript is an error in R.
        Mode::List => classless || receiver.class == ClassVector::single("data.frame"),
        // NULL and functions are never data.table receivers.
        Mode::Null | Mode::Function => true,
        Mode::Opaque | Mode::Environment | Mode::Language => false,
        Mode::Union => receiver.members.as_ref().is_some_and(|members| {
            !members.is_empty() && members.iter().all(base_subscript_receiver)
        }),
    }
}

fn subset_vector(base: &RType, index: &RType, expression: &Expr) -> Option<RType> {
    if base.mode == Mode::Null {
        return Some(base.clone());
    }
    if !matches!(
        base.mode,
        Mode::Integer
            | Mode::Double
            | Mode::Logical
            | Mode::Character
            | Mode::Complex
            | Mode::Raw
            | Mode::List
    ) {
        return None;
    }
    let length = match index.mode {
        Mode::Character => index.length,
        Mode::Integer | Mode::Double if positive_numeric_index(expression) => index.length,
        Mode::Integer | Mode::Double => {
            literal_negative_exclusion_length(base.length, expression).unwrap_or(Length::Unknown)
        }
        _ => Length::Unknown,
    };
    // Subsetting changes which fields exist; the source schema no longer applies.
    Some(RType {
        length,
        columns: None,
        value_facts: base.value_facts.for_subset(),
        ..base.clone()
    })
}

/// Facts that survive selecting only some elements or rows of `ty`.
fn subset_facts(mut ty: RType) -> RType {
    ty.value_facts = ty.value_facts.for_subset();
    if let Some(schema) = &mut ty.columns {
        for (_, column) in &mut Arc::make_mut(schema).columns {
            column.value_facts = column.value_facts.for_subset();
        }
    }
    ty
}
