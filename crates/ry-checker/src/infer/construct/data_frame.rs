use super::*;

impl Checker {
    /// Infer the type of `data.frame(...)`: expand named data-frame/list
    /// arguments and apply R's `make.names(..., unique = TRUE)` mangling
    /// unless `check.names = FALSE`. Column lengths are coerced to a common
    /// length (R recycles; v1 takes the max of the known lengths and
    /// propagates it onto each column, preserving union members). Known
    /// metadata arguments (`row.names`, `check.names`, ...) are not columns
    /// and are dropped from the schema.
    pub(crate) fn infer_data_frame(&mut self, arg_types: &[RType], args: &[Arg]) -> RType {
        use crate::semantic_lists::METADATA_ARGS;
        let is_dots = |arg: &Arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "...");
        let mut has_open_arg = false;
        let mut has_unnamed_arg = false;
        let mut has_unknown_expansion = false;
        let mut check_names_arg: Option<Option<bool>> = None;
        let mut row_names_arg: RowNamesArg<'_> = RowNamesArg::None;
        let mut expanded_columns: Vec<(String, RType)> = Vec::with_capacity(args.len());
        let mut plain_atomic_count = 0usize;
        let mut all_plain_atomic = true;

        for (i, a) in args.iter().enumerate() {
            if let Some(n) = a.name.as_deref()
                && METADATA_ARGS.contains(&n)
            {
                if n == "check.names" {
                    let literal = literal_as_logical(&a.value);
                    check_names_arg = Some(match check_names_arg {
                        None => literal,
                        Some(_) => None,
                    });
                } else if n == "row.names" {
                    row_names_arg = match row_names_arg {
                        RowNamesArg::None => RowNamesArg::Single(&a.value, &arg_types[i]),
                        _ => RowNamesArg::Duplicate,
                    };
                }
                continue;
            }
            // `...` (and parser-opaque splice forms) expand to an unknown set
            // of columns or metadata arguments (including `row.names`, which
            // can remove an earlier column): never build a schema or claim a
            // column lower bound when an open arg is present.
            if is_dots(a) || matches!(&a.value, Expr::Unknown(_) | Expr::Missing(_)) {
                has_open_arg = true;
                all_plain_atomic = false;
                continue;
            }

            let ty = &arg_types[i];
            if ty.mode.is_atomic() && ty.class.is_classless() {
                plain_atomic_count += 1;
            } else {
                all_plain_atomic = false;
            }

            let Some(tag) = a.name.as_deref().filter(|n| !n.is_empty()) else {
                has_unnamed_arg = true;
                continue;
            };

            // Named list / data.frame / NULL / union-with-list-or-null args
            // pass through `as.data.frame()`, which may expand to zero or
            // multiple prefixed columns rather than a single column named `tag`.
            if ty.mode == Mode::List {
                let is_plain_list = ty.class.is_classless();
                let expandable_class =
                    is_plain_list || ty.class == ClassVector::single("data.frame");
                if expandable_class
                    && let Some(schema) = &ty.columns
                    && schema.complete
                    && !schema
                        .columns
                        .iter()
                        .any(|(col, _)| is_synthesized_list_slot_name(col))
                    && (!is_plain_list
                        || schema
                            .columns
                            .iter()
                            .all(|(_, col_ty)| is_single_column_list_element(col_ty)))
                {
                    match schema.columns.as_slice() {
                        [] => {}
                        [(col_name, col_ty)] => {
                            expanded_columns.push((col_name.clone(), col_ty.clone()));
                        }
                        many => {
                            for (col_name, col_ty) in many {
                                expanded_columns
                                    .push((format!("{tag}.{col_name}"), col_ty.clone()));
                            }
                        }
                    }
                } else {
                    has_unknown_expansion = true;
                }
            } else if ty.mode == Mode::Null {
                // `as.data.frame(NULL)` produces a 0-column data frame.
            } else if union_may_expand_in_data_frame(ty) {
                has_unknown_expansion = true;
            } else {
                expanded_columns.push((tag.to_owned(), ty.clone()));
            }
        }

        let can_build_schema = !has_open_arg
            && !has_unnamed_arg
            && !has_unknown_expansion
            && !expanded_columns.is_empty();

        let common_len = if has_open_arg || has_unnamed_arg || has_unknown_expansion {
            let mut len_inputs: Vec<RType> =
                expanded_columns.iter().map(|(_, ty)| ty.clone()).collect();
            len_inputs.push(RType::unknown());
            longest_arg_length(&len_inputs)
        } else {
            let len_inputs: Vec<RType> =
                expanded_columns.iter().map(|(_, ty)| ty.clone()).collect();
            longest_arg_length(&len_inputs)
        };

        let check_names = check_names_arg.unwrap_or(Some(true));

        let row_names_selection = classify_row_names_selection(row_names_arg, common_len);
        let mut row_names_uncertain = matches!(row_names_selection, RowNamesSelection::Uncertain);

