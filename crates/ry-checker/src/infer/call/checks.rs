//! Call-site argument lints: aggregate and math-function comparisons,
//! dimension and `rep()` shape checks, testthat self-comparison, and
//! `sprintf` arity.

use super::*;

impl Checker {
    /// RY093: a comparison directly inside `length()` / `nchar()` reads as
    /// an element guard but counts coercion results. `sum(x > 0)` is the
    /// idiomatic R way to count matches, so `sum` is deliberately excluded
    /// from this mis-parenthesization family.
    pub(super) fn check_comparison_inside_aggregate(
        &mut self,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
        call_span: Span,
        base_aggregate: bool,
    ) {
        if !matches!(lookup_name, "length" | "nchar") {
            return;
        }
        let Some(Expr::BinOp {
            op,
            lhs,
            rhs,
            span: comparison_span,
        }) = args.first().map(|arg| &arg.value)
        else {
            return;
        };
        if !is_comparison(*op) {
            return;
        }
        let proven_boolean_grep = lookup_name == "length"
            && self.boolean_context_span == Some(call_span)
            && base_aggregate
            && self.resolves_to_base(op_symbol(*op), scope)
            && !ops_chooser::operator_rebound(self, op_symbol(*op), scope)
            && self.proven_grep_position_call(*op, lhs, rhs, scope);
        if !proven_boolean_grep {
            let message = format!(
                "comparison is inside `{lookup_name}()`; compare `{lookup_name}(x)` instead"
            );
            self.emit(Severity::Warning, *comparison_span, "RY093", message);
        }
    }

