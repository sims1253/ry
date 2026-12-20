use super::*;
use crate::higher_order::S3MethodSource;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr};
use std::ops::ControlFlow;

mod method_screens;
mod scalar_guards;

pub(crate) use method_screens::{
    LengthMethod, MethodScreens, body_is_storage_length, is_arithmetic_method_name,
};
pub(crate) struct OperandEvidence {
    pub known_null: bool,
    pub dispatchable_null: bool,
    pub plain_vectors: bool,
    pub lhs_origin: Option<crate::value_origin::ValueOrigin>,
    pub rhs_origin: Option<crate::value_origin::ValueOrigin>,
}

impl Checker {
    pub(crate) fn infer_binop(
        &mut self,
        op: BinOpKind,
        lt: RType,
        rt: RType,
        span: Span,
        operand_proof: OperandEvidence,
        scope: &mut Scope,
    ) -> RType {
        let s7_dispatches =
            op.is_arithmetic() && self.s7_operator_may_dispatch(op_symbol(op), &[&lt, &rt], span);
        let mut result = self.infer_binop_value(op, lt, rt, span, operand_proof, scope);
        // An arithmetic result is never a function, even when its mode is
        // unknown (#972). Only an arithmetic method could return a closure.
        // The installed packages' methods (`Ops.ts`, `Ops.Date`, ...) never
        // do, so only one the project defines keeps the result opaque. A
        // rebound operator (`` `*` <- function(a, b) identity ``) may return
        // anything.
        if op.is_arithmetic() {
            self.mark_arithmetic_non_function(&mut result, op_symbol(op), s7_dispatches, scope);
        }
        result
    }

    pub(super) fn mark_arithmetic_non_function(
        &self,
        result: &mut RType,
        symbol: &str,
        s7_dispatches: bool,
        scope: &Scope,
    ) {
        if result.mode.is_unknown()
            && !self.method_screens().arithmetic
            && !s7_dispatches
            && !ops_chooser::operator_rebound(self, symbol, scope)
        {
            result.value_facts.non_function = true;
        }
    }

    /// Whether `lt <op> rt` is arithmetic on a known environment or language
    /// value (such as a formula) whose unknown class cannot dispatch to any
    /// `Ops` or operator method, and whose counterpart is classless.
    fn non_numeric_value_kind_arithmetic(
        &self,
        op: BinOpKind,
        lt: &RType,
        rt: &RType,
        scope: &Scope,
    ) -> bool {
        let is_non_numeric_kind = |ty: &RType| {
            matches!(ty.mode, Mode::Environment | Mode::Language)
                && (ty.class.is_classless() || ty.class.is_unknown())
        };
        let counterpart_safe = |ty: &RType| {
            is_non_numeric_kind(ty)
                || (!ty.mode.is_unknown() && ty.mode != Mode::Union && ty.class.is_classless())
        };
        (is_non_numeric_kind(lt) || is_non_numeric_kind(rt))
            && counterpart_safe(lt)
            && counterpart_safe(rt)
            && !self.fn_table.may_install_bindings
            && !self.method_screens().arithmetic
            && !scope.has_open_search_path()
            && !ops_chooser::operator_rebound(self, op_symbol(op), scope)
    }