        let schema = if can_build_schema && !row_names_uncertain {
            let raw_names: Vec<String> = expanded_columns
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            let final_names = match check_names {
                Some(true) => make_r_names_unique(&raw_names),
                Some(false) => Some(raw_names),
                None => make_r_names_unique(&raw_names).filter(|mangled| mangled == &raw_names),
            };
            final_names.and_then(|names| {
                let mut columns: Vec<(String, RType)> = names
                    .into_iter()
                    .zip(
                        expanded_columns
                            .iter()
                            .map(|(_, ty)| coerce_data_frame_column(ty, common_len)),
                    )
                    .collect();
                match &row_names_selection {
                    RowNamesSelection::None => {}
                    RowNamesSelection::ByName(target) => {
                        if let Some(pos) = columns.iter().position(|(name, _)| name == target) {
                            columns.remove(pos);
                        } else {
                            row_names_uncertain = true;
                            return None;
                        }
                    }
                    RowNamesSelection::ByIndex(index) => {
                        if *index < columns.len() {
                            columns.remove(*index);
                        } else {
                            row_names_uncertain = true;
                            return None;
                        }
                    }
                    RowNamesSelection::Uncertain => return None,
                }
                Some(ColumnSchema {
                    columns,
                    complete: true,
                    locally_constructed: false,
                })
            })
        } else {
            if matches!(
                row_names_selection,
                RowNamesSelection::ByName(_) | RowNamesSelection::ByIndex(_)
            ) {
                row_names_uncertain = true;
            }
            None
        };

        let df_len = if has_open_arg
            || has_unknown_expansion
            || row_names_uncertain
            || (has_unnamed_arg && !all_plain_atomic)
        {
            // Forwarded `...` (which may supply `row.names` or extra columns),
            // an unnamed non-atomic/classed/opaque argument, an unexpandable
            // list/data.frame, or a `row.names` that may select a column passes
            // through `as.data.frame()` / column extraction (#968, #1013).
            Length::Unknown
        } else if let Some(schema) = &schema {
            Length::Known(schema.columns.len())
        } else {
            let known_cols = if has_unnamed_arg {
                plain_atomic_count
            } else {
                expanded_columns.len()
            };
            Length::Known(known_cols)
        };
        let class = ClassVector::single("data.frame");
        let base = RType::new(Mode::List, df_len).with_class(class);
        match schema {
            Some(s) => base.with_columns(Arc::new(s)),
            None => base,
        }
    }
}

pub(crate) fn is_synthesized_list_slot_name(name: &str) -> bool {
    name.strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
        .is_some_and(|digits| {
            !digits.is_empty()
                && !digits.starts_with('0')
                && digits.bytes().all(|b| b.is_ascii_digit())
        })
}

fn literal_as_logical(expr: &Expr) -> Option<bool> {
    match expr {
        Expr::Logical(value, _) => Some(*value),
        Expr::Integer(value, _) => Some(*value != 0),
        Expr::Double(value, _) if !value.is_nan() => Some(*value != 0.0),
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr,
            ..
        } => match expr.as_ref() {
            Expr::Integer(value, _) => Some(*value != 0),
            Expr::Double(value, _) if !value.is_nan() => Some(*value != 0.0),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum RowNamesArg<'a> {
    None,
    Single(&'a Expr, &'a RType),
    Duplicate,
}

enum RowNamesSelection<'a> {
    None,
    ByName(&'a str),
    ByIndex(usize),
    Uncertain,
}

/// R's `data.frame(..., row.names = rn)` removes a column when
/// `!is.null(rn) && length(rn) == 1L && nr != 1L`.
fn classify_row_names_selection(
    row_names: RowNamesArg<'_>,
    common_len: Length,
) -> RowNamesSelection<'_> {
    let RowNamesArg::Single(expr, ty) = row_names else {
        return match row_names {
            RowNamesArg::None => RowNamesSelection::None,
            RowNamesArg::Duplicate => RowNamesSelection::Uncertain,
            RowNamesArg::Single(..) => unreachable!(),
        };
    };
    if ty.mode == Mode::Null || common_len == Length::One {
        return RowNamesSelection::None;
    }
    let length_not_one = matches!(ty.length, Length::Zero)
        || matches!(ty.length, Length::Known(n) if n != 1)
        || matches!(ty.length, Length::AtLeast(n) if n >= 2);
    if length_not_one {
        return RowNamesSelection::None;
    }
    let nr_definitely_not_one = matches!(common_len, Length::Zero)
        || matches!(common_len, Length::Known(n) if n != 1)
        || matches!(common_len, Length::AtLeast(n) if n >= 2);
    if nr_definitely_not_one {
        match expr {
            Expr::String(name, _) => return RowNamesSelection::ByName(name.as_str()),
            Expr::Integer(idx, _) if *idx >= 1 => {
                return RowNamesSelection::ByIndex((*idx - 1) as usize);
            }
            Expr::Double(val, _)
                if val.is_finite()
                    && val.fract() == 0.0
                    && *val >= 1.0
                    && *val <= usize::MAX as f64 =>
            {
                return RowNamesSelection::ByIndex(*val as usize - 1);
            }
            _ => {}
        }
    }
    RowNamesSelection::Uncertain
}

