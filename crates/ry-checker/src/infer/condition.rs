//! `if`/loop condition and `switch` selector diagnostics (RY001-RY003 and
//! the `switch(EXPR)` length rule).

use super::*;

impl Checker {
    /// Infer a condition in place and emit its condition-diagnostic
    /// family, in the one order that keeps the rules honest: the RY103
    /// class-equality operand check runs first, then the condition's own
    /// inference, and `diagnostic_start` bounds exactly the diagnostics
    /// that inference produced — which is what lets an RY100 reported
    /// inside the condition suppress the RY001 and RY003 arms below (the
    /// RY002 length rule is not gated on it). All
    /// three condition contexts (`if` statements, loop conditions, `if`
    /// expressions) route through here so they cannot drift apart.
    pub(super) fn infer_condition(
        &mut self,
        cond: &Expr,
        scope: &mut Scope,
        ctx: ConditionContext,
    ) {
        // The proven-NA proof reads the scope as it is before the
        // condition evaluates: inferring the condition itself
        // invalidates the ops environment its operators are checked
        // against. The scope-free NA-leaf scan keeps the common
        // non-NA condition off the proof's scope lookups entirely.
        let proven_na =
            contains_na_literal(cond) && self.proven_na_scalar_mode(cond, scope).is_some();
        self.check_class_equality_operand(cond, scope);
        let diagnostic_start = self.diagnostics.len();
        let previous_boolean_context = self.boolean_context_span.replace(span_of(cond));
        let ct = self.infer(cond, scope);
        self.boolean_context_span = previous_boolean_context;
        self.emit_condition_diagnostics(cond, ct, scope, diagnostic_start, proven_na, ctx);
        if matches!(ctx, ConditionContext::If) {
            self.mark_condition_scalar_fact(cond, scope);
        }
    }

    /// Whether a local binding replaces the named callee, so the stub's
    /// declaration is not evidence about this call. A function alias is
    /// provenance (`p <- is.na` keeps the base callee), not a replacement.
    fn locally_shadows_stub(name: &str, scope: &Scope) -> bool {
        !has_double_colon(name) && scope.get(name).is_some() && scope.function_alias(name).is_none()
    }

    /// Whether a condition expression is the idiomatic numeric-truthiness
    /// non-empty check: a call whose resolved stub declares a scalar
    /// integer count return that is never `NA` (`mode: integer,
    /// length: 1, na: false` — `length`, `nrow`, `ncol`, `NROW`, `NCOL`,
    /// and everything else the stubs record the same way, such as
    /// `nobs`). R silently coerces the nonzero count to logical, but
    /// these checks are so idiomatic that the RY003 coercion info is
    /// pure noise there; a genuinely wrong condition (e.g. `if (1L)`)
    /// still emits it.
    ///
    /// The explicit `na: false` matters: `match` can return NA, so
    /// `if (match(1L, 2L))` errors in R. Its stub declares `na: true`
    /// and does not qualify. A stub that omits `na` has not claimed
    /// the value is NA-free, so it does not qualify either.
    ///
    /// `sum` declares an `input_mode` return, so its count idiom
    /// (`if (sum(x > 0))`) is recognized by argument shape instead: a
    /// logical-typed name, a comparison, or an `is.*` predicate.
    /// Negation (`if (!length(x))`) is out of scope: it is typed through
    /// the unary `!` operator, not this call shape.
    fn is_numeric_truthiness_idiom(&self, cond: &Expr, scope: &Scope) -> bool {
        let Expr::Call { func, args, .. } = cond else {
            return false;
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            return false;
        };
        // A local binding of the same name replaces the callee, so the
        // stub's declared return is not evidence about this call — and
        // neither is `sum`'s argument-shape idiom for a local `sum`.
        if Self::locally_shadows_stub(name, scope) {
            return false;
        }
        if name == "sum" {
            return args.first().is_some_and(|argument| match &argument.value {
                Expr::Ident { name, .. } => scope
                    .get(name)
                    .is_some_and(|ty| matches!(ty.mode, Mode::Logical)),
                Expr::BinOp { op, .. } => is_comparison(*op) || matches!(op, BinOpKind::In),
                // A locally defined `is.*` callee is a different function;
                // an aliased one still resolves to the base predicate.
                Expr::Call { func, .. } => ident_name(func).is_some_and(|callee| {
                    let resolved = scope.function_alias(callee).unwrap_or(callee);
                    resolved.starts_with("is.") && !Self::locally_shadows_stub(resolved, scope)
                }),
                _ => false,
            });
        }
        // A stub degraded for version drift (#811) claims nothing, so it
        // gets the benefit of the doubt.
        self.resolve_typeshed_sig(name).is_some_and(|signature| {
            signature.is_return_degraded()
                || matches!(
                    &signature.return_,
                    ReturnSpec::Concrete(rt)
                        if rt.mode == "integer" && rt.length == "1" && rt.na == Some(false)
                )
        })
    }