    fn infer_binop_value(
        &mut self,
        op: BinOpKind,
        lt: RType,
        rt: RType,
        span: Span,
        operand_proof: OperandEvidence,
        scope: &mut Scope,
    ) -> RType {
        scope.invalidate_literal_values_for_dispatch(&lt);
        scope.invalidate_literal_values_for_dispatch(&rt);
        let OperandEvidence {
            known_null: known_null_is_actionable,
            dispatchable_null,
            plain_vectors,
            lhs_origin,
            rhs_origin,
        } = operand_proof;
        if matches!(op, BinOpKind::Colon) {
            // `Expr::BinOp` inference handles `:` with its endpoint syntax;
            // types alone cannot rule out a factor interaction.
            scope.invalidate_ops_environment();
            return lt.seq(rt, false);
        }
        // Membership returns one logical per LHS element, regardless of RHS length.
        if matches!(op, BinOpKind::In) {
            scope.invalidate_ops_environment();
            return RType::new(Mode::Logical, lt.length);
        }
        // S7 signatures dispatch on both arguments through the `Ops` bridge.
        // Keep a specific S3 method (`+.widget`) when its precedence over the
        // bridge is proven (exact first class, no competing classed counterpart).
        if self.s7_operator_may_dispatch(op_symbol(op), &[&lt, &rt], span)
            && !self.specific_s3_operator_beats_s7(op_symbol(op), &[&lt, &rt])
        {
            scope.invalidate_ops_environment();
            return RType::unknown();
        }
        // Base R has no arithmetic `Ops` method for environments or formulas,
        // so `e + 1` and `fm + 1` error with "non-numeric argument to binary
        // operator" whenever no project/imported arithmetic method, attached
        // package, rebound operator, or classed counterpart can intercept it
        // (#1010).
        if op.is_arithmetic() && self.non_numeric_value_kind_arithmetic(op, &lt, &rt, scope) {
            scope.invalidate_ops_environment();
            let mut related = Vec::new();
            if matches!(lt.mode, Mode::Environment | Mode::Language)
                && let Some(origin) = &lhs_origin
            {
                origin.push_related(&mut related);
            }
            if matches!(rt.mode, Mode::Environment | Mode::Language)
                && let Some(origin) = &rhs_origin
            {
                origin.push_related(&mut related);
            }
            self.emit_related(
                Severity::Error,
                span,
                "RY040",
                format!(
                    "cannot apply arithmetic op to `{}` and `{}`",
                    lt.mode, rt.mode
                ),
                related,
            );
            return RType::unknown();
        }
        // Primitive operators dispatch through `+.foo` then the `Ops.foo`
        // group generic before the storage-mode rules below; a miss is
        // silent, as in R -- the primitive itself is the fallback (issue
        // #165). A dynamically classed value is likewise not proof that
        // the primitive is invalid: its runtime class may provide a
        // method from another package.
        if let Some(dispatched) = self.try_s3_binop_dispatch(op, &lt, &rt, plain_vectors, scope) {
            match dispatched {
                ops_chooser::Dispatch::Value(result) => return result,
                ops_chooser::Dispatch::IncompatiblePrimitive {
                    left_method,
                    right_method,
                } => {
                    self.emit(
                        Severity::Warning,
                        span,
                        "RY051",
                        format!("incompatible S3 methods `{left_method}` and `{right_method}` for `{}`; R uses the primitive operator", op_symbol(op)),
                    );
                    let result_class = primitive_arith_class(&lt, &rt);
                    // Primitive fallback does not call Ops.factor or
                    // Ops.data.frame. Comparison and logical primitives drop
                    // the class.
                    let mut result = self.infer_primitive_binop(
                        op,
                        lt.with_class(ClassVector::empty()),
                        rt.with_class(ClassVector::empty()),
                        span,
                        known_null_is_actionable,
                        dispatchable_null,
                        scope.unseen_callee_argument,
                        lhs_origin.as_ref(),
                        rhs_origin.as_ref(),
                    );
                    if op.is_arithmetic() && !result.mode.is_unknown() {
                        result.class = result_class;
                    }
                    return result;
                }
            }
        }
        // The opaque base `Ops.data.frame` stub falls through to schema
        // modeling. Resolve overrides and conflicting methods first: they
        // need not return a data frame.
        if let Some(result) = data_frame_binop_result(op, &lt, &rt) {
            return result;
        }
        if op.is_arithmetic() && (lt.class.contains("factor") || rt.class.contains("factor")) {
            return self.infer_factor_arithmetic(&lt, Some(&rt), span);
        }
        // No method returned a value. Without an `Ops` method R's primitive
        // attribute rule decides the class. A modeled base method that falls
        // through here (`Ops.Date`) is still what R calls, so checks keep the
        // storage model's classless state and facts export it as unknown.
        // Union members reach the primitive undispatched (`arith_atomic`).
        let fallback_class =
            (op.is_arithmetic() && lt.mode != Mode::Union && rt.mode != Mode::Union).then(|| {
                let symbol = op_symbol(op);
                if self.ops_method_may_apply(symbol, &lt, scope)
                    || self.ops_method_may_apply(symbol, &rt, scope)
                {
                    ClassVector::storage_proxy()
                } else {
                    primitive_arith_class(&lt, &rt)
                }
            });
        let mut result = self.infer_primitive_binop(
            op,
            lt,
            rt,
            span,
            known_null_is_actionable,
            dispatchable_null,
            scope.unseen_callee_argument,
            lhs_origin.as_ref(),
            rhs_origin.as_ref(),
        );
        if let Some(class) = fallback_class
            && !result.mode.is_unknown()
        {
            result.class = class;
        }
        result
    }