    /// The result of ordinary `grep()` is a positive integer position for
    /// each match. Therefore `length(grep(...) > 0)` has the same boolean
    /// truth behavior as `length(grep(...)) > 0`, but only when `grep()` is
    /// proven to return positions. `value = TRUE` changes that contract to
    /// character results and remains under RY093.
    fn proven_grep_position_call(
        &self,
        op: BinOpKind,
        lhs: &Expr,
        rhs: &Expr,
        scope: &Scope,
    ) -> bool {
        let is_zero = |expr: &Expr| match expr {
            Expr::Integer(0, _) => true,
            Expr::Double(value, _) => *value == 0.0,
            _ => false,
        };
        let grep_expr = match op {
            BinOpKind::Gt | BinOpKind::Ge if is_zero(rhs) => lhs,
            BinOpKind::Lt | BinOpKind::Le if is_zero(lhs) => rhs,
            BinOpKind::Ne if is_zero(rhs) => lhs,
            BinOpKind::Ne if is_zero(lhs) => rhs,
            _ => return false,
        };
        let Expr::Call {
            func: grep_func,
            args: grep_args,
            ..
        } = grep_expr
        else {
            return false;
        };
        let Some(grep_name) = ident_name(grep_func) else {
            return false;
        };
        if crate::semantic_lists::bare_name(grep_name) != "grep"
            || !matches!(
                self.special_call_provenance(
                    grep_name, grep_func, grep_name, "grep", "base", scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return false;
        }

        // `grep`'s fifth formal is `value`; match it exactly as R does so
        // reordered and partial named arguments cannot bypass the control.
        let bindings = match_arguments(
            &[
                "pattern",
                "x",
                "ignore.case",
                "perl",
                "value",
                "fixed",
                "useBytes",
                "invert",
            ],
            grep_args,
        );
        // A failed match, duplicate formal, or missing required input means
        // R does not produce a positional result at all. Keep the exemption
        // out of those calls instead of proving a shape for an invalid call.
        if !bindings.is_one_to_one()
            || (0..=1).any(|formal| {
                bindings
                    .arg_for_param(formal)
                    .is_none_or(|index| matches!(grep_args[index].value, Expr::Missing(_)))
            })
        {
            return false;
        }
        // The position contract is independent of pattern/text values, but
        // unknown controls can still change whether the call succeeds. A
        // literal logical control keeps this proof deliberately bounded.
        if grep_args.iter().enumerate().any(|(index, argument)| {
            bindings.param_for_arg[index]
                .is_some_and(|formal| formal >= 2 && !matches!(argument.value, Expr::Logical(_, _)))
        }) {
            return false;
        }
        let Some(value_index) = bindings.arg_for_param(4) else {
            // The default is `value = FALSE`, so an omitted control still
            // produces integer positions.
            return true;
        };
        matches!(grep_args[value_index].value, Expr::Logical(false, _))
    }

    /// RY100: numeric math functions coerce logical comparisons to 0/1,
    /// which is almost always a misplaced parenthesis (`abs(x > y)` rather
    /// than `abs(x) > y`). Extra parentheses do not change the parsed
    /// argument, so deliberately parenthesized comparisons remain visible
    /// here.
    pub(super) fn check_comparison_inside_math_fn(&mut self, lookup_name: &str, args: &[Arg]) {
        if crate::semantic_lists::BASE_MATH_FNS.contains(&lookup_name)
            && let Some(Expr::BinOp {
                op,
                span: comparison_span,
                ..
            }) = args.first().map(|arg| &arg.value)
            && is_comparison(*op)
        {
            let message = "comparison directly inside a numeric math function is usually a parenthesization mistake; compare the math result instead";
            self.emit(Severity::Warning, *comparison_span, "RY100", message);
        }
    }

    /// RY101: `x["name"]` preserves a list container, whereas `x[["name"]]`
    /// extracts its element. Comparing the former to an atomic scalar with
    /// `identical()` is therefore provably FALSE and commonly indicates a
    /// missing bracket.
    pub(super) fn check_identical_list_subset(
        &mut self,
        args: &[Arg],
        arg_types: &[RType],
        arg_base_list_origins: &[bool],
    ) {
        if args.len() < 2 || args.iter().any(|arg| self.is_forwarded_dots(arg)) {
            return;
        }
        // Full `base::identical` formals so boolean control flags
        // (`ignore.environment = FALSE`, `num.eq = FALSE`, etc.) are never
        // mistaken for the `x`/`y` operands being compared.
        let bindings = match_arguments(
            &[
                "x",
                "y",
                "num.eq",
                "single.NA",
                "attrib.as.set",
                "ignore.bytecode",
                "ignore.environment",
                "ignore.srcref",
                "extptr.as.ref",
            ],
            args,
        );
        let (Some(x_idx), Some(y_idx)) = (bindings.arg_for_param(0), bindings.arg_for_param(1))
        else {
            return;
        };
        let is_single_bracket_subset = |arg: &Arg| {
            matches!(
                &arg.value,
                Expr::Index {
                    kind: IndexKind::Single,
                    args,
                    ..
                } if args.len() == 1
                    && matches!(
                        args[0].value,
                        Expr::String(_, _) | Expr::Integer(_, _) | Expr::Double(_, _)
                    )
            )
        };
        let is_atomic_literal = |arg: &Arg| {
            matches!(
                arg.value,
                Expr::Logical(_, _) | Expr::Integer(_, _) | Expr::Double(_, _) | Expr::String(_, _)
            )
        };
        let indexed_idx =
            if is_single_bracket_subset(&args[x_idx]) && is_atomic_literal(&args[y_idx]) {
                x_idx
            } else if is_single_bracket_subset(&args[y_idx]) && is_atomic_literal(&args[x_idx]) {
                y_idx
            } else {
                return;
            };
        let indexed = &args[indexed_idx];
        let list_origin = arg_types.get(indexed_idx).is_some_and(|ty| {
            matches!(ty.mode, Mode::List)
                || (matches!(ty.mode, Mode::Opaque)
                    && arg_base_list_origins
                        .get(indexed_idx)
                        .copied()
                        .unwrap_or(false))
        });
        if list_origin {
            let message = "single-bracket list subset remains a list, so `identical()` with an atomic scalar is always FALSE; use `[[` to extract the element";
            self.emit(Severity::Warning, indexed.span, "RY101", message);
        }
    }

    /// RY122: a resolved testthat equality assertion whose two compared
    /// operands are the same conservatively deterministic expression
    /// cannot check two different values (ggplot2 compared
    /// `round(breaks$major, 3)` to itself where `breaks$sec.major` was
    /// meant). The safe set is deliberately narrow: literals, plain
    /// variable reads, one `$`/`[`/`[[` step from a receiver proven to
    /// be plain data, and calls to the base numeric math functions
    /// RY100 already enumerates. Anything else -- RNG/time/I/O and
    /// unknown calls, operators that may dispatch, receivers whose
    /// class could carry a `$`/`[[` method, masked assertion
    /// functions -- stays silent; false negatives beat false positives.
    pub(super) fn check_testthat_self_comparison(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if !matches!(lookup_name, "expect_equal" | "expect_identical")
            || scope.data_mask_unknown
            || !matches!(
                self.special_call_provenance(
                    name,
                    func,
                    semantic_name,
                    lookup_name,
                    "testthat",
                    scope,
                ),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return;
        }
        let Some((object, expected)) = testthat_compared_operands(args) else {
            return;
        };
        if self.deterministic_operand(&object.value, scope)
            && self.deterministic_operand(&expected.value, scope)
            && exprs_equivalent(&object.value, &expected.value)
        {
            self.emit(
                Severity::Warning,
                expected.span,
                "RY122",
                format!(
                    "both operands of `{lookup_name}()` are the same deterministic expression; the assertion does not check two different values"
                ),
            );
        }
    }

    /// RY125: a proven base `ncol()`/`nrow()`/`dim()` whose argument is
    /// a definite function value always returns `NULL` (the broom
    /// `ncol(data)` shape, where `data` resolves to `utils::data`).
    pub(super) fn check_dimensional_on_function(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
    ) {
        if let Some((callee, subject, arg_span)) = self.dimensional_function_call(func, args, scope)
        {
            self.emit(
                Severity::Warning,
                arg_span,
                "RY125",
                dimensional_message(&callee, &subject),
            );
        }
    }

    /// RY128: a proven base `diag()` whose matrix dimension is
    /// proven invalid — a negative or `NA` `nrow`/`ncol`, or (with
    /// neither supplied) a length-one numeric `x` proven negative
    /// or `NA`, which `diag` reads as the dimension rather than a
    /// diagonal entry (the GPArotation `diag(d)` shape with scalar
    /// negative `d`). R errors ("invalid 'nrow' value") before any
    /// matrix exists. Silent for vector `x` (diagonal entries),
    /// non-negative scalars, entries mode (`nrow=`/`ncol=`
    /// supplied makes a scalar `x` an entry), classed `x` (a
    /// `diag` method may apply), and unproven values; value proof
    /// is peeked from literals and scope facts only, like RY127,
    /// so computed signs (`diag(sign(...))`) stay silent.
    pub(super) fn check_diag_dimension(
        &mut self,
        name: &str,
        func: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if lookup_name != "diag"
            || scope.data_mask_unknown
            || !matches!(
                self.special_call_provenance(name, func, semantic_name, lookup_name, "base", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return;
        }
        let matched = match_arguments(&["x", "nrow", "ncol", "names"], args);
        if !matched.is_one_to_one() {
            return;
        }
        let arg_for = |param: usize| matched.arg_for_param(param).map(|index| &args[index]);
        // A proven classed `x` may dispatch to a `diag` method
        // and suppresses the check; an unpeekable `x` falls
        // through, since dimension validation in base `diag`
        // does not depend on `x`.
        if let Some(x) = arg_for(0)
            && let Some(ty) = self.peek_type(&x.value, scope)
            && !ty.class.is_classless()
        {
            return;
        }
        // R validates `nrow` before `ncol`, and a missing-`nrow`
        // error precedes `ncol` validation when neither `x` nor
        // `nrow` is supplied, so report at most the first invalid
        // dimension in that order.
        for (param, formal) in [(1usize, "nrow"), (2usize, "ncol")] {
            let Some(arg) = arg_for(param) else { continue };
            if formal == "ncol" && arg_for(0).is_none() && arg_for(1).is_none() {
                continue;
            }
            if let Some(kind) = self.proven_invalid_dimension(&arg.value, scope) {
                self.emit(
                    Severity::Error,
                    arg.span,
                    "RY128",
                    format!(
                        "`{formal}` is proven {}, so `diag()` errors with \"invalid '{formal}' value ({})\" before any matrix is built",
                        kind.describe(),
                        kind.r_reason(),
                    ),
                );
                return;
            }
        }
        // R reads a length-one `x` as the dimension only when
        // `nargs() == 1L`: any second actual (`names=` included,
        // empty actuals retained) takes the entries path.
        if args.len() == 1
            && let Some(x) = arg_for(0)
            && let Some(kind) = self.proven_invalid_dimension(&x.value, scope)
        {
            self.emit(
                Severity::Error,
                x.span,
                "RY128",
                format!(
                    "`diag()` treats a length-one numeric `x` as a matrix dimension, and this `x` is proven {}, so R errors with \"invalid 'nrow' value ({})\"; pass `nrow=` to use it as a diagonal entry",
                    kind.describe(),
                    kind.r_reason(),
                ),
            );
        }
    }

    /// A dimension value proven (from literals or scope value
    /// facts, via `proven_count`/bounds) to be a scalar R rejects
    /// as a `diag()` dimension. Scalar-ness is part of the proof:
    /// a longer all-negative vector is diagonal entries, not a
    /// dimension.
    fn proven_invalid_dimension(&self, expr: &Expr, scope: &Scope) -> Option<InvalidDimension> {
        if matches!(expr, Expr::Na(..)) {
            return Some(InvalidDimension::Na);
        }
        let scalar = match expr {
            Expr::Integer(..) | Expr::Double(..) => true,
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr: inner,
                ..
            } => matches!(inner.as_ref(), Expr::Integer(..) | Expr::Double(..)),
            _ => matches!(
                self.peek_type(expr, scope),
                Some(ty) if ty.length == Length::One
            ),
        };
        if !scalar {
            return None;
        }
        // R converts the dimension with `as.integer` (truncation
        // toward zero) before the negative check, so only values
        // at or below -1 are invalid: `diag(-0.5)` is a valid
        // 0x0 matrix.
        if proven_count(expr, scope).is_some_and(|value| value <= -1.0) {
            return Some(InvalidDimension::Negative);
        }
        // Not a single proven value, but every observed value
        // truncates to a negative integer: the dimension is
        // invalid whatever it holds.
        if let Expr::Ident { name, .. } = expr
            && let Some((_, high)) = scope.get(name).and_then(|ty| ty.value_facts.numeric_bounds)
            && f64::from_bits(high) <= -1.0
        {
            return Some(InvalidDimension::Negative);
        }
        None
    }

    /// The (callee, subject, argument span) triple when `func(args)`
    /// is a proven-base dimensional call on a definite function value.
    pub(super) fn dimensional_function_call(
        &self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<(String, String, Span)> {
        let name = callee_name(func)?;
        let semantic: &str = scope.function_alias(&name).unwrap_or(&name);
        let lookup = crate::semantic_lists::bare_name(semantic);
        if !crate::semantic_lists::is_dimensional_function(lookup)
            || !matches!(
                self.special_call_provenance(&name, func, semantic, lookup, "base", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
        {
            return None;
        }
        let arg = dimensional_argument(args)?;
        let subject = self.definite_function_value(&arg.value, scope)?;
        Some((lookup.to_string(), subject, arg.span))
    }

    /// A description of `expr` when it is provably a plain function
    /// value: a function literal, a lexical binding typed as an
    /// unclassed function, or a name that resolves only to a known
    /// package/project function. Project variables, external
    /// bindings, data-mask columns, and classed values (which could
    /// carry a `dim` method) are all excluded.
    fn definite_function_value(&self, expr: &Expr, scope: &Scope) -> Option<String> {
        if scope.data_mask_unknown || scope.data_mask_columns_first() {
            return None;
        }
        match expr {
            Expr::Function { .. } => Some("a function literal".to_string()),
            Expr::Ident { name, .. } => {
                if let Some((pkg, member, op)) = crate::resolve::split_qualified_op(name) {
                    let known = self
                        .package_typeshed_owns_qualified(pkg, member, op)
                        .is_some_and(|t| t.functions.contains_key(member))
                        || (self.base_database_owns_qualified(pkg, member, op)
                            && self.typeshed.functions.contains_key(member));
                    return known.then(|| format!("the function `{name}`"));
                }
                if let Some(ty) = scope.get(name) {
                    // Only a known-empty class proves no `dim` method
                    // can dispatch: an unknown class (e.g. from
                    // `structure(f, class = cl)`) may carry one.
                    let plain = ty.mode == Mode::Function && ty.class.known && ty.class.len == 0;
                    return plain.then(|| format!("the function `{name}`"));
                }
                if scope.has_open_search_path()
                    || self.external_bindings.contains(name)
                    || self.known_vars.contains(name)
                {
                    return None;
                }
                if let Some(value) = self.resolve_typeshed_value(name) {
                    return (value.mode == Mode::Function)
                        .then(|| format!("the function `{name}`"));
                }
                let base_visible = self
                    .base_database_symbol_visible_bare(name, crate::resolve::StubLookup::Ordinary);
                let known = (base_visible && self.typeshed.functions.contains_key(name))
                    || self.fn_table.functions.binds(name)
                    || self.bare_loaded.iter().any(|pkg| {
                        !self.excluded_namespace_import(pkg, name)
                            && self.package_may_attach_name(
                                pkg,
                                name,
                                crate::resolve::StubLookup::Ordinary,
                            )
                            && self.package_is_known(pkg)
                            && self
                                .package_typeshed(pkg)
                                .is_some_and(|t| t.functions.contains_key(name))
                    })
                    || (base_visible && self.typeshed.has_ambient_function(name));
                known.then(|| format!("the function `{name}`"))
            }
            _ => None,
        }
    }

    /// RY127: `list(rep(v, n))` as one argument of a base `c()` (or the
    /// `values` argument of a base `append()`) contributes ONE element
    /// holding the whole repeated vector, not `n` flat elements; the
    /// flat form is `rep(list(v), n)` (readr's `col_spec_standardise`
    /// appended one nested list of collectors this way, #359). The
    /// shape alone is not evidence -- a list may legitimately hold a
    /// vector element -- so this fires only when every sibling element
    /// the construction contributes is proven, from bindings and
    /// literal constructions already in scope, to be the same
    /// classless atomic type as `v`. Classed elements (readr's
    /// collectors included), list elements, unknown element types, a
    /// count proven at most 1, and masked `c`/`append`/`list`/`rep`
    /// callees all stay silent; type evidence is peeked from scope
    /// and syntax only, never re-inferred, so no diagnostic repeats.
    pub(super) fn check_nested_list_rep(
        &mut self,
        name: &str,
        lookup_name: &str,
        args: &[Arg],
        scope: &Scope,
    ) {
        if !matches!(lookup_name, "c" | "append")
            || scope.data_mask_unknown
            || !self.resolves_to_base_lenient(name, scope)
        {
            return;
        }
        // (candidate indices, sibling element indices) for this call.
        let (candidates, siblings): (Vec<usize>, Vec<usize>) = if lookup_name == "c" {
            // `recursive = TRUE` flattens the nested vector too; with
            // the control present the shape is no longer this rule's.
            if args
                .iter()
                .any(|arg| arg.name.as_deref() == Some("recursive"))
            {
                return;
            }
            let elements: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| !matches!(arg.name.as_deref(), Some("recursive" | "use.names")))
                .map(|(index, _)| index)
                .collect();
            (elements.clone(), elements)
        } else {
            let matched = match_arguments(&["x", "values", "after"], args);
            let (Some(x), Some(values)) = (matched.arg_for_param(0), matched.arg_for_param(1))
            else {
                return;
            };
            if !matched.is_one_to_one() {
                return;
            }
            (vec![values], vec![x, values])
        };
        // `c()` dispatches on its first argument: a classed first
        // sibling may route to a `c.foo` method that flattens or
        // reorders, so the one-nested-element claim is unproven then.
        // (For `append`, the first sibling is the `x` receiver.)
        if let Some(first) = siblings.first()
            && let Some(receiver_type) = self.peek_type(&args[*first].value, scope)
            && !receiver_type.class.is_classless()
        {
            return;
        }
        for candidate in candidates {
            let arg = &args[candidate];
            // A named `c()` element is a deliberate single named
            // slot: the name lands on the constructed element, so
            // nesting there reads as intent. `append()`'s candidate
            // is the `values` formal instead: writing it by name is
            // ordinary formal naming, names no inserted element,
            // and is not the same evidence.
            if lookup_name == "c" && arg.name.is_some() {
                continue;
            }
            let Some(value) = self.nested_rep_value(&arg.value, scope) else {
                continue;
            };
            let mut sibling_types: Vec<RType> = Vec::new();
            let mut proven = true;
            for sibling in &siblings {
                if *sibling == candidate {
                    continue;
                }
                match self.contributed_element_types(&args[*sibling].value, scope) {
                    Some(mut types) => sibling_types.append(&mut types),
                    None => {
                        proven = false;
                        break;
                    }
                }
            }
            if !proven
                || sibling_types.is_empty()
                || !sibling_types.iter().all(|ty| same_flat_element(ty, &value))
            {
                continue;
            }
            self.emit(
                Severity::Warning,
                arg.span,
                "RY127",
                format!(
                    "`list(rep(...))` inside `{lookup_name}()` contributes one element holding the whole repeated vector, not one flat element per repetition; write `rep(list(...), n)` for flat elements"
                ),
            );
        }
    }

    /// The repeated value `v` of an exact `list(rep(v, n))` shape, with
    /// its peeked type, or `None` outside RY127's slice: masked
    /// callees, a multi-element or named `list()`, `each`/`length.out`
    /// repetition, a count proven at most 1 (including the default),
    /// a vector-valued count, and a `v` not proven classless atomic.
    fn nested_rep_value(&self, expr: &Expr, scope: &Scope) -> Option<RType> {
        let Expr::Call {
            func,
            args: list_args,
            ..
        } = expr
        else {
            return None;
        };
        if !self.is_base_call(func, "list", scope)
            || list_args.len() != 1
            || list_args[0].name.is_some()
        {
            return None;
        }
        let Expr::Call {
            func: rep_func,
            args: rep_args,
            ..
        } = &list_args[0].value
        else {
            return None;
        };
        if !self.is_base_call(rep_func, "rep", scope) {
            return None;
        }
        let matched = match_arguments(&["x", "times", "length.out", "each"], rep_args);
        if !matched.is_one_to_one()
            || matched.arg_for_param(2).is_some()
            || matched.arg_for_param(3).is_some()
        {
            return None;
        }
        let value = &rep_args[matched.arg_for_param(0)?].value;
        // The count must be written: `rep(v)` repeats once (handled
        // by the `?` above). A count proven at most 1 is already
        // flat, and a proven invalid count (negative or fractional)
        // errors in R before any nesting exists.
        let times = &rep_args[matched.arg_for_param(1)?].value;
        if proven_count(times, scope).is_some_and(|count| count <= 1.0 || count.fract() != 0.0) {
            return None;
        }
        // A vector count repeats element-wise, a different operation.
        if let Some(times_type) = self.peek_type(times, scope)
            && matches!(
                times_type.length,
                Length::Zero | Length::Known(_) | Length::Nonempty | Length::AtLeast(_)
            )
        {
            return None;
        }
        let value_type = self.peek_type(value, scope)?;
        (value_type.mode.is_atomic() && value_type.class.is_classless()).then_some(value_type)
    }

    /// Element types one `c()`/`append()` argument contributes, or
    /// `None` when any contributed element's type is unproven. An
    /// empty vector means the argument provably contributes nothing
    /// (`NULL`, `list()`, a zero-length value).
    fn contributed_element_types(&self, expr: &Expr, scope: &Scope) -> Option<Vec<RType>> {
        if let Expr::Call { func, args, .. } = expr {
            if self.is_base_call(func, "list", scope) {
                return args
                    .iter()
                    .map(|arg| self.peek_type(&arg.value, scope))
                    .collect();
            }
            // The correct flat form as a sibling: `rep(list(...), n)`
            // contributes the listed element types (summarized once;
            // multiplicity does not affect the all-flat check).
            if self.is_base_call(func, "rep", scope) {
                let matched = match_arguments(&["x", "times", "length.out", "each"], args);
                if !matched.is_one_to_one() {
                    return None;
                }
                // Claiming contributed elements requires a proven
                // positive total count: a proven-zero governing count
                // contributes nothing, and a proven invalid or
                // unproven one (which may be zero at runtime)
                // establishes no sibling element at all. `length.out`
                // overrides `times`/`each` entirely in R
                // (`rep(list(1L), 0L, length.out = 3L)` has three
                // elements), so it governs when present; otherwise
                // every written one of `times` (default 1) and `each`
                // (default 1) must prove positive.
                let governing: Vec<&Expr> = if let Some(length_out) =
                    matched.arg_for_param(2).map(|index| &args[index].value)
                {
                    vec![length_out]
                } else {
                    [1usize, 3]
                        .into_iter()
                        .filter_map(|param| {
                            matched.arg_for_param(param).map(|index| &args[index].value)
                        })
                        .collect()
                };
                for count_expr in governing {
                    match proven_count(count_expr, scope) {
                        Some(0.0) => return Some(Vec::new()),
                        Some(count) if count > 0.0 && count.fract() == 0.0 => {}
                        _ => return None,
                    }
                }
                if let Some(listed) = matched
                    .arg_for_param(0)
                    .map(|index| &args[index].value)
                    .filter(|value| {
                        matches!(value, Expr::Call { func, .. }
                                if self.is_base_call(func, "list", scope))
                    })
                {
                    return self.contributed_element_types(listed, scope);
                }
                // A plain atomic `rep(v, n)` sibling splices flat
                // scalars of `v`'s type, like the generic atomic arm
                // below (which the early return here used to shadow).
                if let Some(value) = matched.arg_for_param(0).map(|index| &args[index].value)
                    && let Some(value_type) = self.peek_type(value, scope)
                    && value_type.mode.is_atomic()
                {
                    return Some(vec![
                        RType::scalar(value_type.mode).with_class(value_type.class.clone()),
                    ]);
                }
                return None;
            }
        }
        let ty = self.peek_type(expr, scope)?;
        if matches!(ty.mode, Mode::Null) || ty.length == Length::Zero {
            return Some(Vec::new());
        }
        if matches!(ty.mode, Mode::List) {
            let schema = ty.columns.as_ref().filter(|schema| schema.complete)?;
            return Some(
                schema
                    .columns
                    .iter()
                    .map(|(_, element)| element.clone())
                    .collect(),
            );
        }
        if ty.mode.is_atomic() {
            // `c()`/`append()` splice an atomic vector into scalar
            // elements once the result is a list.
            return Some(vec![RType::scalar(ty.mode).with_class(ty.class.clone())]);
        }
        None
    }

    /// Whether `func` is a direct call head resolving to `base::<bare>`
    /// under the lenient search-path policy RY102 uses for the same
    /// container callees: lexical and project masking stay silent.
    fn is_base_call(&self, func: &Expr, bare: &str, scope: &Scope) -> bool {
        callee_name(func).is_some_and(|callee| {
            crate::semantic_lists::bare_name(&callee) == bare
                && self.resolves_to_base_lenient(&callee, scope)
        })
    }

    /// A type read from scope and syntax alone, without inference, so
    /// peeking never emits or repeats a diagnostic. Only the shapes
    /// RY127 needs are modeled; everything else is unproven.
    fn peek_type(&self, expr: &Expr, scope: &Scope) -> Option<RType> {
        match expr {
            Expr::Logical(..) => Some(RType::scalar(Mode::Logical)),
            Expr::Integer(..) => Some(RType::scalar(Mode::Integer)),
            Expr::Double(..) => Some(RType::scalar(Mode::Double)),
            Expr::String(..) => Some(RType::scalar(Mode::Character)),
            Expr::Null(_) => Some(RType::new(Mode::Null, Length::Zero)),
            Expr::Na(ty, _) => Some(ty.clone()),
            Expr::Ident { name, .. } => scope.get(name).cloned(),
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr: inner,
                ..
            } => match inner.as_ref() {
                Expr::Integer(..) => Some(RType::scalar(Mode::Integer)),
                Expr::Double(..) => Some(RType::scalar(Mode::Double)),
                _ => None,
            },
            Expr::Index {
                base,
                kind: IndexKind::Dollar,
                args,
                ..
            } => {
                let field = dollar_argument_name(args)?;
                let receiver = self.peek_type(base, scope)?;
                // A classed receiver may dispatch `$.foo` and return
                // something other than the recorded field.
                if !receiver.class.is_classless() {
                    return None;
                }
                receiver.columns.as_ref()?.get(field)
            }
            Expr::Index {
                base,
                kind: IndexKind::Double,
                args,
                ..
            } if args.len() == 1 && args[0].name.is_none() => {
                let receiver = self.peek_type(base, scope)?;
                if !receiver.class.is_classless() {
                    return None;
                }
                let schema = receiver.columns?;
                // Zero/negative indices (R's dropping semantics)
                // are deliberately unproven here. R's default
                // spelling `x[[2]]` is a double literal, so an
                // exactly-integral double within f64's exact
                // integer range proves the same position.
                let index = match &args[0].value {
                    Expr::String(name, _) => return schema.get(name),
                    Expr::Integer(index, _) if *index >= 1 => *index,
                    Expr::Double(value, _)
                        if *value >= 1.0
                            && value.fract() == 0.0
                            && *value <= 9_007_199_254_740_992.0 =>
                    {
                        *value as i64
                    }
                    _ => return None,
                };
                // A complete schema lists every element in
                // source order, so the numeric index selects by
                // position. (The "[[i]]" keys `build_named_schema`
                // assigns count only unnamed slots, so key digits
                // are not absolute positions in a mixed list.)
                // Width-checked: an index beyond usize is
                // unproven, never truncated.
                if schema.complete {
                    return usize::try_from(index)
                        .ok()
                        .and_then(|index| schema.columns.get(index - 1))
                        .map(|(_, ty)| ty.clone());
                }
                // For an incomplete schema the canonical "[[i]]"
                // key is the remaining positional evidence;
                // compare its digits with the index instead of
                // formatting one. Only the canonical spelling
                // matches: a *named* key like "[[02]]" or
                // "[[+2]]" is a string name, which R's numeric
                // `[[` never selects.
                schema
                    .columns
                    .iter()
                    .find(|(key, _)| {
                        key.strip_circumfix("[[", "]]").and_then(|digits| {
                            let canonical = !digits.is_empty()
                                && digits.bytes().all(|byte| byte.is_ascii_digit())
                                && (digits.len() == 1 || !digits.starts_with('0'));
                            canonical.then(|| digits.parse::<i64>().ok()).flatten()
                        }) == Some(index)
                    })
                    .map(|(_, ty)| ty.clone())
            }
            Expr::Call { func, args, .. } if self.is_base_call(func, "list", scope) => {
                let length = known_length(args.len());
                let arg_types: Option<Vec<RType>> = args
                    .iter()
                    .map(|arg| self.peek_type(&arg.value, scope))
                    .collect();
                let base = RType::new(Mode::List, length);
                Some(
                    match arg_types.and_then(|types| build_named_schema(&types, args)) {
                        Some(schema) => base.with_columns(std::sync::Arc::new(schema)),
                        None => base,
                    },
                )
            }
            Expr::Call { func, args, .. } if self.is_base_call(func, "c", scope) => {
                if args
                    .iter()
                    .any(|arg| arg.name.as_deref() == Some("recursive"))
                {
                    return None;
                }
                let mut mode: Option<Mode> = None;
                let mut length = 0usize;
                let mut exact_length = true;
                for arg in args
                    .iter()
                    .filter(|arg| arg.name.as_deref() != Some("use.names"))
                {
                    let ty = self.peek_type(&arg.value, scope)?;
                    if !ty.class.is_classless() || !(ty.mode.is_atomic() || ty.mode == Mode::Null) {
                        return None;
                    }
                    mode = Some(match mode {
                        None => ty.mode,
                        Some(current) => current.combine_result(ty.mode),
                    });
                    match ty.length {
                        Length::Zero => {}
                        Length::One => length += 1,
                        Length::Known(n) => length += n,
                        Length::Unknown | Length::Nonempty | Length::AtLeast(_) => {
                            exact_length = false
                        }
                    }
                }
                let mode = mode?;
                Some(RType::new(
                    mode,
                    if exact_length {
                        known_length(length)
                    } else {
                        Length::Unknown
                    },
                ))
            }
            _ => None,
        }
    }

    /// Whether repeated evaluation of `expr` is provably free of side
    /// effects and ambient state, within RY122's narrow set.
    fn deterministic_operand(&self, expr: &Expr, scope: &Scope) -> bool {
        match expr {
            // `NA`/`NaN` constants are excluded: asserting a value is NA
            // by comparing constants is a deliberate idiom, not the
            // duplicated-expression typo this rule targets.
            Expr::Logical(..) | Expr::Integer(..) | Expr::String(..) | Expr::Null(..) => true,
            Expr::Double(value, _) => value.is_finite(),
            Expr::Ident { name, .. } => scope.get(name).is_some_and(|ty| {
                !matches!(ty.mode, Mode::Function | Mode::Environment | Mode::Language)
            }),
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                expr,
                ..
            } => {
                // Rebound `-` is excluded by `operator_rebound`; limiting
                // the operand to finite numeric literals is deliberate
                // extra conservatism (a non-literal `-x` stays silent).
                (matches!(expr.as_ref(), Expr::Integer(..))
                    || matches!(expr.as_ref(), Expr::Double(v, _) if v.is_finite()))
                    && !ops_chooser::operator_rebound(self, "-", scope)
            }
            Expr::Index {
                base, kind, args, ..
            } => {
                let Expr::Ident { name, .. } = base.as_ref() else {
                    return false;
                };
                match kind {
                    // The parser records the `$` field as the argument
                    // name, not as an evaluated expression.
                    IndexKind::Dollar => {
                        self.plain_list_receiver(name, scope)
                            && args.len() == 1
                            && args[0].name.is_some()
                    }
                    IndexKind::Single | IndexKind::Double => {
                        self.plain_index_receiver(name, scope)
                            && args.len() == 1
                            && args[0].name.is_none()
                            && matches!(
                                args[0].value,
                                Expr::String(..) | Expr::Integer(..) | Expr::Double(..)
                            )
                    }
                    IndexKind::Slot => false,
                }
            }
            Expr::Call { func, args, .. } => {
                let Some(name) = ident_name(func) else {
                    return false;
                };
                // Lenient (no search-path guard), like RY100's math-fn
                // recognition: package test files run under an attached
                // search path ry cannot prove, and the strict variant
                // would silence the rule exactly where it applies. A
                // lexical or project redefinition still stays silent.
                crate::semantic_lists::BASE_MATH_FNS
                    .contains(&crate::semantic_lists::bare_name(name))
                    && self.resolves_to_base_lenient(name, scope)
                    && args
                        .iter()
                        .all(|arg| self.deterministic_operand(&arg.value, scope))
                    && !args
                        .iter()
                        .any(|arg| reads_known_classed_ident(&arg.value, scope))
            }
            _ => false,
        }
    }

    /// A `$` receiver proven to be a plain (unclassed) list, so `$`
    /// is base list access rather than a possible `$.foo` method.
    /// Both a proven class and an unknown one (`structure(list(...),
    /// class = cl)`) refuse: unlike a bare binding read, `$` on an
    /// unknown class can dispatch.
    fn plain_list_receiver(&self, name: &str, scope: &Scope) -> bool {
        scope.get(name).is_some_and(|ty| {
            ty.class.known
                && ty.class.len == 0
                && (matches!(ty.mode, Mode::List) || scope.has_list_origin(name))
        })
    }

    /// A `[`/`[[` receiver proven to be plain data: an unclassed list
    /// or atomic vector, where base subsetting applies.
    fn plain_index_receiver(&self, name: &str, scope: &Scope) -> bool {
        self.plain_list_receiver(name, scope)
            || scope.get(name).is_some_and(|ty| {
                ty.class.known
                    && ty.class.len == 0
                    && matches!(
                        ty.mode,
                        Mode::Logical
                            | Mode::Integer
                            | Mode::Double
                            | Mode::Complex
                            | Mode::Character
                            | Mode::Raw
                    )
            })
    }

    /// RY094: `sprintf` / `gettextf` with a literal format string that
    /// requires more value arguments than the call supplies.
    pub(super) fn check_printf_format_arity(&mut self, lookup_name: &str, args: &[Arg]) {
        if matches!(lookup_name, "sprintf" | "gettextf")
            && let Some(Expr::String(format, format_span)) = args.first().map(|arg| &arg.value)
            && let Some(required) = printf_argument_count(format)
            && let supplied = args
                .iter()
                .skip(1)
                .filter(|arg| !matches!(arg.value, Expr::Missing(_)))
                .count()
            && supplied < required
        {
            self.emit(
                Severity::Warning,
                *format_span,
                "RY094",
                format!(
                    "format string requires {required} value argument(s), but {} provided",
                    supplied
                ),
            );
        }
    }
}

/// The RY125 diagnostic message, shared by the plain and
/// cli-template entry points so the claim cannot drift.
pub(super) fn dimensional_message(callee: &str, subject: &str) -> String {
    format!("`{callee}()` of {subject} is always `NULL`; a function has no dimensions")
}

/// Why a proven scalar cannot serve as a `diag()` dimension.
#[derive(Clone, Copy)]
enum InvalidDimension {
    Negative,
    Na,
}

impl InvalidDimension {
    fn describe(self) -> &'static str {
        match self {
            InvalidDimension::Negative => "negative",
            InvalidDimension::Na => "`NA`",
        }
    }