    /// The mode of the scalar `NA` this expression provably evaluates
    /// to, read from syntax alone (issue #354): an `NA` literal, a
    /// unary `!`/`-` over one, a comparison or `+`/`-`/`*` between one
    /// and a plain scalar literal, and the base reductions and
    /// coercions (`c`, `any`, `all`, `sum`, `as.*`) over one. Every
    /// operand that could dispatch (`Ops` methods, a rebound operator)
    /// or read a binding is excluded: ry's binding value facts can be
    /// invalidated by replacement and subsetting, which is why the
    /// earlier fact-based slice was dropped. `^` is excluded because
    /// `NA^0` and `1^NA` are `1`, and `&`/`|` because `NA & FALSE` and
    /// `NA | TRUE` are not `NA`. The mode is load-bearing inside the
    /// recursion (the character and complex exclusions, the coercion
    /// ladder); the condition caller only needs its presence.
    fn proven_na_scalar_mode(&self, expr: &Expr, scope: &Scope) -> Option<Mode> {
        self.proven_na_scalar_mode_at(expr, scope, 0)
    }

    fn proven_na_scalar_mode_at(&self, expr: &Expr, scope: &Scope, depth: usize) -> Option<Mode> {
        // The proof runs before inference's stack-grown walk, so cap
        // its own recursion; deeper conditions simply go unproven.
        const PROVEN_NA_PROOF_MAX_DEPTH: usize = 128;
        if depth > PROVEN_NA_PROOF_MAX_DEPTH {
            return None;
        }
        match expr {
            Expr::Na(ty, _) => match ty.mode {
                Mode::Logical | Mode::Integer | Mode::Double | Mode::Character | Mode::Complex => {
                    Some(ty.mode)
                }
                _ => None,
            },
            Expr::UnaryOp {
                op, expr: inner, ..
            } => {
                let mode = self.proven_na_scalar_mode_at(inner, scope, depth + 1)?;
                let symbol = op.symbol();
                if scope.uncertainty.ops_environment
                    || ops_chooser::operator_rebound(self, symbol, scope)
                {
                    return None;
                }
                match op {
                    UnaryOpKind::Not
                        if matches!(mode, Mode::Logical | Mode::Integer | Mode::Double) =>
                    {
                        Some(Mode::Logical)
                    }
                    UnaryOpKind::Neg | UnaryOpKind::Pos
                        if matches!(
                            mode,
                            Mode::Logical | Mode::Integer | Mode::Double | Mode::Complex
                        ) =>
                    {
                        Some(if mode == Mode::Logical {
                            Mode::Integer
                        } else {
                            mode
                        })
                    }
                    _ => None,
                }
            }
            Expr::BinOp { op, lhs, rhs, .. } => {
                let symbol = match op {
                    BinOpKind::Lt => "<",
                    BinOpKind::Le => "<=",
                    BinOpKind::Gt => ">",
                    BinOpKind::Ge => ">=",
                    BinOpKind::Eq => "==",
                    BinOpKind::Ne => "!=",
                    BinOpKind::Add => "+",
                    BinOpKind::Sub => "-",
                    BinOpKind::Mul => "*",
                    _ => return None,
                };
                if scope.uncertainty.ops_environment
                    || ops_chooser::operator_rebound(self, symbol, scope)
                {
                    return None;
                }
                let left_na = self.proven_na_scalar_mode_at(lhs, scope, depth + 1);
                let right_na = self.proven_na_scalar_mode_at(rhs, scope, depth + 1);
                // A negated literal is only plain when unary `-` itself
                // is not rebound: `` `-` <- function(e1) ... `` can turn
                // `-1` into a classed value whose `Ops` method decides
                // the comparison or arithmetic.
                let neg_rebound = ops_chooser::operator_rebound(self, "-", scope);
                let neg_ok = |operand: &Expr| {
                    !matches!(
                        operand,
                        Expr::UnaryOp {
                            op: UnaryOpKind::Neg,
                            ..
                        }
                    ) || !neg_rebound
                };
                if is_comparison(*op) {
                    // Ordering a complex NA errors in the comparison
                    // itself ("invalid comparison with complex values");
                    // it never evaluates to NA. Equality is fine.
                    if !matches!(op, BinOpKind::Eq | BinOpKind::Ne)
                        && (left_na == Some(Mode::Complex) || right_na == Some(Mode::Complex))
                    {
                        return None;
                    }
                    // Reuse the modes just computed: re-descending an
                    // operand here would multiply work per nesting level.
                    let plain = |operand: &Expr, operand_na: Option<Mode>| {
                        (plain_scalar_literal(operand) && neg_ok(operand)) || operand_na.is_some()
                    };
                    if (left_na.is_some() && plain(rhs, right_na))
                        || (right_na.is_some() && plain(lhs, left_na))
                    {
                        return Some(Mode::Logical);
                    }
                    return None;
                }
                let na_mode = left_na.or(right_na)?;
                if na_mode == Mode::Character {
                    return None;
                }
                let (other, other_na) = if left_na.is_some() {
                    (rhs, right_na)
                } else {
                    (lhs, left_na)
                };
                let other_is_plain = plain_numeric_literal(other) && neg_ok(other);
                // Admit a plain literal or another proven NA of any
                // numeric mode (complex included, for the ladder
                // below); a character NA proves nothing here.
                let other_admissible = other_is_plain
                    || matches!(
                        other_na,
                        Some(Mode::Logical | Mode::Integer | Mode::Double | Mode::Complex)
                    );
                if !other_admissible {
                    return None;
                }
                // R's arithmetic coercion ladder, counting a plain
                // double literal other operand (`1.5 * NA_integer_` is
                // a double NA).
                let other_is_double = other_is_plain && plain_double_literal(other);
                Some(match (left_na, right_na) {
                    (Some(Mode::Complex), _) | (_, Some(Mode::Complex)) => Mode::Complex,
                    (Some(Mode::Double), _) | (_, Some(Mode::Double)) => Mode::Double,
                    _ if other_is_double => Mode::Double,
                    _ => Mode::Integer,
                })
            }
            Expr::Call { func, args, .. } => {
                let name = ident_name(func)?;
                let [arg] = args.as_slice() else {
                    return None;
                };
                if arg.name.is_some() || !self.resolves_to_base(name, scope) {
                    return None;
                }
                let mode = self.proven_na_scalar_mode_at(&arg.value, scope, depth + 1)?;
                match crate::semantic_lists::bare_name(name) {
                    "c" => Some(mode),
                    "any" | "all"
                        if matches!(mode, Mode::Logical | Mode::Integer | Mode::Double) =>
                    {
                        Some(Mode::Logical)
                    }
                    "sum"
                        if matches!(
                            mode,
                            Mode::Logical | Mode::Integer | Mode::Double | Mode::Complex
                        ) =>
                    {
                        Some(match mode {
                            Mode::Double => Mode::Double,
                            Mode::Complex => Mode::Complex,
                            _ => Mode::Integer,
                        })
                    }
                    "as.logical" => Some(Mode::Logical),
                    "as.integer" => Some(Mode::Integer),
                    "as.numeric" | "as.double" => Some(Mode::Double),
                    "as.character" => Some(Mode::Character),
                    "as.complex" => Some(Mode::Complex),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Emit RY001/RY003/RY002 for a condition already inferred as `ct`.
    ///
    /// `diagnostic_start` is the `diagnostics` length captured before that
    /// inference. An RY100 reported inside the condition already covers the
    /// same span, so it suppresses the RY001 and RY003 arms below (RY002's
    /// length rule is not gated on it).
    ///
    /// RY002 fires for `ConditionContext::If` only. The rule table scopes that
    /// code to `if` conditions, and the `while` arm has never carried it.
    fn emit_condition_diagnostics(
        &mut self,
        cond: &Expr,
        ct: RType,
        scope: &Scope,
        diagnostic_start: usize,
        proven_na_syntax: bool,
        ctx: ConditionContext,
    ) {
        let has_ry100 = self.diagnostics[diagnostic_start..]
            .iter()
            .any(|diagnostic| diagnostic.code == "RY100");
        let condition = condition_diagnostic(&ct);
        // A character literal condition is decidable where the type is
        // not: R's coercion accepts exactly eight string spellings, and
        // every other string errors with "argument is not interpretable
        // as logical". The scalar character type alone no longer proves
        // this (the value may be an accepted literal), so a proven
        // non-coercible literal re-establishes the diagnostic here.
        let invalid_string_literal = matches!(ct.mode, Mode::Character)
            && matches!(ct.length(), Length::One)
            && condition_string_literal(cond, scope)
                .is_some_and(|value| !r_condition_string_is_accepted(value));
        // A proven scalar `NA` condition (issue #354) is decidable from
        // syntax where the mode alone is not: a logical `NA` has the
        // valid condition mode, and the typed NAs look like ordinary
        // numeric or character scalars. The whole condition being a
        // definite RY119 cast is the same proof through the cast's own
        // range evidence: RY119 is emitted only by
        // `emit_integer_range_loss`, exclusively for proven out-of-range
        // `as.integer()` casts, so a scalar result carrying one at the
        // condition's own span is `NA_integer_`. A longer cast result
        // (`as.integer(c(1, 1e10))`) is a length error instead, so the
        // scalar length is part of the proof.
        // Structural as well as diagnostic: the condition itself must
        // be an `as.integer()` call, so reusing the RY119 code at some
        // other span in the future cannot forge this proof.
        let is_as_integer_call = matches!(
            cond,
            Expr::Call { func, .. }
                if ident_name(func).is_some_and(|name| {
                    crate::semantic_lists::bare_name(name) == "as.integer"
                })
        );
        let proven_na = proven_na_syntax
            || (matches!(ct.length(), Length::One)
                && is_as_integer_call
                && self.diagnostics[diagnostic_start..]
                    .iter()
                    .any(|diagnostic| {
                        diagnostic.code == "RY119" && diagnostic.span == span_of(cond)
                    }));
        // Preserve the established if-only logical-vector RY002 rule.
        // Other proven multi-value conditions use RY001, never RY003.
        // A proven lower bound above one (issue #649) is the same proof
        // without an exact count to print.
        if ctx.allows_length_rule()
            && matches!(ct.mode, Mode::Logical)
            && ct.length().proven_above_one()
        {
            self.emit(
                Severity::Warning,
                span_of(cond),
                "RY002",
                match ct.length() {
                    Length::AtLeast(n) => format!(
                        "`if` condition has length at least {n}; R requires a length-1 condition"
                    ),
                    _ => format!(
                        "`if` condition has length {}; R requires a length-1 condition",
                        ct.length()
                    ),
                },
            );
        } else if (matches!(condition, Some(ConditionDiagnostic::Invalid))
            || invalid_string_literal
            || proven_na)
            && !has_ry100
        {
            self.emit(
                Severity::Warning,
                span_of(cond),
                "RY001",
                if proven_na {
                    format!(
                        "{} condition is always `NA`; R errors on an `NA` condition",
                        ctx.noun()
                    )
                } else {
                    format!(
                        "{} condition is `{}`, expected length-1 logical (or a value R coerces to logical)",
                        ctx.noun(),
                        ct
                    )
                },
            );
        } else if matches!(condition, Some(ConditionDiagnostic::Numeric))
            && !has_ry100
            && !self.is_numeric_truthiness_idiom(cond, scope)
        {
            self.emit(
                Severity::Info,
                span_of(cond),
                "RY003",
                format!(
                    "{} condition is `{}`; R coerces nonzero to TRUE",
                    ctx.noun(),
                    ct.mode
                ),
            );
        }
    }

    /// Emit RY001 for a `switch` EXPR selector R provably rejects.
    ///
    /// `switch` requires EXPR to be a length-1 vector and errors with
    /// "EXPR must be a length 1 vector" otherwise — the crash a
    /// find-or-NULL helper's NULL component produces at an unguarded
    /// call site (issue #362). Only proven-bad lengths fire (see
    /// [`switch_expr_length_rejected`]); every unproven length stays
    /// silent, and a preceding `is.null` guard narrows the NULL member
    /// away before this check runs. The message states the length
    /// requirement only: the selector's MODE never proves the error (R
    /// accepts a length-1 vector of every mode, a length-1 list
    /// included), so naming accepted modes would understate the rule.
    /// Takes the already-extracted selector span: callers either have it
    /// (`Expr::Null`'s) or pass `span_of` of the selector expression.
    pub(super) fn emit_switch_expr_diagnostic(&mut self, span: Span, selector_type: &RType) {
        if switch_expr_length_rejected(selector_type) {
            self.emit(
                Severity::Warning,
                span,
                "RY001",
                format!(
                    "`switch` EXPR is `{}`, which is not a length-1 vector; R errors with \"EXPR must be a length 1 vector\"",
                    selector_type
                ),
            );
        }
    }

    /// The authored-default half of the `switch` selector check
    /// (#323): a selector that is still the enclosing function's
    /// defaulted formal (`scope.is_default_parameter` — a rebind,
    /// `match.arg` included, clears that marker) takes the
    /// default's value on the no-argument call path, so a default
    /// whose length is proven not one errors there even though
    /// supplied arguments keep the binding's own type opaque. A
    /// selector already narrowed to length one needs no second
    /// say. The frame lookup stops at the innermost function
    /// whose formals contain the name, so an inner formal shadows
    /// an outer default. Scope: body reads only — a selector read
    /// inside a sibling formal's default is reached through the
    /// ordinary dynamic path, not this check. The write guard is
    /// flow-insensitive over each frame's whole body, so a write
    /// after the read (or a closure-local write in a nested
    /// frame) also suppresses the warning: conservative misses,
    /// never false positives.
    pub(super) fn check_switch_authored_default_selector(
        &mut self,
        selector_expr: &Expr,
        selector_type: &RType,
        scope: &Scope,
    ) {
        let Expr::Ident { name, .. } = selector_expr else {
            return;
        };
        if selector_type.length() == Length::One
            || switch_expr_length_rejected(selector_type)
            || !scope.is_default_parameter(name)
        {
            return;
        }
        // The innermost frame whose formals contain the name owns
        // the default. A write in any frame from this read
        // through that owner may have replaced the default before
        // the read (a branch-local `type <- type[1L]` guard
        // rejoins with the marker intact); writes further out
        // bind a different variable the owner shadows.
        let Some(owner) = self
            .enclosing_formals
            .iter()
            .rposition(|frame| frame.names.contains(name))
        else {
            return;
        };
        if self.enclosing_formals[owner..]
            .iter()
            .any(|frame| frame.body_writes.may_write(semantic_argument_name(name)))
        {
            return;
        }
        let Some(default_type) = self.enclosing_formals[owner].authored_defaults.get(name) else {
            return;
        };
        // A non-NULL guard on the formal keeps a NULL default from this
        // read (#970). `if (is.null(x)) return()` and `!is.null(x) &&`
        // leave the formal narrowed and exactly opaque; a mode test that
        // NULL fails (`is.character(x)`, `is.numeric(x)`) leaves it
        // narrowed to that mode. A guard that keeps NULL possible
        // (`is.null(x)`, `inherits(x, "NULL")`) leaves a NULL or classed
        // opaque type instead.
        if default_type.mode == Mode::Null
            && scope.narrowed_bindings.contains(name)
            && guard_excludes_null(selector_type)
        {
            return;
        }
        if switch_expr_length_rejected(default_type) {
            let name = semantic_argument_name(name);
            self.emit(
                Severity::Warning,
                span_of(selector_expr),
                "RY001",
                format!(
                    "`switch` EXPR is formal `{name}`, whose default is `{default_type}`, which is not a length-1 vector; calling without `{name}` errors with \"EXPR must be a length 1 vector\" (use `match.arg()` to select from the default)"
                ),
            );
        }
    }
}

/// The diagnostic family appropriate for a known condition type. Opaque
/// conditions deliberately remain silent: the runtime value may be logical.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConditionDiagnostic {
    Invalid,
    Numeric,
}

/// The statement form a condition appears in. It fixes the noun used in
/// RY001/RY003 messages and whether RY002 applies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConditionContext {
    If,
    Loop,
}

impl ConditionContext {
    fn noun(self) -> &'static str {
        match self {
            ConditionContext::If => "`if`",
            ConditionContext::Loop => "loop",
        }
    }

    /// RY002 is an `if`-only rule; see `emit_condition_diagnostics`.
    fn allows_length_rule(self) -> bool {
        matches!(self, ConditionContext::If)
    }
}

/// R's `if`/`while` coercion accepts more than logical scalars: numeric
/// and raw values coerce numerically, a complex scalar coerces by OR
/// over its real and imaginary components, and a character scalar
/// coerces only when its text is one of the eight accepted literals
/// (see `r_condition_string_is_accepted`). A scalar of these modes whose
/// value is not statically known MAY therefore be a valid condition, so
/// the type alone does not prove it invalid — this is an uncertainty
/// boundary, not a validity claim: the untracked value may equally be a
/// runtime error (non-literal character text, or NA values such as
/// `NA_complex_`, which `if` rejects in the "not interpretable" family;
/// a syntactically proven `NA` re-establishes the diagnostic in
/// `emit_condition_diagnostics`, while an untracked one stays silent).
/// Proven-wrong lengths stay wrong regardless of mode: a zero-length
/// condition errors ("argument is of length zero") and a known length
/// above one errors ("the condition has length > 1").
fn is_coercible_scalar_condition_mode(t: &RType) -> bool {
    matches!(t.mode, Mode::Character | Mode::Complex | Mode::Raw)
        && matches!(t.length(), Length::One | Length::Unknown | Length::Nonempty)
}

/// Whether the expression syntactically contains an `NA` literal: the
/// cheap, scope-free precondition for the proven-NA proof.
fn contains_na_literal(expr: &Expr) -> bool {
    use std::ops::ControlFlow;
    ry_core::walk::walk_expr(expr, ry_core::walk::Walk::ALL, |node, _| match node {
        ry_core::walk::AstNode::Expr(Expr::Na(..)) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(ry_core::walk::Descend::Into),
    })
    .is_break()
}

/// A scalar literal with no class and no evaluation beyond itself, so
/// an operator over it cannot dispatch to an `Ops` method. A negated
/// numeric literal keeps that property through the primitive `-`.
fn plain_scalar_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Logical(..) | Expr::Integer(..) | Expr::Double(..) | Expr::String(..) => true,
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr: inner,
            ..
        } => matches!(inner.as_ref(), Expr::Integer(..) | Expr::Double(..)),
        _ => false,
    }
}