    /// Whether a `:` endpoint is a numeric or logical literal, possibly
    /// negated by base `-`, so it cannot be a factor. `f1:f2` builds a
    /// factor interaction only when both endpoints are factors. Inferred
    /// class vectors are not used as that proof: `c(factor("a"))`,
    /// `attr<-`, `oldClass<-` and similar routes can yield a factor whose
    /// inferred class is plain.
    pub(crate) fn colon_literal_endpoint(&self, expr: &Expr, scope: &Scope) -> bool {
        match expr {
            Expr::Integer(..) | Expr::Double(..) | Expr::Logical(..) => true,
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            } => {
                // The negation must provably be base `-`: an attached
                // package with an open search path (`library(stats)`) may
                // mask it, so `(-1):n` then proves nothing while `1:n`
                // still does. `:` itself only yields to an explicit mask,
                // as the literal-range path did before #648; this check
                // is stricter, which errs toward silence.
                self.resolves_to_base("-", scope)
                    && !self.has_explicit_operator_mask("-", "`-`", scope)
                    && self.colon_literal_endpoint(expr, scope)
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn infer_primitive_binop(
        &mut self,
        op: BinOpKind,
        lt: RType,
        rt: RType,
        span: Span,
        known_null_is_actionable: bool,
        dispatchable_null: bool,
        unseen_callee_argument: bool,
        lhs_origin: Option<&crate::value_origin::ValueOrigin>,
        rhs_origin: Option<&crate::value_origin::ValueOrigin>,
    ) -> RType {
        let is_compare = is_comparison(op);
        let is_logic = matches!(
            op,
            BinOpKind::And | BinOpKind::AndAnd | BinOpKind::Or | BinOpKind::OrOr
        );
        if is_compare {
            // Snapshot the operand modes for diagnostics before `compare`
            // consumes lt/rt by value.
            let lt_mode = lt.mode;
            let rt_mode = rt.mode;
            let compares_factor = lt.class.contains("factor") || rt.class.contains("factor");
            // R compares atomic list leaves element-wise for both equality
            // and ordering (`list(1, 2) > 1`). Unknown list element shapes
            // stay opaque; only proven-invalid leaves may produce RY030.
            let comparable_lt = equality_list_leaf_type(&lt).unwrap_or_else(|| lt.clone());
            let comparable_rt = equality_list_leaf_type(&rt).unwrap_or_else(|| rt.clone());
            if let Some(t) = comparable_lt.compare(comparable_rt) {
                // RY033: warn about ordering a character value against a
                // non-character one. R coerces the other operand to
                // character, then compares lexicographically (`"9" > 14`
                // is TRUE), which is rarely the programmer's intent.
                // `==`/`!=` compare the same strings for equality, which
                // gives the intended answer for integer, logical and
                // integer-valued double operands (`Sys.getenv("X") == 1`,
                // `flag == "array"`), so they stay quiet (#699).
                let is_ordering = !matches!(op, BinOpKind::Eq | BinOpKind::Ne);
                if is_ordering
                    && lt_mode.is_atomic()
                    && rt_mode.is_atomic()
                    && (lt_mode == Mode::Character) != (rt_mode == Mode::Character)
                    && !compares_factor
                {
                    let coerced_mode = if lt_mode == Mode::Character {
                        rt_mode
                    } else {
                        lt_mode
                    };
                    self.emit(
                        Severity::Warning,
                        span,
                        "RY033",
                        format!(
                            "comparing `{}` with `{}`; R coerces the `{}` value to character and compares lexicographically, which is rarely intended",
                            lt_mode, rt_mode, coerced_mode
                        ),
                    );
                }
                return t;
            }
            self.emit(
                Severity::Error,
                span,
                "RY030",
                format!("cannot compare `{}` with `{}`", lt_mode, rt_mode),
            );
            return RType::unknown();
        }
        if is_logic {
            let lt_mode = lt.mode;
            let rt_mode = rt.mode;
            // Tidyselect allows combining string column selectors with `&`/`|`
            // (`select = "a" | "b"`, `"a" & !"b"`). Keep `&&`/`||` and
            // non-character invalid operands checked (#969).
            let unseen_tidyselect_char =
                unseen_callee_argument && matches!(op, BinOpKind::And | BinOpKind::Or);
            let bad_mode = |mode: Mode| {
                matches!(mode, Mode::List | Mode::Function)
                    || (!unseen_tidyselect_char && mode == Mode::Character)
            };
            if bad_mode(lt_mode) || bad_mode(rt_mode) {
                self.emit(
                    Severity::Error,
                    span,
                    "RY031",
                    format!("logical op applied to `{}` and `{}`", lt_mode, rt_mode),
                );
                return RType::unknown();
            }
            let length = if matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr) {
                Length::One
            } else {
                lt.length.binary(rt.length)
            };
            if matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr) {
                self.emit_scalar_logical_length(op, lt.length, span);
                self.emit_scalar_logical_length(op, rt.length, span);
            }
            return RType::new(Mode::Logical, length);
        }
        // Arithmetic.
        let lt_mode = lt.mode;
        let rt_mode = rt.mode;
        // Arithmetic with a known NULL is never a useful numeric operation:
        // base R returns a zero-length numeric vector for numeric operands
        // (and errors for some other modes).  Do this before the lattice
        // operation, which deliberately models that runtime result.  A
        // union that merely contains NULL remains speculative and is left to
        // the normal lattice path.
        if known_null_is_actionable
            && (matches!(lt_mode, Mode::Null) || matches!(rt_mode, Mode::Null))
        {
            let mut related = Vec::new();
            if matches!(lt_mode, Mode::Null)
                && let Some(origin) = lhs_origin
            {
                origin.push_related(&mut related);
            }
            if matches!(rt_mode, Mode::Null)
                && let Some(origin) = rhs_origin
            {
                origin.push_related(&mut related);
            }
            self.emit_related(
                Severity::Error,
                span,
                "RY040",
                "arithmetic with `NULL` produces `numeric(0)`; the operand is known to be NULL",
                related,
            );
            return RType::unknown();
        }
        let recycles = non_divisible_recycling(lt.length, rt.length);
        if let Some(t) = lt.arith_for(rt, op) {
            if let Some((lhs_len, rhs_len)) = recycles {
                self.emit(
                    Severity::Warning,
                    span,
                    "RY041",
                    format!(
                        "vector lengths {lhs_len} and {rhs_len} do not divide evenly; R will recycle with a warning"
                    ),
                );
            }
            return t;
        }
        if dispatchable_null {
            return RType::unknown();
        }
        let mut related = Vec::new();
        let offending = |mode: Mode| {
            !mode.is_unknown()
                && !matches!(
                    mode,
                    Mode::Integer | Mode::Double | Mode::Logical | Mode::Complex
                )
        };
        let lhs_bad = offending(lt_mode);
        let rhs_bad = offending(rt_mode);
        if lhs_bad && let Some(origin) = lhs_origin {
            origin.push_related(&mut related);
        }
        if rhs_bad && let Some(origin) = rhs_origin {
            origin.push_related(&mut related);
        }
        if !lhs_bad && !rhs_bad {
            if let Some(origin) = lhs_origin {
                origin.push_related(&mut related);
            }
            if let Some(origin) = rhs_origin {
                origin.push_related(&mut related);
            }
        }
        self.emit_related(
            Severity::Error,
            span,
            "RY040",
            format!(
                "cannot apply arithmetic op to `{}` and `{}`",
                lt_mode, rt_mode
            ),
            related,
        );
        RType::unknown()
    }