    /// The parenthetical in R's "invalid 'nrow' value (...)" error.
    fn r_reason(self) -> &'static str {
        match self {
            InvalidDimension::Negative => "< 0",
            InvalidDimension::Na => "too large or NA",
        }
    }
}

/// The argument bound to the single `x` formal of a dimensional call,
/// under R's exact/partial/positional matching (RY125).
fn dimensional_argument(args: &[Arg]) -> Option<&Arg> {
    let matched = match_arguments(&["x"], args);
    let arg = &args[matched.arg_for_param(0)?];
    (!matches!(arg.value, Expr::Missing(_))).then_some(arg)
}

/// Whether two peeked element types agree as flat `c()` elements for
/// RY127: same mode and length, both proven classless. Value facts
/// (which literal built the value) are not part of an element type.
fn same_flat_element(left: &RType, right: &RType) -> bool {
    left.mode == right.mode
        && left.length == right.length
        && left.class.is_classless()
        && right.class.is_classless()
}

/// A repetition count proven from syntax or scope value facts alone:
/// a numeric literal or a binding whose every value is one known
/// number. Anything else is not a proven count.
fn proven_count(expr: &Expr, scope: &Scope) -> Option<f64> {
    match expr {
        Expr::Integer(value, _) => Some(*value as f64),
        Expr::Double(value, _) if value.is_finite() => Some(*value),
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr: inner,
            ..
        } => proven_count(inner, scope).map(|count| -count),
        Expr::Ident { name, .. } => {
            let facts = scope.get(name)?.value_facts;
            let (low, high) = facts.numeric_bounds?;
            (facts.all_values_known && low == high).then(|| f64::from_bits(low))
        }
        _ => None,
    }
}

