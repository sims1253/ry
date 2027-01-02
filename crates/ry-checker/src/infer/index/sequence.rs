use super::*;

impl Checker {
    /// RY126: a sequence subscript proven to mix positive and negative
    /// values. `x[1:-1]` is `x[c(1, 0, -1)]`, and base `[` always
    /// errors on such an index ("only 0's may be mixed with negative
    /// subscripts", R 4.6.1-verified for plain atomic and list
    /// receivers, reads and `[<-` assignments alike). Descending
    /// sequences that stay on one side of zero (`x[3:1]`) are a
    /// legitimate idiom and never fire: only whole-number endpoints
    /// proven to straddle zero count.
    ///
    /// The receiver must be proven to use base subsetting — a plain
    /// (classless) atomic vector or list for `[`. An unknown or
    /// classed receiver may dispatch to a `[` method that accepts the
    /// index, and `NULL[...]` is a silent no-op, so both stay silent.
    /// `[[` is narrower still: recursive indexing into a list can
    /// consume a negative step without error (`lst[[-1]]` succeeds),
    /// so only an atomic receiver counts, where `[[` rejects every
    /// index that is not one positive subscript. Masked `:`/`seq`
    /// definitions, computed endpoints, and `length.out` /
    /// `along.with` sequence forms are all outside the proof.
    pub(crate) fn check_mixed_sign_sequence_index(
        &mut self,
        receiver: &RType,
        kind: IndexKind,
        args: &[Arg],
        scope: &Scope,
    ) {
        for (span, message) in self.mixed_sign_sequence_findings(receiver, kind, args, scope) {
            self.emit(Severity::Error, span, "RY126", message);
        }
    }

    /// The RY126 findings for one index expression, without emitting
    /// them. The assignment path computes these against the receiver
    /// type before its precise handlers run and emits them only when
    /// one of those handlers claims the target; the read fallback
    /// goes through `infer_index` and would otherwise double-report.
    pub(crate) fn mixed_sign_sequence_findings(
        &self,
        receiver: &RType,
        kind: IndexKind,
        args: &[Arg],
        scope: &Scope,
    ) -> Vec<(Span, String)> {
        // A names schema on an atomic vector (`c(a = 1)`) does not
        // change subsetting semantics, so columns do not disqualify.
        let plain_atomic = receiver.class().is_classless() && receiver.mode.is_atomic();
        let receiver_ok = match kind {
            IndexKind::Single => {
                (plain_atomic || (receiver.class().is_classless() && receiver.mode == Mode::List))
                    && !super::ops_chooser::operator_rebound(self, "[", scope)
                    && !super::ops_chooser::operator_rebound(self, "[<-", scope)
            }
            IndexKind::Double => {
                plain_atomic
                    && !super::ops_chooser::operator_rebound(self, "[[", scope)
                    && !super::ops_chooser::operator_rebound(self, "[[<-", scope)
            }
            IndexKind::Dollar | IndexKind::Slot => false,
        };
        if !receiver_ok {
            return Vec::new();
        }
        let mut findings = Vec::new();
        for (position, arg) in args.iter().enumerate() {
            if arg.name.is_some() || matches!(arg.value, Expr::Missing(_)) {
                continue;
            }
            // Scope value facts describe bindings as they stand
            // before this index expression runs. R evaluates
            // subscripts left to right when the index executes, so
            // an earlier subscript that assigns (or calls code that
            // assigns) can change a binding a later sequence
            // endpoint reads. Identifier endpoints therefore count
            // only in the first subscript; literal endpoints are
            // unaffected by evaluation order.
            let Some((first, last)) =
                self.proven_mixed_sign_sequence(&arg.value, scope, position == 0)
            else {
                continue;
            };
            let span = span_of(&arg.value);
            let spelling = self
                .source_text(span)
                .map_or_else(|| "this sequence".to_string(), |text| format!("`{text}`"));
            let message = match kind {
                IndexKind::Double => format!(
                    "sequence index {spelling} runs from {first} to {last}; `[[` on an atomic vector takes one positive subscript, so this always errors"
                ),
                _ => format!(
                    "sequence index {spelling} runs from {first} to {last}, mixing positive and negative subscripts; `[` errors with \"only 0's may be mixed with negative subscripts\""
                ),
            };
            findings.push((span, message));
        }
        findings
    }