    pub(crate) fn infer_factor_arithmetic(
        &mut self,
        lhs: &RType,
        rhs: Option<&RType>,
        span: Span,
    ) -> RType {
        self.emit(
            Severity::Warning,
            span,
            "RY042",
            "arithmetic on a factor produces `NA`; operate on its levels or convert it explicitly",
        );
        // Ops.factor returns rep.int(NA, max(length(e1), length(e2))).
        let length = match (lhs.length, rhs.map_or(Length::Zero, |ty| ty.length)) {
            (Length::Zero, x) | (x, Length::Zero) => x,
            (a, b) => a.binary(b),
        };
        RType::new(Mode::Logical, length)
    }

    /// Resolve operator S3 dispatch for one operand: the operator's own
    /// method (`+.foo`), then `Ops.foo`, through the shared
    /// `s3_lookup_method` ladder. An unknown class on a concrete mode
    /// means any class vector may apply, so the result is unknowable.
    /// `operands` is the full operator argument list, which a stub
    /// signature is applied to.
    fn s3_dispatch_on_operand(
        &mut self,
        symbol: &str,
        operands: &[&RType],
        operand: &RType,
    ) -> Option<RType> {
        if operand.class.is_unknown() && !operand.mode.is_unknown() && operand.mode != Mode::Union {
            return Some(RType::unknown());
        }
        let guarded = operands.iter().any(|operand| operand.class.guarded);
        for class in operand
            .class
            .names
            .iter()
            .take(operand.class.len as usize)
            .flatten()
        {
            if &**class == "default" {
                continue;
            }
            for generic in [symbol, "Ops"] {
                match self.s3_lookup_method(generic, class) {
                    Some(S3MethodSource::Registered) => return Some(RType::unknown()),
                    Some(S3MethodSource::Project(slot)) => {
                        let result = self.s3_specific_or_group_return(generic == symbol, slot);
                        return Some(dispatch_result(guarded, result));
                    }
                    Some(S3MethodSource::Stub(sig)) => {
                        let arg_types = operands
                            .iter()
                            .map(|operand| (**operand).clone())
                            .collect::<Vec<_>>();
                        let result = self.apply_sig(&sig, &arg_types, &[]);
                        // A specific stub, or a group stub declaring a
                        // usable shape, is this operator's method.
                        if generic == symbol || !result.mode.is_unknown() {
                            return Some(dispatch_result(guarded, result));
                        }
                        // Only embedded base group methods have storage-mode
                        // models below. An opaque custom stub still wins over
                        // later classes, but its result is unknown.
                        let modeled_base = !ry_typeshed::has_user_stub(&self.user_stubs, "base")
                            && self
                                .typeshed
                                .s3_methods
                                .contains_key(&(generic.to_owned(), class.to_string()));
                        return if modeled_base {
                            None
                        } else {
                            Some(RType::unknown())
                        };
                    }
                    None => {}
                }
            }
        }
        None
    }

    pub(crate) fn try_s3_binop_dispatch(
        &mut self,
        op: BinOpKind,
        lhs: &RType,
        rhs: &RType,
        plain_vectors: bool,
        scope: &mut Scope,
    ) -> Option<ops_chooser::Dispatch> {
        // `:`, the pipes, and `%in%` are not S3 generics, and `&&`/`||`
        // are strictly logical short-circuit primitives that no `Ops`
        // method can intercept, so their diagnostics always fire.
        if matches!(
            op,
            BinOpKind::In
                | BinOpKind::Colon
                | BinOpKind::PipeForward
                | BinOpKind::PipeNative
                | BinOpKind::AndAnd
                | BinOpKind::OrOr
        ) {
            scope.invalidate_ops_environment();
            return None;
        }
        let symbol = op_symbol(op);
        if let Some(result) = ops_chooser::dispatch(self, symbol, lhs, rhs, plain_vectors, scope) {
            match &result {
                ops_chooser::Dispatch::Value(value) if !value.mode.is_unknown() => {}
                _ => scope.invalidate_ops_environment(),
            }
            return Some(result);
        }
        // Other operator methods may execute arbitrary code in the caller.
        scope.invalidate_ops_environment();
        // R resolves both sides before choosing an Ops method. Different
        // methods can fall back to the primitive, or be selected by
        // chooseOpsMethod; neither outcome justifies taking the left return
        // type. Include opaque group stubs in this identity check even though
        // their return shapes use the storage-mode fallback below.
        if [lhs, rhs].iter().any(|operand| {
            operand.class.is_unknown() && !operand.mode.is_unknown() && operand.mode != Mode::Union
        }) {
            return Some(ops_chooser::Dispatch::Value(RType::unknown()));
        }
        let left_method = self.s3_operator_method_identity(symbol, lhs);
        let right_method = self.s3_operator_method_identity(symbol, rhs);
        if matches!((&left_method, &right_method), (Some(left), Some(right)) if left != right) {
            return Some(ops_chooser::Dispatch::Value(RType::unknown()));
        }
        let operands = [lhs, rhs];
        operands
            .iter()
            .find_map(|operand| self.s3_dispatch_on_operand(symbol, &operands, operand))
            .map(ops_chooser::Dispatch::Value)
    }