/// A plain double literal, optionally negated (finite or not; callers
/// that need finiteness check it separately).
fn plain_double_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Double(..) => true,
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr: inner,
            ..
        } => matches!(inner.as_ref(), Expr::Double(..)),
        _ => false,
    }
}

/// A finite numeric scalar literal, for arithmetic that must propagate
/// a proven `NA` exactly: an infinite operand can turn `NA * Inf`
/// into `NaN` instead.
fn plain_numeric_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Logical(..) | Expr::Integer(..) => true,
        Expr::Double(value, _) => value.is_finite(),
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr: inner,
            ..
        } => plain_numeric_literal(inner),
        _ => false,
    }
}

/// Decoded character text from a literal or a binding with a known value.
/// The parser decodes escapes and removes redundant parentheses.
pub(super) fn condition_string_literal<'a>(cond: &'a Expr, scope: &'a Scope) -> Option<&'a str> {
    match cond {
        Expr::String(value, _) => Some(value),
        Expr::Ident { name, .. } => scope.known_string(name),
        _ => None,
    }
}

/// Whether R's `if`/`while` coercion accepts this character text. The
/// runtime path matches exactly these eight spellings; every other
/// string — including `"NA"`, `"1"`, `""`, and whitespace-padded
/// variants — errors with "argument is not interpretable as logical".
/// Note the `"NA"` boundary: `as.logical("NA")` itself returns `NA`
/// without error, and it is USING that logical `NA` as a condition that
/// errors with "missing value where TRUE/FALSE needed" (the proven-NA
/// arm of `emit_condition_diagnostics`). The `if`/`while` coercion path
/// rejects the `"NA"` string before any of that happens, so it stays in
/// this rule's proven-invalid set.
fn r_condition_string_is_accepted(value: &str) -> bool {
    matches!(
        value,
        "T" | "TRUE" | "true" | "True" | "F" | "FALSE" | "false" | "False"
    )
}