/// The `Length` for an exactly known element count, honoring the
/// lattice convention that `Known` holds only lengths above 1.
fn known_length(count: usize) -> Length {
    match count {
        0 => Length::Zero,
        1 => Length::One,
        n => Length::Known(n),
    }
}

/// The two operands an `expect_equal`/`expect_identical` call compares,
/// under R's argument matching (exact, partial, then positional).
fn testthat_compared_operands(args: &[Arg]) -> Option<(&Arg, &Arg)> {
    // R's own matching, so an exact or partial `expected=` claims the
    // formal ahead of a positional argument (`expect_equal(1, 1,
    // expected = 2)` compares 1 with 2, not 1 with 1).
    let matched = match_arguments(&["object", "expected", "..."], args);
    let object = &args[matched.arg_for_param(0)?];
    let expected = &args[matched.arg_for_param(1)?];
    // A duplicated formal is a runtime error in R, not a comparison.
    let duplicated = ["object", "expected"].iter().any(|target| {
        args.iter()
            .filter(|arg| arg.name.as_deref() == Some(target))
            .count()
            > 1
    });
    (!duplicated).then_some((object, expected))
}

/// Structural equivalence for RY122 operands, ignoring spans. Only the
/// variants RY122's safe set admits can compare equal.
fn exprs_equivalent(lhs: &Expr, rhs: &Expr) -> bool {
    match (lhs, rhs) {
        (Expr::Logical(a, _), Expr::Logical(b, _)) => a == b,
        (Expr::Integer(a, _), Expr::Integer(b, _)) => a == b,
        (Expr::Double(a, _), Expr::Double(b, _)) => a.to_bits() == b.to_bits(),
        (Expr::String(a, _), Expr::String(b, _)) => a == b,
        (Expr::Null(_), Expr::Null(_)) => true,
        // Unreachable via RY122 (deterministic_operand excludes `Na`);
        // kept so this helper stays a faithful structural equivalence.
        (Expr::Na(a, _), Expr::Na(b, _)) => a == b,
        (Expr::Ident { name: a, .. }, Expr::Ident { name: b, .. }) => a == b,
        (
            Expr::UnaryOp {
                op: a_op,
                expr: a_expr,
                ..
            },
            Expr::UnaryOp {
                op: b_op,
                expr: b_expr,
                ..
            },
        ) => a_op == b_op && exprs_equivalent(a_expr, b_expr),
        (
            Expr::Index {
                base: a_base,
                kind: a_kind,
                args: a_args,
                ..
            },
            Expr::Index {
                base: b_base,
                kind: b_kind,
                args: b_args,
                ..
            },
        ) => {
            a_kind == b_kind && exprs_equivalent(a_base, b_base) && args_equivalent(a_args, b_args)
        }
        (
            Expr::Call {
                func: a_func,
                args: a_args,
                ..
            },
            Expr::Call {
                func: b_func,
                args: b_args,
                ..
            },
        ) => exprs_equivalent(a_func, b_func) && args_equivalent(a_args, b_args),
        _ => false,
    }
}