    fn s3_operator_method_identity(
        &self,
        symbol: &str,
        operand: &RType,
    ) -> Option<(String, String)> {
        for class in operand
            .class
            .names
            .iter()
            .take(operand.class.len as usize)
            .flatten()
        {
            if &**class == "default" {
                continue;
            }
            for generic in [symbol, "Ops"] {
                if self.s3_lookup_method(generic, class).is_some() {
                    return Some((generic.to_owned(), class.to_string()));
                }
            }
        }
        None
    }

    /// Whether R may call an `Ops` or `symbol` method on `ty` instead of the
    /// primitive: a storage-proxy result of a modeled base method, or a
    /// classed value some method may apply to.
    pub(crate) fn ops_method_may_apply(&self, symbol: &str, ty: &RType, scope: &Scope) -> bool {
        ty.class.storage_proxy
            || (!ty.class.is_classless()
                && (self.s3_method_may_apply(symbol, ty, scope)
                    || self.s3_method_may_apply("Ops", ty, scope)))
    }

    /// The class a unary `-` or `!` result exports once no project method
    /// returned a value (#890): unknown through the storage proxy when an
    /// `Ops` method may apply (`-Sys.Date()`), else R's primitive rule.
    pub(crate) fn unary_fallback_class(
        &self,
        op: UnaryOpKind,
        operand: &RType,
        result_mode: Mode,
        scope: &Scope,
    ) -> Option<ClassVector> {
        let symbol = op.symbol();
        if result_mode.is_unknown() {
            return None;
        }
        // Union members reach the primitive undispatched, and a classed
        // member's class may survive, so only a provably classless union
        // keeps a known class.
        if operand.mode == Mode::Union {
            // `structure(x, class = )` sets the class on the union itself.
            let classed = std::iter::once(operand)
                .chain(operand.members.iter().flat_map(|members| members.iter()))
                .any(|member| member.class.storage_proxy || !member.class.is_classless());
            return classed.then(ClassVector::storage_proxy);
        }
        Some(if self.ops_method_may_apply(symbol, operand, scope) {
            ClassVector::storage_proxy()
        } else {
            primitive_unary_class(operand, result_mode)
        })
    }

    /// Whether a specific S3 operator method (`+.foo`, not group `Ops.foo`)
    /// provably takes precedence over an S7 `Ops` bridge on these operands.
    pub(super) fn specific_s3_operator_beats_s7(&self, symbol: &str, operands: &[&RType]) -> bool {
        fn exact_first_class(ty: &RType) -> Option<&str> {
            (ty.mode != Mode::Union
                && ty.class.known
                && !ty.class.guarded
                && !ty.class.storage_proxy
                && ty.class.len > 0)
                .then(|| ty.class.names[0].as_deref())
                .flatten()
                .filter(|cls| *cls != "default")
        }
        fn strictly_classless(ty: &RType) -> bool {
            ty.mode != Mode::Union && ty.class.is_classless() && !ty.class.storage_proxy
        }
        match operands {
            [single] => exact_first_class(single)
                .is_some_and(|cls| self.s3_lookup_method(symbol, cls).is_some()),
            [left, right] => match (exact_first_class(left), exact_first_class(right)) {
                (Some(cls), None) if strictly_classless(right) => {
                    self.s3_lookup_method(symbol, cls).is_some()
                }
                (None, Some(cls)) if strictly_classless(left) => {
                    self.s3_lookup_method(symbol, cls).is_some()
                }
                (Some(lc), Some(rc)) if lc == rc => self.s3_lookup_method(symbol, lc).is_some(),
                _ => false,
            },
            _ => false,
        }
    }

    pub(crate) fn try_s3_unary_dispatch(
        &mut self,
        op: UnaryOpKind,
        operand: &RType,
        span: Span,
    ) -> Option<RType> {
        let symbol = op.symbol();
        if self.s7_operator_may_dispatch(symbol, &[operand], span)
            && !self.specific_s3_operator_beats_s7(symbol, &[operand])
        {
            return Some(RType::unknown());
        }
        self.s3_dispatch_on_operand(symbol, &[operand], operand)
    }