/// Classify a condition without losing the member-level information carried
/// by unions. In particular, `integer | double` is numeric truthiness, while
/// `integer | list` is invalid.
pub(crate) fn condition_diagnostic(t: &RType) -> Option<ConditionDiagnostic> {
    if matches!(t.length(), Length::Zero) || t.length().proven_above_one() {
        return Some(ConditionDiagnostic::Invalid);
    }

    match t.mode {
        Mode::Logical => None,
        Mode::Integer | Mode::Double => Some(ConditionDiagnostic::Numeric),
        // `if (e)` and `if (quote(a))` error in R; not modeled yet.
        Mode::Opaque | Mode::Environment | Mode::Language => None,
        Mode::Union => {
            let members = t.members()?;
            let mut numeric = false;
            let mut invalid = false;
            // A coercible scalar branch (character, complex, raw) with an
            // untracked value: its runtime story may differ from numeric
            // truthiness (character literal gate, complex component-OR,
            // raw byte truthiness).
            let mut coercible_member = false;
            // A possibly-valid branch (logical or opaque member) silences
            // its siblings EXCEPT a proven zero-length one (below). The
            // collected flag replaces the old mid-loop `return None`,
            // which let member order decide: a logical member visited
            // after an invalid sibling discarded the invalidity.
            let mut quiet_member = false;
            // A member R rejects with "argument is of length zero" no
            // matter what its mode is (a zero-length member is always
            // condition-invalid, see the length guard above). This is the
            // NULL-propagation path of issue #362: a find-or-NULL helper's
            // `character | NULL` union reaches an `if`/`while` condition
            // either directly (`NULL` member) or through a comparison
            // (`logical<0> | logical<1>` from `where == "path"`). The
            // error on that branch is deterministic, the diagnostic
            // message displays the union (so the possibly-valid member is
            // visible, not claimed away), and the documented remedy — an
            // `is.null` guard — is exactly what the checker's narrowing
            // already models. Longer-than-one and wrong-mode members keep
            // the possibly-valid silence. Nested union members recurse
            // (see `carries_zero_length_leaf`), mirroring
            // `switch_expr_length_rejected`.
            let zero_length_member = members.iter().any(carries_zero_length_leaf);
            for member in members.iter() {
                match condition_diagnostic(member) {
                    Some(ConditionDiagnostic::Invalid) => {
                        invalid = true;
                    }
                    Some(ConditionDiagnostic::Numeric) => numeric = true,
                    // A logical branch is already an explicit condition, so
                    // preserve the existing silence for logical|numeric
                    // unions. An opaque branch is unknown for the same
                    // reason.
                    None if member.mode == Mode::Logical
                        || member.mode.is_unknown_or_non_vector() =>
                    {
                        quiet_member = true;
                    }
                    // A coercible scalar branch is not itself invalid, but
                    // it does not silence the union either: a sibling
                    // member that R provably rejects (a list, zero length,
                    // or a length above one) still flags the condition, and
                    // paired with a numeric member the RY003 message would
                    // misdescribe the coercible case, so the union goes
                    // quiet instead.
                    None if is_coercible_scalar_condition_mode(member) => {
                        coercible_member = true;
                    }
                    None => {}
                }
            }
            if invalid && (!quiet_member || zero_length_member) {
                Some(ConditionDiagnostic::Invalid)
            } else if quiet_member || (numeric && coercible_member) {
                None
            } else {
                numeric.then_some(ConditionDiagnostic::Numeric)
            }
        }
        _ if is_coercible_scalar_condition_mode(t) => None,
        _ => Some(ConditionDiagnostic::Invalid),
    }
}