fn args_equivalent(lhs: &[Arg], rhs: &[Arg]) -> bool {
    lhs.len() == rhs.len()
        && lhs
            .iter()
            .zip(rhs)
            .all(|(a, b)| a.name == b.name && exprs_equivalent(&a.value, &b.value))
}

/// Whether `expr` reads a variable with a proven class. A base Math
/// call on such a value can dispatch to a method ry has not audited,
/// so RY122 treats the call as unknown. The synthesized `$` field
/// name is not a variable read.
fn reads_known_classed_ident(expr: &Expr, scope: &Scope) -> bool {
    match expr {
        Expr::Ident { name, .. } => scope.get(name).is_some_and(|ty| ty.class.has_known_class()),
        Expr::Index {
            base, kind, args, ..
        } => {
            reads_known_classed_ident(base, scope)
                || proven_classed_element(base, *kind, args, scope)
                || (*kind != IndexKind::Dollar
                    && args
                        .iter()
                        .any(|arg| reads_known_classed_ident(&arg.value, scope)))
        }
        Expr::Call { args, .. } => args
            .iter()
            .any(|arg| reads_known_classed_ident(&arg.value, scope)),
        Expr::UnaryOp { expr, .. } => reads_known_classed_ident(expr, scope),
        _ => false,
    }
}