    pub(crate) fn infer_short_circuit_binop(
        &mut self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        // RY103: `&&` / `||` coerce each operand to `logical(1)`, so both
        // sides are length-1 logical contexts. Scanning them here (rather
        // than recursing from the enclosing `if`) reports each site exactly
        // once no matter how the operators nest.
        self.check_class_equality_operand(lhs, scope);
        let lhs_loop_vector = self.loop_vector_operand(lhs, scope);
        let lhs_origin = self.value_origin_for_expr(lhs, scope);
        let lt = self.infer_boolean_operand(lhs, scope);
        let narrowing = self.extract_branch_narrowing(lhs, scope);
        let rhs_parameter_vector = self.short_circuit_parameter_vector(op, lhs, rhs, scope);
        let mut rhs_loop_vector = false;
        let rhs_origin;
        let rt = match op {
            BinOpKind::AndAnd | BinOpKind::OrOr => {
                let branch = if matches!(op, BinOpKind::AndAnd) {
                    NarrowingBranch::Then
                } else {
                    NarrowingBranch::Else
                };
                let mut rhs_scope = scope.clone();
                apply_narrowing_branch(&mut rhs_scope, &narrowing, branch);
                self.check_class_equality_operand(rhs, &rhs_scope);
                // A literal FALSE `&&` or TRUE `||` never evaluates its RHS.
                let rhs_unreachable = matches!(
                    (op, lhs),
                    (BinOpKind::AndAnd, Expr::Logical(false, _))
                        | (BinOpKind::OrOr, Expr::Logical(true, _))
                );
                rhs_loop_vector = !rhs_unreachable && self.loop_vector_operand(rhs, &rhs_scope);
                rhs_origin = self.value_origin_for_expr(rhs, &rhs_scope);
                let rt = self.infer_boolean_operand(rhs, &mut rhs_scope);
                merge_condition_assignments(scope, &rhs_scope, rhs);
                if !rhs_unreachable {
                    scope.uncertainty.prior_base_apply_rebinds |=
                        rhs_scope.uncertainty.prior_base_apply_rebinds;
                }
                self.merge_condition_identities(scope, &rhs_scope);
                rt
            }
            _ => {
                self.check_class_equality_operand(rhs, scope);
                rhs_origin = self.value_origin_for_expr(rhs, scope);
                self.infer_boolean_operand(rhs, scope)
            }
        };
        // A parameter guard relies on lazy short-circuit evaluation, so it
        // keeps its distinct warning below rather than the length-based one.
        let before = self.diagnostics.len();
        let known_null = known_null_arithmetic_operand(lhs, &rt, scope)
            || known_null_arithmetic_operand(rhs, &lt, scope);
        let dispatchable_null =
            dispatchable_null_operand(lhs, &rt) || dispatchable_null_operand(rhs, &lt);
        let result = self.infer_binop(
            op,
            lt,
            rt,
            span,
            OperandEvidence {
                known_null,
                dispatchable_null,
                plain_vectors: false,
                lhs_origin,
                rhs_origin,
            },
            scope,
        );
        if (lhs_loop_vector || rhs_loop_vector)
            && !ops_chooser::operator_rebound(self, op_symbol(op), scope)
            && !self.diagnostics[before..]
                .iter()
                .any(|diagnostic| diagnostic.code == "RY032")
        {
            self.emit(
                Severity::Warning,
                span,
                "RY032",
                format!(
                    "`{}` may receive an unclassed vector retained across a loop; R requires a single logical value",
                    op_symbol(op)
                ),
            );
        }
        // The parameter guess is opt-in RY130 (#973). It yields to any
        // RY032 on this operator, including the loop-vector one above.
        if let Some(unchecked) = rhs_parameter_vector
            && !self.diagnostics[before..]
                .iter()
                .any(|diagnostic| diagnostic.code == "RY032")
        {
            let lead = format!(
                "`{}` operand depends on a parameter whose length is not known to be 1",
                op_symbol(op)
            );
            match unchecked.distrusted_guard {
                Some((parameter, method)) => self.emit_related(
                    Severity::Warning,
                    span,
                    "RY130",
                    format!(
                        "{lead}; the `length({parameter}) == 1` guard is not trusted because `{}` may report 1 for a longer object",
                        method.name
                    ),
                    method.definition.into_iter().collect(),
                ),
                None => self.emit(
                    Severity::Warning,
                    span,
                    "RY130",
                    format!("{lead}; R errors at runtime for vector operands"),
                ),
            }
        }
        result
    }

    fn loop_vector_operand(&self, expr: &Expr, scope: &Scope) -> bool {
        if scope.loop_vector_bindings.is_empty() {
            return false;
        }
        let subject = match expr {
            Expr::Ident { name, .. } => Some(name.as_str()),
            Expr::BinOp { op, lhs, rhs, .. }
                if is_comparison(*op)
                    && !ops_chooser::operator_rebound(self, op_symbol(*op), scope)
                    && !self.project_defines_comparison_method() =>
            {
                let numeric = |expr: &Expr| match expr {
                    Expr::UnaryOp {
                        op: UnaryOpKind::Neg,
                        expr: value,
                        ..
                    } => {
                        is_numeric_literal(value)
                            && !ops_chooser::operator_rebound(self, "-", scope)
                    }
                    expr => is_numeric_literal(expr),
                };
                match (lhs.as_ref(), rhs.as_ref()) {
                    (Expr::Ident { name, .. }, rhs) if numeric(rhs) => Some(name.as_str()),
                    (lhs, Expr::Ident { name, .. }) if numeric(lhs) => Some(name.as_str()),
                    _ => None,
                }
            }
            _ => None,
        };
        subject.is_some_and(|name| {
            scope.loop_vector_bindings.contains(name) && !scope.is_scalar_asserted(name)
        })
    }