    /// The first and last terms of `expr` when it is a sequence
    /// expression proven to contain both a positive and a negative
    /// whole number: a `:` with straddling endpoints, a base
    /// `seq()`/`seq.int()` over straddling endpoints (a proven `by`
    /// is walked to its actual last term, so `seq(2, -1, by = -2)`,
    /// which is `c(2, 0)`, stays silent), or `rlang::seq2()` from a
    /// negative start to a positive end. `seq2` returns `integer(0)`
    /// when `from > to` (verified against rlang in R 4.6.1), so its
    /// descending form `seq2(1, -1)` is empty, not mixed.
    fn proven_mixed_sign_sequence(
        &self,
        expr: &Expr,
        scope: &Scope,
        allow_ident_endpoints: bool,
    ) -> Option<(i64, i64)> {
        match expr {
            Expr::BinOp {
                op: BinOpKind::Colon,
                lhs,
                rhs,
                ..
            } => {
                if self.has_explicit_operator_mask(":", "`:`", scope)
                    || super::ops_chooser::operator_rebound(self, ":", scope)
                {
                    return None;
                }
                let from = self.proven_integral_endpoint(lhs, scope, allow_ident_endpoints)?;
                let to = self.proven_integral_endpoint(rhs, scope, allow_ident_endpoints)?;
                sequence_straddles_zero(from, to).then_some((from, to))
            }
            Expr::Call { func, args, .. } => {
                let name = super::call::callee_name(func)?;
                let lookup = crate::semantic_lists::bare_name(&name);
                match lookup {
                    "seq" | "seq.int" => {
                        if !matches!(
                            self.special_call_provenance(&name, func, &name, lookup, "base", scope),
                            crate::resolve::SpecialCallProvenance::Proven
                        ) {
                            return None;
                        }
                        const FROM: usize = 0;
                        const TO: usize = 1;
                        const BY: usize = 2;
                        const LENGTH_OUT: usize = 3;
                        const ALONG_WITH: usize = 4;
                        let matched = match_arguments(
                            &["from", "to", "by", "length.out", "along.with", "..."],
                            args,
                        );
                        if !matched.is_one_to_one()
                            || matched.arg_for_param(LENGTH_OUT).is_some()
                            || matched.arg_for_param(ALONG_WITH).is_some()
                        {
                            return None;
                        }
                        // An unsupplied endpoint takes seq.default's
                        // documented default 1 (`seq(to = -1)` is
                        // `1:-1`; a lone endpoint produces `1:x` the
                        // other way round, same sign set).
                        let from = self.seq_endpoint(
                            &matched,
                            args,
                            FROM,
                            scope,
                            allow_ident_endpoints,
                            Some(1),
                        )?;
                        let to = self.seq_endpoint(
                            &matched,
                            args,
                            TO,
                            scope,
                            allow_ident_endpoints,
                            Some(1),
                        )?;
                        let last = match matched.arg_for_param(BY) {
                            Some(by_arg) => {
                                let by = self.proven_integral_endpoint(
                                    &args[by_arg].value,
                                    scope,
                                    allow_ident_endpoints,
                                )?;
                                sequence_last_term(from, to, by)?
                            }
                            None => to,
                        };
                        sequence_straddles_zero(from, last).then_some((from, last))
                    }
                    "seq2" => {
                        if !matches!(
                            self.special_call_provenance(
                                &name, func, &name, lookup, "rlang", scope
                            ),
                            crate::resolve::SpecialCallProvenance::Proven
                        ) {
                            return None;
                        }
                        let matched = match_arguments(&["from", "to"], args);
                        if !matched.is_one_to_one() {
                            return None;
                        }
                        // rlang::seq2 has no endpoint defaults: a
                        // missing endpoint errors in R, so both are
                        // required here.
                        let from = self.seq_endpoint(
                            &matched,
                            args,
                            0,
                            scope,
                            allow_ident_endpoints,
                            None,
                        )?;
                        let to = self.seq_endpoint(
                            &matched,
                            args,
                            1,
                            scope,
                            allow_ident_endpoints,
                            None,
                        )?;
                        (from < 0 && to > 0).then_some((from, to))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// One proven sequence endpoint from a matched call: the
    /// argument bound to `param`, or `default` when unsupplied
    /// (`None` default = the endpoint is required).
    fn seq_endpoint(
        &self,
        matched: &super::args::ArgumentMatch,
        args: &[Arg],
        param: usize,
        scope: &Scope,
        allow_ident_endpoints: bool,
        default: Option<i64>,
    ) -> Option<i64> {
        match matched.arg_for_param(param) {
            Some(arg) => {
                self.proven_integral_endpoint(&args[arg].value, scope, allow_ident_endpoints)
            }
            None => default,
        }
    }

    /// A whole number in R's integer range that `expr` is proven to
    /// evaluate to, as a sequence endpoint: an integer or whole-number
    /// double literal, a base-`-` negation of one, or — where the
    /// caller allows it — a local binding whose exact value facts
    /// (the same evidence RY119 consumes) pin a single number.
    /// Parameters, defaults, and flow-narrowed bindings never count:
    /// their stored type describes one call shape, not every value.
    fn proven_integral_endpoint(
        &self,
        expr: &Expr,
        scope: &Scope,
        allow_ident: bool,
    ) -> Option<i64> {
        match expr {
            Expr::Integer(value, _) => whole_in_int_range(*value as f64),
            Expr::Double(value, _) => whole_in_int_range(*value),
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            } => {
                // The negation must be base `-`: a rebound operator
                // can return anything. `operator_rebound` is the
                // package-aware check RY122's negated literals use;
                // the stricter search-path guard would silence every
                // endpoint inside a function body.
                if super::ops_chooser::operator_rebound(self, "-", scope)
                    || self.has_explicit_operator_mask("-", "`-`", scope)
                {
                    return None;
                }
                self.proven_integral_endpoint(expr, scope, allow_ident)
                    .and_then(i64::checked_neg)
            }
            Expr::Ident { name, .. } if allow_ident => {
                if scope.parameter_bindings.contains(name)
                    || scope.default_parameter_bindings.contains(name)
                    || scope.narrowed_bindings.contains(name)
                {
                    return None;
                }
                let ty = scope.get(name)?;
                if !matches!(ty.length(), Length::One | Length::Known(1))
                    || !matches!(ty.mode, Mode::Integer | Mode::Double)
                    || !ty.class().is_classless()
                    || !ty.value_facts().all_values_known
                    || ty.value_facts().prior_na
                    || ty.value_facts().new_na != ry_core::types::NewNaProvenance::None
                {
                    return None;
                }
                let (low, high) = ty.value_facts().numeric_bounds?;
                (low == high)
                    .then(|| whole_in_int_range(f64::from_bits(low)))
                    .flatten()
            }
            _ => None,
        }
    }
}

/// Whether an index expression is a scalar element selector, rather than a
/// negative exclusion selector. Zero selects no elements under `[`, so only a
/// syntactically positive numeric literal proves scalar result length. A
/// scalar identifier has unknown sign and is therefore not sufficient.
pub(crate) fn is_non_negative_scalar_index(expr: &Expr) -> bool {
    match expr {
        Expr::Integer(index, _) => *index > 0,
        Expr::Double(index, _) => *index > 0.0,
        Expr::String(_, _) => true,
        _ => false,
    }
}

/// Whether literals, their `c(...)` concatenation, or a colon range are all
/// positive. Identifiers retain no sign information.
pub(super) fn positive_numeric_index(expr: &Expr) -> bool {
    match expr {
        Expr::Integer(index, _) => *index > 0,
        Expr::Double(index, _) => index.is_finite() && *index > 0.0 && index.fract() == 0.0,
        Expr::BinOp {
            op: BinOpKind::Colon,
            lhs,
            rhs,
            ..
        } => positive_numeric_index(lhs) && positive_numeric_index(rhs),
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "c") => {
            !args.is_empty()
                && args
                    .iter()
                    .all(|argument| positive_numeric_index(&argument.value))
        }
        _ => false,
    }
}

/// Result length for a single literal negative exclusion: exact for an
/// exact base, a lower bound for a lower-bounded one. R ignores an
/// out-of-range exclusion; an in-range exclusion removes exactly one element.
/// Dynamic or compound negative indices remain unknown until the AST/value
/// model can prove uniqueness and bounds for every excluded position.
pub(super) fn literal_negative_exclusion_length(base: Length, expr: &Expr) -> Option<Length> {
    let Expr::UnaryOp {
        op: UnaryOpKind::Neg,
        expr,
        ..
    } = expr
    else {
        return None;
    };
    let excluded = whole_number_literal(expr).filter(|index| *index > 0)?;
    let base = match base {
        Length::Zero => 0,
        Length::One => 1,
        Length::Known(length) => length,
        // An in-range exclusion drops the lower bound by one; an
        // exclusion past the proven bound leaves it standing (the
        // actual length is the bound, or past the exclusion).
        Length::AtLeast(n) => {
            return Some(Length::lower_bound(if excluded <= n { n - 1 } else { n }));
        }
        // Without an exact count the remaining length cannot be pinned:
        // a nonempty value may hold exactly one element, so excluding
        // one position can empty it.
        Length::Unknown | Length::Nonempty => return None,
    };
    let length = base - usize::from(excluded <= base);
    Some(match length {
        0 => Length::Zero,
        1 => Length::One,
        length => Length::Known(length),
    })
}

/// Whether a monotone whole-number sequence from `first` to `last`
/// contains terms of both signs. Zero itself mixes with either side
/// freely, so only a strictly positive term together with a strictly
/// negative one counts.
fn sequence_straddles_zero(first: i64, last: i64) -> bool {
    (first > 0 && last < 0) || (first < 0 && last > 0)
}

/// The last term `seq(from, to, by)` actually reaches, or `None` when
/// `by` is zero or runs away from `to` (R errors on both, with a
/// different message than RY126's claim). Computed in `i128` so the
/// step count cannot overflow before it is bounded by the endpoints.
fn sequence_last_term(from: i64, to: i64, by: i64) -> Option<i64> {
    if by == 0 {
        return None;
    }
    let steps = (i128::from(to) - i128::from(from)) / i128::from(by);
    if steps < 0 {
        return None;
    }
    i64::try_from(i128::from(from) + steps * i128::from(by)).ok()
}

/// A finite whole number inside R's integer range, as `i64`. The
/// float-to-int cast is exact inside this bound.
fn whole_in_int_range(value: f64) -> Option<i64> {
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= f64::from(i32::MAX))
        .then_some(value as i64)
}

/// Extract an integer value from a literal expression. Returns
/// `Some(n)` for `Expr::Integer(n, _)` and for `Expr::Double(f, _)`
/// when `f` is a finite whole number (e.g. `2.0`). Returns `None` for
/// non-literal expressions, NaN/Inf, or fractional doubles.
///
/// Used by the literal-based length inference paths (`:` colon
/// operator, `rep`, `seq`) to compute exact result lengths when the
/// relevant arguments are literal integers or whole-number doubles.
/// We look at the raw AST rather than the inferred `RType` because the
/// type lattice discards the runtime value (it only carries mode and
/// length).
pub(crate) fn extract_literal_int(e: &Expr) -> Option<i64> {
    match e {
        Expr::Integer(n, _) => Some(*n),
        Expr::Double(f, _) if f.is_finite() && f.fract() == 0.0 => Some(*f as i64),
        _ => None,
    }
}