/// Whether a schema proves the extracted element itself classed (a
/// `Math` method can then run arbitrary code). Unknown element types
/// keep the receiver-only verdict, the same accepted uncertainty as
/// an unknown-class function parameter.
fn proven_classed_element(base: &Expr, kind: IndexKind, args: &[Arg], scope: &Scope) -> bool {
    let Expr::Ident { name, .. } = base else {
        return false;
    };
    let Some(schema) = scope.get(name).and_then(|ty| ty.columns.clone()) else {
        return false;
    };
    let element = match (kind, args) {
        (IndexKind::Dollar, [_]) => dollar_argument_name(args).and_then(|field| {
            schema
                .get(field)
                .or_else(|| schema.unique_prefix_match(field))
        }),
        (IndexKind::Double, [arg]) => match &arg.value {
            Expr::String(field, _) => schema.get(field),
            Expr::Integer(index, _) => schema.get(&format!("[[{index}]]")),
            // `[[1]]` spelled with a double is R's default spelling.
            Expr::Double(value, _) if value.is_finite() && value.fract() == 0.0 => {
                schema.get(&format!("[[{}]]", *value as i64))
            }
            _ => None,
        },
        _ => None,
    };
    element.is_some_and(|ty| ty.class.has_known_class())
}

fn printf_argument_count(format: &str) -> Option<usize> {
    let bytes = format.as_bytes();
    let mut index = 0;
    let mut count = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        index += 1;
        if bytes.get(index) == Some(&b'%') {
            index += 1;
            continue;
        }
        while let Some(byte) = bytes.get(index).copied() {
            if byte == b'*' || byte == b'$' {
                return None;
            }
            index += 1;
            if byte.is_ascii_alphabetic() {
                count += 1;
                break;
            }
        }
    }
    Some(count)
}