    /// Infer one direct `&&`/`||` operand while retaining its exact syntax
    /// span. This lets call-site checks distinguish a scalar boolean operand
    /// from a value nested inside that operand.
    fn infer_boolean_operand(&mut self, expr: &Expr, scope: &mut Scope) -> RType {
        let previous_boolean_context = self.boolean_context_span.replace(span_of(expr));
        let result = self.infer(expr, scope);
        self.boolean_context_span = previous_boolean_context;
        result
    }

    fn emit_scalar_logical_length(&mut self, op: BinOpKind, length: Length, span: Span) {
        // A lower bound counts as proof too: `length(x) > 1L && x %in% s`
        // narrows the right operand to at least two elements (#973).
        if !length.proven_above_one() {
            return;
        }
        let operand = match length {
            Length::AtLeast(n) => format!("an operand of length at least {n}"),
            length => format!("a length-{length} operand"),
        };
        let message = format!(
            "`{}` applied to {operand}; R requires a single logical value and raises an error",
            op_symbol(op),
        );
        self.emit(Severity::Warning, span, "RY032", message);
    }
}

/// Model the base `Ops.data.frame` method without losing the table's schema.
/// Comparisons produce a logical matrix-like object, for which opaque is the
/// least misleading v1 representation. Arithmetic computes unclassed column
/// results for a scalar counterpart; other cases retain names but not types.
fn data_frame_binop_result(op: BinOpKind, lhs: &RType, rhs: &RType) -> Option<RType> {
    let is_compare = is_comparison(op);
    let is_logic = matches!(
        op,
        BinOpKind::And | BinOpKind::AndAnd | BinOpKind::Or | BinOpKind::OrOr
    );
    if !(is_compare || is_logic || op.is_arithmetic()) {
        return None;
    }
    let (frame, other, frame_on_left) = if lhs.class.contains("data.frame") {
        (lhs, rhs, true)
    } else if rhs.class.contains("data.frame") {
        (rhs, lhs, false)
    } else {
        return None;
    };
    if is_compare || is_logic {
        return Some(RType::unknown());
    }
    let mut result = RType::new(Mode::List, frame.length).with_class(frame.class.clone());
    if let Some(schema) = &frame.columns {
        let scalar_primitive =
            other.class.known && other.class.len == 0 && matches!(other.length, Length::One);
        result = result.with_columns(Arc::new(ColumnSchema {
            columns: schema
                .columns
                .iter()
                .map(|(name, ty)| {
                    (
                        name.clone(),
                        if scalar_primitive && ty.class.known && ty.class.len == 0 {
                            // Ops.data.frame applies the operator to each
                            // column. Copying the input type misses coercion;
                            // classed columns may run arbitrary S3 methods.
                            let (left, right) = if frame_on_left {
                                (ty.clone(), other.clone())
                            } else {
                                (other.clone(), ty.clone())
                            };
                            left.arith_for(right, op).unwrap_or_else(RType::unknown)
                        } else {
                            RType::unknown()
                        },
                    )
                })
                .collect(),
            complete: schema.complete,
            locally_constructed: schema.locally_constructed,
        }));
    }
    Some(result)
}

/// The class attribute R's arithmetic primitive leaves on its result. R copies
/// attributes from the longer operand. At equal lengths it copies the right
/// operand's and then the left's, so a left class wins and a classless left
/// keeps the right class. An empty result carries none. Constructors may
/// retain `Known(1)`, so this compares exact counts; a nonempty-but-unknown
/// length has none.
fn primitive_arith_class(lt: &RType, rt: &RType) -> ClassVector {
    if lt.class.is_classless() && rt.class.is_classless() {
        return ClassVector::empty();
    }
    match (lt.length.exact(), rt.length.exact()) {
        (Some(0), _) | (_, Some(0)) => ClassVector::empty(),
        (Some(a), Some(b)) if a > b => lt.class.clone(),
        (Some(a), Some(b)) if b > a => rt.class.clone(),
        (Some(_), Some(_)) if lt.class.is_classless() => rt.class.clone(),
        (Some(_), Some(_)) if !lt.class.is_unknown() => lt.class.clone(),
        _ => ClassVector::unknown(),
    }
}

/// The class attribute R's unary `-` and `!` primitives leave on their
/// result: all of the operand's attributes when the result keeps its storage
/// mode (`-` on a number, `!` on a logical or raw vector, empty input
/// included), none after a coercion (`-TRUE` is a classless integer).
fn primitive_unary_class(operand: &RType, result_mode: Mode) -> ClassVector {
    if operand.class.is_classless() || result_mode != operand.mode {
        ClassVector::empty()
    } else {
        operand.class.clone()
    }
}

/// R evaluates assignments nested anywhere in a condition expression in the
/// current function environment. Short-circuit inference uses a cloned scope
/// to model guard narrowing, so copy just those assignment targets back (not
/// the guard refinement itself) after evaluating the RHS.
fn merge_condition_assignments(scope: &mut Scope, evaluated: &Scope, expr: &Expr) {
    if evaluated.uncertainty.literal_values {
        scope.invalidate_literal_values();
    }
    scope.uncertainty.effects |= evaluated.uncertainty.effects;
    scope.uncertainty.unseen_rebinds |= evaluated.uncertainty.unseen_rebinds;
    if evaluated.uncertainty.dynamic_bindings && !scope.uncertainty.dynamic_bindings {
        scope.invalidate_scalar_assertions();
    }
    // A call allowed before an assertion drops facts without the flag.
    scope.retain_scalar_assertions(|name| evaluated.scalar_asserted_bindings.contains(name));
    let mut names = HashSet::new();
    collect_condition_assignment_names(expr, &mut names);
    for name in names {
        if let Some(ty) = evaluated.get(&name) {
            scope.insert(name, ty.clone());
        }
    }
}