/// Whether R provably rejects this value as a `switch(EXPR, ...)`
/// selector. `switch` evaluates EXPR first and requires a length-1
/// vector, erroring with "EXPR must be a length 1 vector" for NULL,
/// any zero-length value, and any known length above one. Unlike an
/// `if` condition, the selector's MODE is almost unconstrained — a
/// length-1 character or number is the idiomatic shape and R also
/// accepts scalars of every other vector mode (a length-1 list is
/// even legal, if useless) — so only the length dimension can prove
/// the error, and every unproven length (`Unknown`, `Nonempty`) stays
/// silent. A proven non-one length rejects every mode, unknown and
/// non-vector included: R gives the same error for environments,
/// language objects, and functions whose `length()` is not one.
/// Unions distribute: any member with a proven-bad length
/// flags the call, which is how a find-or-NULL helper's
/// `character | NULL` return reaches the selector (issue #362).
pub(crate) fn switch_expr_length_rejected(t: &RType) -> bool {
    match t.mode {
        Mode::Union => t
            .members()
            .as_ref()
            .is_some_and(|members| members.iter().any(switch_expr_length_rejected)),
        _ => matches!(t.length(), Length::Zero) || t.length().proven_above_one(),
    }
}

/// Whether this type carries a proven zero-length leaf — directly, or
/// inside nested union members. Union construction flattens
/// (`union_of`), but `RType::union` keeps exactly the members it is
/// given, so a nested union with a zero-length leaf matters as much as
/// a direct one. Recursion discipline mirrors the sibling
/// [`switch_expr_length_rejected`].
fn carries_zero_length_leaf(t: &RType) -> bool {
    match t.mode {
        Mode::Union => t
            .members()
            .as_ref()
            .is_some_and(|members| members.iter().any(carries_zero_length_leaf)),
        _ => matches!(t.length(), Length::Zero),
    }
}

/// Whether a guard-narrowed type proves the value is not NULL: exactly
/// opaque (what a non-NULL guard leaves on an opaque formal) or a concrete
/// mode, or a union of them, that NULL never has. A classed opaque type
/// (`inherits(x, "NULL")`) proves nothing.
pub(crate) fn guard_excludes_null(ty: &RType) -> bool {
    if ty.mode.is_unknown() {
        return ty.length().min_possible() >= 1
            || (ty.length() == Length::Unknown && ty.class() == ClassVector::unknown());
    }
    match ty.mode {
        Mode::Null => false,
        Mode::Union => ty.members().is_some_and(|members| {
            members.iter().all(|member| {
                !member.mode.is_unknown() && !matches!(member.mode, Mode::Null | Mode::Union)
            })
        }),
        _ => true,
    }
}