pub(super) fn is_single_column_list_element(ty: &RType) -> bool {
    if ty.mode.is_atomic() && ty.class.is_classless() {
        return true;
    }
    ty.mode == Mode::Union
        && ty.members.as_ref().is_some_and(|members| {
            !members.is_empty() && members.iter().all(is_single_column_list_element)
        })
}

fn union_may_expand_in_data_frame(ty: &RType) -> bool {
    ty.mode == Mode::Union
        && ty.members.as_ref().is_some_and(|members| {
            members.iter().any(|m| {
                matches!(m.mode, Mode::List | Mode::Null) || union_may_expand_in_data_frame(m)
            })
        })
}

fn coerce_data_frame_column(ty: &RType, common_len: Length) -> RType {
    if ty.mode == Mode::Union {
        let Some(members) = &ty.members else {
            return RType::new(Mode::Opaque, common_len);
        };
        let coerced: Vec<RType> = members
            .iter()
            .map(|member| coerce_data_frame_column(member, common_len))
            .collect();
        if coerced.is_empty() {
            return RType::new(Mode::Opaque, common_len);
        }
        return RType::union(Arc::from(coerced));
    }
    RType {
        mode: ty.mode,
        length: common_len,
        class: ty.class.clone(),
        // Nested column schemas on a data-frame column would
        // mean nested data frames; v1 keeps those opaque.
        columns: None,
        // fn_sig is meaningless on a data-frame column.
        fn_sig: None,
        members: None,
        value_facts: ty.value_facts,
        string_values: ty.string_values.clone(),
    }
}

pub(super) fn mangle_schema_names(
    schema: Arc<ColumnSchema>,
    common_len: Option<Length>,
) -> Option<Arc<ColumnSchema>> {
    if schema.columns.is_empty() {
        return Some(schema);
    }
    let raw_names: Vec<String> = schema
        .columns
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let mangled = make_r_names_unique(&raw_names)?;
    if mangled == raw_names && common_len.is_none() {
        return Some(schema);
    }
    let columns = mangled
        .into_iter()
        .zip(schema.columns.iter().map(|(_, ty)| match common_len {
            Some(len) => coerce_data_frame_column(ty, len),
            None => ty.clone(),
        }))
        .collect();
    Some(Arc::new(ColumnSchema {
        columns,
        complete: schema.complete,
        locally_constructed: schema.locally_constructed,
    }))
}

/// Mirror R's `base::make.names(names, unique = TRUE)`: replace invalid name
/// characters with `.`, prefix invalid starts with `X`, suffix reserved words
/// with `.`, and deduplicate with unchanged names taking priority. Returns
/// `None` if any name contains non-ASCII characters whose mangling depends on
/// the runtime locale.
fn make_r_names_unique(names: &[String]) -> Option<Vec<String>> {
    if names.iter().any(|n| !n.is_ascii()) {
        return None;
    }
    let mut out: Vec<String> = names.iter().map(|n| make_r_name(n)).collect();
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by_key(|&i| names[i] != out[i]);

    let mut taken: HashSet<String> = out.iter().cloned().collect();
    let mut seen: HashSet<String> = HashSet::with_capacity(out.len());
    let mut next_suffix: HashMap<String, usize> = HashMap::new();
    for i in order {
        let base = out[i].clone();
        if seen.insert(base.clone()) {
            continue;
        }
        let counter = next_suffix.entry(base.clone()).or_insert(1);
        loop {
            let candidate = format!("{base}.{counter}");
            *counter += 1;
            if taken.insert(candidate.clone()) {
                seen.insert(candidate.clone());
                out[i] = candidate;
                break;
            }
        }
    }
    Some(out)
}

fn make_r_name(name: &str) -> String {
    if name.is_empty() {
        return "X".to_string();
    }
    // Check whether the original name has a valid start BEFORE replacing
    // invalid characters with `.` (so `"-sales"` becomes `"X.sales"`, not `".sales"`).
    let mut raw_chars = name.chars();
    let valid_start = match (raw_chars.next(), raw_chars.next()) {
        (Some(first), _) if first.is_ascii_alphabetic() => true,
        (Some('.'), second) => second.is_none_or(|c| !c.is_ascii_digit()),
        _ => false,
    };
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                c
            } else {
                '.'
            }
        })
        .collect();
    if !valid_start {
        out.insert(0, 'X');
    }
    if matches!(
        out.as_str(),
        "if" | "else"
            | "repeat"
            | "while"
            | "function"
            | "for"
            | "in"
            | "next"
            | "break"
            | "TRUE"
            | "FALSE"
            | "NULL"
            | "Inf"
            | "NaN"
            | "NA"
            | "NA_integer_"
            | "NA_real_"
            | "NA_complex_"
            | "NA_character_"
    ) {
        out.push('.');
    }
    out
}