/// Records `expr`'s name only when it is a plain identifier binding;
/// complex targets (`d$k <- v`, `m[i] <- v`) bind no name at the
/// target itself.
fn insert_bound_name(expr: &Expr, names: &mut HashSet<String>) {
    if let Expr::Ident { name, .. } = expr {
        names.insert(name.clone());
    }
}

/// Records names bound by assignments nested anywhere in a condition
/// expression: the identifier LHS of expression-position `<-`/`<<-`
/// (descending into both operands, so a complex target like
/// `m[i <- f()]` still records `i`), and inside `{ ... }` value blocks,
/// plain assignments of any target shape (descending into the value)
/// plus bare expressions. Skips assignment targets, function bodies,
/// and the remaining statement forms (if, while, for, function
/// definitions, return), which cannot bind a name in the current
/// environment from inside a condition value.
pub(super) fn collect_condition_assignment_names(expr: &Expr, names: &mut HashSet<String>) {
    let _ = walk_expr(
        expr,
        Walk {
            assign_targets: false,
            // The `<-`/`<<-` LHS is walked, not pruned: base recursed
            // into it unconditionally.
            assign_operands: true,
            fn_bodies: false,
            ..Walk::ALL
        },
        |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
            match node {
                AstNode::Expr(Expr::BinOp {
                    op: BinOpKind::Assign | BinOpKind::SuperAssign,
                    lhs,
                    ..
                }) => insert_bound_name(lhs, names),
                // Any target shape: a complex target (`d$k <- v`) binds
                // no name at the target, but its value still can.
                AstNode::Stmt(Stmt::Assign { target, .. }) => {
                    insert_bound_name(target, names);
                }
                // Inside a `{ ... }` value, only assignments and bare
                // expressions can bind a name in the current
                // environment; control flow, definitions, and returns
                // cannot.
                AstNode::Stmt(
                    Stmt::If { .. }
                    | Stmt::While { .. }
                    | Stmt::For { .. }
                    | Stmt::FunctionDef { .. }
                    | Stmt::Return { .. },
                ) => return ControlFlow::Continue(Descend::Skip),
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        },
    );
}

/// Pins the traversal shape of [`collect_condition_assignment_names`]
/// to the hand-rolled recursion it replaced: short-circuit `&&`/`||`
/// operands are walked like base did, including `{ ... }` value blocks
/// whose statements bind in the current environment.
#[cfg(test)]
mod collect_condition_assignment_names_tests {
    use super::*;
    use std::collections::HashSet;

    /// Collects the names bound in the RHS operand of a `flag && ...`
    /// expression -- the position `merge_condition_assignments` scans.
    fn collected(operand_src: &str) -> HashSet<String> {
        let src = format!("flag && {operand_src}\n");
        let file = crate::tests::parse_file("cond_assign_test.R", &src);
        let [Stmt::Expr(Expr::BinOp { rhs, .. })] = file.stmts.as_slice() else {
            panic!("test source must be a single `flag && ...` expression");
        };
        let mut names = HashSet::new();
        collect_condition_assignment_names(rhs, &mut names);
        names
    }

    fn assert_exact(operand_src: &str, expected: &[&str]) {
        let found = collected(operand_src);
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(found, expected, "names from operand `{operand_src}`");
    }

    /// Assignments nested in an `&&`/`||` operand's value block bind in
    /// the current environment: both the identifier target `total` and
    /// the expression-position `delta` inside its value.
    #[test]
    fn records_assignments_inside_condition_value_blocks() {
        assert_exact(
            "({ total <- total + (delta <- f()); total })",
            &["total", "delta"],
        );
    }

    /// A non-identifier statement target (`d$k <- ...`) binds nothing
    /// itself, but its value still can: `y` must be recorded. A
    /// wildcard `Stmt(_) => Skip` callback arm pruned the whole
    /// statement -- the review blocker this pins.
    #[test]
    fn records_value_assignments_behind_complex_statement_targets() {
        assert_exact("{ d$k <- (y <- 1); TRUE }", &["y"]);
    }

    /// A bare expression statement inside a condition value block can
    /// itself carry an expression-position assignment.
    #[test]
    fn records_bare_expression_assignments_inside_condition_blocks() {
        assert_exact("{ (z <- 2); TRUE }", &["z"]);
    }

    /// The left operand of expression-position `<-`/`<<-` is walked
    /// (base recursed into it unconditionally), so a complex target
    /// like `m[i <- compute()]` still records `i`.
    #[test]
    fn walks_expression_position_assignment_lhs() {
        assert_exact("(m[i <- compute()] <- v)", &["i"]);
    }

    /// Negative controls: calls and index arguments are walked, while
    /// control statements inside value blocks stay pruned.
    #[test]
    fn prunes_control_statements_but_not_call_arguments() {
        assert_exact("g(a <- 1)", &["a"]);
        assert_exact("m[b <- 1]", &["b"]);
        assert_exact("{ for (q in 1:3) { w <- 1 }; TRUE }", &[]);
    }
}
