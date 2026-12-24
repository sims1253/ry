use super::*;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr};
use std::collections::BTreeSet;
use std::ops::ControlFlow;

/// Extract a type narrowing from an `if` condition expression.
/// Recognizes:
///   * `is.numeric(x)` / `is.double(x)` / `is.integer(x)` /
///     `is.character(x)` / `is.logical(x)` / `is.complex(x)` /
///     `is.list(x)` / `is.function(x)` / `is.null(x)`
///   * negated forms of all the predicates above
///
/// The variable named by a predicate's first argument, if that argument is
/// a bare identifier.
pub(super) fn first_arg_ident(args: &[Arg]) -> Option<String> {
    args.first().and_then(|a| match &a.value {
        Expr::Ident { name, .. } => Some(name.clone()),
        _ => None,
    })
}

/// The `RType` a predicate call tests for. `inherits(x, "foo")` reads its
/// class from the second argument; every other name maps through
/// `predicate_target`, then the `is.<class>` fallback.
pub(super) fn predicate_call_target(name: &str, args: &[Arg]) -> Option<RType> {
    if name == "inherits" {
        args.get(1).and_then(|arg| match &arg.value {
            Expr::String(class, _) if !class.is_empty() => {
                Some(RType::unknown().with_class(ClassVector::guard(class)))
            }
            _ => None,
        })
    } else {
        predicate_target(name).or_else(|| s3_predicate_target(name))
    }
}

pub(crate) fn extract_builtin_type_narrowing(cond: &Expr) -> Narrowing {
    if let Some(var) = non_empty_length_guard_var(cond) {
        return non_null_then(var);
    }
    if let Some(fact) = length_lower_bound_fact(cond, true) {
        return fact;
    }
    if let Some(fact) = length_lower_bound_fact(cond, false) {
        // The bound holds where the comparison fails: the else
        // branch, and the continuation after a diverging then branch
        // (`if (length(x) <= 1L) stop(...)`).
        return Narrowing::Compound {
            base: Box::new(Narrowing::None),
            on_true: Vec::new(),
            on_false: vec![fact],
        };
    }
    match cond {
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return Narrowing::None;
            };
            if let Some(var) = missing_test_var(cond) {
                // Compound facts apply as then-branch facts: the else
                // branch of `missing(x)` has `x` supplied.
                return Narrowing::Compound {
                    base: Box::new(Narrowing::None),
                    on_true: Vec::new(),
                    on_false: vec![Narrowing::Supplied { var }],
                };
            }
            let Some(target) = predicate_call_target(name, args) else {
                return Narrowing::None;
            };
            let Some(var) = first_arg_ident(args) else {
                return Narrowing::None;
            };
            // `is.null(x)` (non-negated): fall through to Positive with
            // target = NULL. The Positive arm narrows `var` to NULL in the
            // then branch and narrows it AWAY from NULL in the else branch
            // (the motivating case: `if (is.null(x)) ... else x()`).
            Narrowing::Positive { var, target }
        }
        Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } => {
            if let Some(fact) = length_lower_bound_fact(expr, false) {
                return fact;
            }
            // `!(length(x) > 1L)` is false where the comparison holds.
            if let Some(fact) = length_lower_bound_fact(expr, true) {
                return Narrowing::Compound {
                    base: Box::new(Narrowing::None),
                    on_true: Vec::new(),
                    on_false: vec![fact],
                };
            }
            if let Some(var) = length_guard_var(expr) {
                return Narrowing::NonNullElse { var };
            }
            if let Some(var) = missing_test_var(expr) {
                return Narrowing::Supplied { var };
            }
            let Expr::Call { func, args, .. } = expr.as_ref() else {
                return Narrowing::None;
            };
            let Expr::Ident { name, .. } = func.as_ref() else {
                return Narrowing::None;
            };
            let Some(var) = first_arg_ident(args) else {
                return Narrowing::None;
            };
            let Some(target) = predicate_call_target(name, args) else {
                return Narrowing::None;
            };
            Narrowing::Negative { var, target }
        }
        Expr::BinOp {
            op: BinOpKind::Eq,
            lhs,
            rhs,
            ..
        } if is_literal_eq(rhs, 0.0) => {
            if let Some(var) = length_guard_var(lhs) {
                Narrowing::NonNullElse { var }
            } else {
                Narrowing::None
            }
        }
        Expr::BinOp {
            op: BinOpKind::OrOr,
            lhs,
            rhs,
            ..
        } => {
            // A false disjunction proves every disjunct false, so each
            // `is.null(x)` disjunct makes `x` non-NULL whatever the others
            // test (`if (is.null(x) || x == 1) return(NULL)`, #692): the
            // mirror of the `&&` arm below. A right operand that may assign
            // `x` voids the left operand's fact about it.
            let on_false: Vec<Narrowing> = disjunct_else_facts(extract_builtin_type_narrowing(lhs))
                .into_iter()
                .filter(|fact| !fact.mentions_where(&|var| may_assign(rhs, var)))
                .chain(disjunct_else_facts(extract_builtin_type_narrowing(rhs)))
                .collect();
            // A `length(y) != 1L` disjunct holds alongside the others
            // (`length(x) <= 1L || length(y) != 1L`, #838). It is the base
            // because it acts only on the else branch.
            let base = match scalar_false_path_fact(cond) {
                Some((var, target)) => Narrowing::ScalarElse { var, target },
                None => Narrowing::None,
            };
            if on_false.is_empty() {
                return base;
            }
            Narrowing::Compound {
                base: Box::new(base),
                on_true: Vec::new(),
                on_false,
            }
        }
        Expr::BinOp {
            op: BinOpKind::And | BinOpKind::AndAnd,
            lhs,
            rhs,
            ..
        } => {
            // A true conjunction proves each conjunct.  In particular,
            // `if (ready & !is.null(x))` makes `x` non-null in the body;
            // retaining the NULL default there fabricates length-zero
            // comparisons such as `x %in% c("a", "b")`. Every conjunct
            // counts (`!is.null(a) && !is.null(b)` proves both), and a
            // false conjunction proves none.
            let on_true: Vec<Narrowing> = [lhs.as_ref(), rhs.as_ref()]
                .into_iter()
                .flat_map(|operand| conjunct_then_facts(extract_builtin_type_narrowing(operand)))
                .collect();
            if on_true.is_empty() {
                return Narrowing::None;
            }
            Narrowing::Compound {
                base: Box::new(Narrowing::None),
                on_true,
                on_false: Vec::new(),
            }
        }
        _ => Narrowing::None,
    }
}

/// Fact established when a rejecting `||` chain is false. R's short-circuit
/// semantics guarantee every operand was false, so `length(x) != 1` proves
/// length one in the continuation. A false `!is.*(x)` operand independently
/// establishes its positive type predicate.
fn scalar_false_path_fact(expr: &Expr) -> Option<(String, Option<RType>)> {
    fn visit(expr: &Expr, leaves: &mut Vec<Expr>) {
        if let Expr::BinOp {
            op: BinOpKind::OrOr,
            lhs,
            rhs,
            ..
        } = expr
        {
            visit(lhs, leaves);
            visit(rhs, leaves);
        } else {
            leaves.push(expr.clone());
        }
    }

    fn length_not_one_var(expr: &Expr) -> Option<String> {
        let Expr::BinOp {
            op: BinOpKind::Ne,
            lhs,
            rhs,
            ..
        } = expr
        else {
            return None;
        };
        length_guard_var(compared_with_one(lhs, rhs)?)
    }

    fn false_path_target(expr: &Expr, var: &str) -> Option<RType> {
        let Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } = expr
        else {
            return None;
        };
        let Narrowing::Positive {
            var: predicate_var,
            target,
        } = extract_builtin_type_narrowing(expr)
        else {
            return None;
        };
        (predicate_var == var && target.mode != Mode::Null).then_some(target)
    }

    let mut leaves = Vec::new();
    visit(expr, &mut leaves);
    let var = leaves.iter().find_map(length_not_one_var)?;
    let target = leaves.iter().find_map(|leaf| false_path_target(leaf, &var));
    Some((var, target))
}

/// A then-branch-only non-NULL fact; the else branch learns nothing.
pub(super) fn non_null_then(var: String) -> Narrowing {
    Narrowing::Compound {
        base: Box::new(Narrowing::None),
        on_true: vec![Narrowing::Negative {
            var,
            target: RType::new(Mode::Null, Length::Zero),
        }],
        on_false: Vec::new(),
    }
}

/// The facts a true conjunct contributes to a conjunction: the
/// non-NULL facts below, or a proven length lower bound.
pub(super) fn conjunct_then_facts(conjunct: Narrowing) -> Vec<Narrowing> {
    let is_bound = |fact: &Narrowing| matches!(fact, Narrowing::LengthAtLeast { .. });
    match conjunct {
        fact if is_bound(&fact) => vec![fact],
        // A nested conjunction (`a && length(x) > 1L && b`) keeps its
        // bounds alongside its non-NULL facts.
        Narrowing::Compound { base, on_true, .. }
            if matches!(*base, Narrowing::None)
                && !on_true.is_empty()
                && on_true
                    .iter()
                    .all(|fact| is_bound(fact) || is_non_null_fact(fact)) =>
        {
            on_true
        }
        conjunct => non_null_then_facts(conjunct),
    }
}

/// The facts a false disjunct contributes to a disjunction: the
/// non-NULL facts below, or a proven length lower bound
/// (`length(x) <= 1L || is.null(y)`, issue #838). A nested chain's
/// scalar base is dropped: the outer chain recomputes it over every leaf.
pub(super) fn disjunct_else_facts(disjunct: Narrowing) -> Vec<Narrowing> {
    let is_bound = |fact: &Narrowing| matches!(fact, Narrowing::LengthAtLeast { .. });
    match disjunct {
        Narrowing::Compound {
            base,
            on_true,
            on_false,
        } if matches!(*base, Narrowing::None | Narrowing::ScalarElse { .. })
            && on_true.is_empty()
            && on_false
                .iter()
                .all(|fact| is_bound(fact) || is_non_null_fact(fact)) =>
        {
            on_false
        }
        disjunct => non_null_else_facts(disjunct),
    }
}

/// The non-NULL facts a true conjunct proves: `!is.null(x)`, or the
/// facts of a nested conjunction or length guard.
pub(super) fn non_null_then_facts(conjunct: Narrowing) -> Vec<Narrowing> {
    match conjunct {
        fact if is_non_null_fact(&fact) => vec![fact],
        Narrowing::Compound { base, on_true, .. }
            if matches!(*base, Narrowing::None)
                && !on_true.is_empty()
                && on_true.iter().all(is_non_null_fact) =>
        {
            on_true
        }
        _ => Vec::new(),
    }
}

/// Whether evaluating `expr` may bind `name`: an assignment to it (`<-`,
/// `<<-`, `assign("name", v)`) or a `for` over it at any depth outside
/// function bodies, including inside nested control flow.
pub(super) fn may_assign(expr: &Expr, name: &str) -> bool {
    // A replacement (`length(x) <- 1L`, `x[1] <- v`, `x$a <- v`) rebinds
    // its root variable.
    fn root(target: &Expr) -> Option<&str> {
        match target {
            Expr::Ident { name, .. } => Some(name),
            Expr::Index { base, .. } => root(base),
            Expr::Call { args, .. } => args.first().and_then(|arg| root(&arg.value)),
            _ => None,
        }
    }
    let binds = |target: &Expr| root(target) == Some(name);
    walk_expr(
        expr,
        Walk {
            fn_bodies: false,
            ..Walk::ALL
        },
        |node, _| {
            match node {
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                ..
            }) if binds(lhs) => ControlFlow::Break(()),
            AstNode::Stmt(Stmt::Assign { target, .. }) if binds(target) => ControlFlow::Break(()),
            AstNode::Stmt(Stmt::For { name: bound, .. }) if bound == name => ControlFlow::Break(()),
            // `assign()` under any prefix, with `x` bound as R binds it; a
            // computed name may be this one.
            AstNode::Expr(Expr::Call { func, args, .. })
                if ident_name(func)
                    .is_some_and(|callee| crate::semantic_lists::bare_name(callee) == "assign")
                    && match_arguments(
                        &["x", "value", "pos", "envir", "inherits", "immediate"],
                        args,
                    )
                    .arg_for_param(0)
                    .is_none_or(|index| {
                        !matches!(&args[index].value, Expr::String(bound, _) if bound != name)
                    }) =>
            {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(Descend::Into),
        }
        },
    )
    .is_break()
}

/// The non-NULL facts a false disjunct proves: `is.null(x)`, or the facts
/// of a nested disjunction.
pub(super) fn non_null_else_facts(disjunct: Narrowing) -> Vec<Narrowing> {
    match disjunct {
        Narrowing::Positive { var, target } if target.mode == Mode::Null => {
            vec![Narrowing::Negative { var, target }]
        }
        Narrowing::Compound {
            base,
            on_true,
            on_false,
        } if matches!(*base, Narrowing::None)
            && on_true.is_empty()
            && on_false.iter().all(is_non_null_fact) =>
        {
            on_false
        }
        _ => Vec::new(),
    }
}

pub(super) fn is_non_null_fact(fact: &Narrowing) -> bool {
    matches!(fact, Narrowing::Negative { target, .. } if target.mode == Mode::Null)
}

/// The `x` of `length(x) == 1` or `length(x) > 0`: both are FALSE for NULL.
pub(super) fn non_empty_length_guard_var(expr: &Expr) -> Option<String> {
    match expr {
        Expr::BinOp {
            op: BinOpKind::Eq,
            lhs,
            rhs,
            ..
        } => length_guard_var(compared_with_one(lhs, rhs)?),
        Expr::BinOp {
            op: BinOpKind::Gt,
            lhs,
            rhs,
            ..
        } if is_literal_eq(rhs, 0.0) => length_guard_var(lhs),
        _ => None,
    }
}

/// A whole-number literal as a count, for the length-comparison
/// guard shapes (see [`super::whole_number_literal`]).
pub(super) fn literal_count(expr: &Expr) -> Option<usize> {
    whole_number_literal(expr)
}

/// The length lower bound a comparison against `length(var)` proves
/// on the path where it evaluates to `truth`: `length(x) > 1L` true,
/// or `length(x) <= 1L` false, both prove at least two elements.
/// Bounds below two are the existing non-NULL/nonempty guards' job.
pub(super) fn length_lower_bound_fact(expr: &Expr, truth: bool) -> Option<Narrowing> {
    let Expr::BinOp { op, lhs, rhs, .. } = expr else {
        return None;
    };
    // Normalize to `length(var) <op> k`, flipping a literal-left form.
    let (var, op, k) = match (length_guard_var(lhs), length_guard_var(rhs)) {
        (Some(var), _) => (var, *op, literal_count(rhs)?),
        (None, Some(var)) => {
            let flipped = match op {
                BinOpKind::Lt => BinOpKind::Gt,
                BinOpKind::Le => BinOpKind::Ge,
                BinOpKind::Gt => BinOpKind::Lt,
                BinOpKind::Ge => BinOpKind::Le,
                _ => return None,
            };
            (var, flipped, literal_count(lhs)?)
        }
        (None, None) => return None,
    };
    let min = match (truth, op) {
        (true, BinOpKind::Gt) | (false, BinOpKind::Le) => k.checked_add(1)?,
        (true, BinOpKind::Ge) | (false, BinOpKind::Lt) => k,
        _ => return None,
    };
    (min >= 2).then_some(Narrowing::LengthAtLeast { var, min })
}

/// The argument of a `missing(x)` call, bare or with any `pkg::` prefix
/// (`bare_name`), as the supply analysis's `is_missing_head` reads it.
/// A qualified head is still an `Expr::Ident`, so `missing(x)` and
/// `!missing(x)` accept the same forms.
pub(super) fn missing_test_var(expr: &Expr) -> Option<String> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    let name = ident_name(func)?;
    if crate::semantic_lists::bare_name(name) != "missing" || args.len() != 1 {
        return None;
    }
    first_arg_ident(args)
}

pub(super) fn length_guard_var(expr: &Expr) -> Option<String> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    if !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "length") {
        return None;
    }
    first_arg_ident(args)
}

/// Extract the literal non-empty package name and span from a
/// `requireNamespace(package, ..., quietly = FALSE)` call's arguments using
/// R's three-pass formal matching (exact, partial before `...`, positional).
/// Rejects forwarded `...`, duplicate `package` bindings, and dynamic values.
pub(crate) fn literal_require_namespace_package(args: &[Arg]) -> Option<(&str, Span)> {
    if args.iter().any(|arg| {
        arg.name.is_none() && matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
    }) {
        return None;
    }
    let matched = match_arguments(&["package", "...", "quietly"], args);
    // Reject repeated exact matches (`package = "a", package = "b"`).
    if matched
        .param_for_arg
        .iter()
        .filter(|bound| **bound == Some(0))
        .count()
        != 1
    {
        return None;
    }
    // Reject multiple partial prefixes of `package` when no exact `package`
    // absorbed formal 0 first (in R, `requireNamespace(p = "a", pa = "b")`
    // errors with multiple matches).
    let has_exact_package = args
        .iter()
        .any(|arg| arg.name.as_deref() == Some("package"));
    if !has_exact_package
        && args
            .iter()
            .filter(|arg| {
                arg.name
                    .as_deref()
                    .is_some_and(|name| !name.is_empty() && "package".starts_with(name))
            })
            .count()
            > 1
    {
        return None;
    }
    let index = matched.arg_for_param(0)?;
    let Expr::String(package, span) = &args[index].value else {
        return None;
    };
    if package.is_empty() {
        return None;
    }
    Some((package.as_str(), *span))
}

impl Checker {
    /// `is.numeric(x)` or its negation, resolved to base, on a binding
    /// [`never_numeric`] covers: the binding and the truth of `cond` on the
    /// path where `is.numeric(x)` would be TRUE, which R never takes.
    fn never_numeric_test(&self, cond: &Expr, scope: &Scope) -> Option<(String, bool)> {
        let mut truth = true;
        let mut test = cond;
        while let Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } = test
        {
            truth.toggle();
            test = expr;
        }
        let Expr::Call { func, args, .. } = test else {
            return None;
        };
        let name = ident_name(func)?;
        let var = first_arg_ident(args)?;
        (crate::semantic_lists::bare_name(name) == "is.numeric"
            && args.len() == 1
            && self.resolves_to_base(name, scope)
            && scope.get(&var).is_some_and(|existing| {
                never_numeric(existing) && !self.s3_method_may_apply("is.numeric", existing, scope)
            }))
        .then_some((var, truth))
    }

    /// The subjects of the guards in `cond` whose built-in callee
    /// (`is.null(x)`, `length(x)`, ...) may be rebound here. A project or
    /// local redefinition may answer anything, so it proves nothing about
    /// its subject; the other guards in `cond` still do.
    fn rebound_guard_subjects(&self, cond: &Expr, scope: &Scope, subjects: &mut HashSet<String>) {
        match cond {
            Expr::UnaryOp { expr, .. } => self.rebound_guard_subjects(expr, scope, subjects),
            Expr::BinOp { lhs, rhs, .. } => {
                self.rebound_guard_subjects(lhs, scope, subjects);
                self.rebound_guard_subjects(rhs, scope, subjects);
            }
            Expr::Call { func, args, .. } => {
                if let Some(name) = ident_name(func)
                    && builtin_guard_callee(name)
                    && !self.guard_callee_resolves_to_base(name, scope)
                    && let Some(subject) = first_arg_ident(args)
                {
                    subjects.insert(subject);
                }
            }
            _ => {}
        }
    }

    /// Restrict compound facts to predicates without intervening writes or calls.
    fn compound_guard_is_pure(&self, cond: &Expr, scope: &Scope) -> bool {
        match cond {
            Expr::BinOp {
                op: BinOpKind::AndAnd | BinOpKind::OrOr,
                lhs,
                rhs,
                ..
            } => self.compound_guard_is_pure(lhs, scope) && self.compound_guard_is_pure(rhs, scope),
            Expr::UnaryOp {
                op: UnaryOpKind::Not,
                expr,
                ..
            } => self.compound_guard_is_pure(expr, scope),
            Expr::Call { func, args, .. } => {
                let Some(name) = ident_name(func) else {
                    return false;
                };
                compound_predicate_target(name, args).is_some()
                    && self.resolves_to_base(name, scope)
                    && !scope.data_mask_unknown
                    && !scope.uncertainty.effects
                    && matches!(args.first().map(|arg| &arg.value), Some(Expr::Ident { .. }))
            }
            _ => false,
        }
    }

    fn compound_guard_facts(cond: &Expr, truth: bool) -> Vec<Narrowing> {
        match cond {
            Expr::BinOp { op, lhs, rhs, .. }
                if (*op == BinOpKind::AndAnd && truth) || (*op == BinOpKind::OrOr && !truth) =>
            {
                let mut facts = Self::compound_guard_facts(lhs, truth);
                facts.extend(Self::compound_guard_facts(rhs, truth));
                facts
            }
            Expr::UnaryOp {
                op: UnaryOpKind::Not,
                expr,
                ..
            } => Self::compound_guard_facts(expr, !truth),
            Expr::Call { func, args, .. } => {
                let Some(target) =
                    ident_name(func).and_then(|name| compound_predicate_target(name, args))
                else {
                    return Vec::new();
                };
                let Some(var) = first_arg_ident(args) else {
                    return Vec::new();
                };
                vec![if truth {
                    Narrowing::Positive { var, target }
                } else {
                    Narrowing::Negative { var, target }
                }]
            }
            _ => Vec::new(),
        }
    }

    /// The facts `cond` proves, minus those about the subject of a guard
    /// whose built-in callee may be rebound.
    pub(crate) fn extract_type_narrowing(&self, cond: &Expr, scope: &Scope) -> Narrowing {
        let mut rebound = HashSet::new();
        self.rebound_guard_subjects(cond, scope, &mut rebound);
        let narrowing = self.extract_unscreened_type_narrowing(cond, scope);
        // A length bound needs the scalar guard's screens
        // (docs/scalar-guards.md): base comparisons, a `length` that
        // reports the storage length, and no rebinding of the subject
        // within the condition.
        let narrowing = narrowing.without_length_bounds(&|var| {
            self.project_defines_comparison_method()
                || ["<", "<=", ">", ">="]
                    .iter()
                    .any(|op| super::ops_chooser::operator_rebound(self, op, scope))
                || !self.equality_length_guard_proves_scalar(var, cond, scope)
                || may_assign(cond, var)
        });
        if rebound.is_empty() {
            narrowing
        } else {
            narrowing.without(&rebound)
        }
    }

    /// Signature-declared predicates extend the built-in predicate vocabulary
    /// only when ordinary typeshed resolution establishes their provenance.
    fn extract_unscreened_type_narrowing(&self, cond: &Expr, scope: &Scope) -> Narrowing {
        let built_in = extract_builtin_type_narrowing(cond);
        if let Some((var, truth)) = self.never_numeric_test(cond, scope) {
            let fact = vec![Narrowing::Unreached { var }];
            let (on_true, on_false) = if truth {
                (fact, Vec::new())
            } else {
                (Vec::new(), fact)
            };
            return Narrowing::Compound {
                base: Box::new(built_in),
                on_true,
                on_false,
            };
        }
        if !scope.loop_vector_bindings.is_empty()
            && let Some(var) = self.scalar_assertion_subject(cond, scope)
        {
            return Narrowing::Compound {
                base: Box::new(built_in),
                on_true: vec![Narrowing::ScalarThen { var }],
                on_false: Vec::new(),
            };
        }
        let mut compound = cond;
        while let Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } = compound
        {
            compound = expr;
        }
        if matches!(
            compound,
            Expr::BinOp {
                op: BinOpKind::AndAnd | BinOpKind::OrOr,
                ..
            }
        ) && self.compound_guard_is_pure(cond, scope)
        {
            return Narrowing::Compound {
                base: Box::new(built_in),
                on_true: Self::compound_guard_facts(cond, true),
                on_false: Self::compound_guard_facts(cond, false),
            };
        }
        if !matches!(built_in, Narrowing::None) {
            return built_in;
        }
        if let Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } = cond
        {
            return match self.extract_type_narrowing(expr, scope) {
                Narrowing::Positive { var, target } => Narrowing::Negative { var, target },
                Narrowing::Negative { var, target } => Narrowing::Positive { var, target },
                _ => Narrowing::None,
            };
        }
        let Expr::Call { func, args, .. } = cond else {
            return Narrowing::None;
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            return Narrowing::None;
        };
        // Predicate facts require the same provenance as ordinary calls.
        // A local value/function shadows a bare stub, while a qualified
        // name is resolved only in its explicit package.
        if !has_double_colon(name)
            && scope.get(name).is_some()
            && scope.function_alias(name).is_none()
        {
            return Narrowing::None;
        }
        let Some(signature) = self.resolve_predicate_sig(name) else {
            return Narrowing::None;
        };
        let Some(predicate) = signature.predicate else {
            return Narrowing::None;
        };
        let Some(subject_index) =
            bound_argument_index(&signature.params, args, &predicate.subject_param)
        else {
            return Narrowing::None;
        };
        let Some(Expr::Ident { name: var, .. }) = args.get(subject_index).map(|arg| &arg.value)
        else {
            return Narrowing::None;
        };
        Narrowing::Positive {
            var: var.clone(),
            target: if predicate.target.class_openness.is_some() {
                json_rtype_to_rtype(&predicate.target)
            } else {
                guard_target(json_rtype_to_rtype(&predicate.target))
            },
        }
    }

    /// A literal-package `requireNamespace` test whose result selects a
    /// branch (RY123): the package and whether the `then` branch is the
    /// one where loading failed. Base `requireNamespace` returns `FALSE`
    /// on a failed load with or without `quietly = TRUE` (it wraps
    /// `loadNamespace` in `tryCatch`; `quietly` only suppresses the
    /// message), so no `quietly` shape is required. A masked
    /// `requireNamespace` (anything [`Checker::resolves_to_base`]
    /// rejects) and a dynamic package name prove nothing.
    pub(crate) fn failed_namespace_guard(
        &self,
        cond: &Expr,
        scope: &Scope,
    ) -> Option<(String, bool)> {
        // Rebound-ness of `!` cannot change while unrolling it.
        if ops_chooser::operator_rebound(self, "!", scope) {
            return None;
        }
        let mut negated = false;
        let mut test = cond;
        while let Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } = test
        {
            negated.toggle();
            test = expr;
        }
        let Expr::Call { func, args, .. } = test else {
            return None;
        };
        let name = ident_name(func)?;
        if crate::semantic_lists::bare_name(name) != "requireNamespace"
            || !self.resolves_to_base(name, scope)
            || scope.data_mask_unknown
        {
            return None;
        }
        let (package, _) = literal_require_namespace_package(args)?;
        Some((package.to_owned(), negated))
    }

    /// RY132: report a literal package reference (`pkg::`, `pkg:::`,
    /// `library()`, `require()`, `requireNamespace()`, `box::use()`) in a
    /// package source directory when `DESCRIPTION` does not declare the
    /// package in `Depends`, `Imports`, `Suggests`, or `Enhances` (or the
    /// implicit package set for the directory).
    pub(crate) fn check_declared_package_dependency(&mut self, package: &str, span: Span) {
        if self.caught_namespace_probe_depth > 0 || package.is_empty() {
            return;
        }
        let Some(declared) = &self.package_facts.declared_packages else {
            return;
        };
        if declared.contains(package) {
            return;
        }
        self.emit(
            Severity::Warning,
            span,
            "RY132",
            format!("package `{package}` is not declared in `DESCRIPTION`"),
        );
    }

    /// The shared RY132 gate for `pkg::name` / `pkg:::name` in value and
    /// call-head positions, mirroring RY123's lexical and operator-rebind
    /// guards.
    pub(crate) fn maybe_check_undeclared_namespace_access(
        &mut self,
        name: &str,
        span: Span,
        scope: &Scope,
    ) {
        if self.package_facts.declared_packages.is_none()
            || self.caught_namespace_probe_depth > 0
            || !has_double_colon(name)
            || super::call::is_user_infix_name(name)
            || self.qualified_name_bound_locally(name, scope)
        {
            return;
        }
        if name.starts_with('`') && name.ends_with('`') && name.len() >= 2 {
            return;
        }
        let Some((package, _)) = crate::resolve::split_qualified(name) else {
            return;
        };
        let operator = match crate::semantic_lists::rsplit_double_colon(name) {
            Some((pkg_raw, _)) if pkg_raw.ends_with(':') => ":::",
            _ => "::",
        };
        if ops_chooser::operator_rebound(self, operator, scope) {
            return;
        }
        self.check_declared_package_dependency(package, span);
    }

    /// The shared RY123 access gate for value and call-head positions:
    /// the cheap empty-fact check runs first (the set is empty in
    /// almost all inference), then the qualified spelling must not be
    /// bound locally under either position's rule.
    pub(crate) fn maybe_check_failed_namespace_access(
        &mut self,
        name: &str,
        span: Span,
        scope: &Scope,
    ) {
        if scope.failed_namespaces.is_empty()
            || !has_double_colon(name)
            || super::call::is_user_infix_name(name)
            || self.qualified_name_bound_locally(name, scope)
        {
            return;
        }
        self.check_failed_namespace_access(name, span, scope);
    }

    /// RY123: a `pkg::name` / `pkg:::name` access whose package is proven
    /// unloaded on this branch. A rebound `::`/`:::` operator runs instead
    /// of the namespace lookup, so it proves nothing.
    pub(crate) fn check_failed_namespace_access(&mut self, name: &str, span: Span, scope: &Scope) {
        if scope.failed_namespaces.is_empty() || self.caught_namespace_probe_depth > 0 {
            return;
        }
        // A fully backticked `` `pkg::f` `` is one lexical symbol, not
        // an access; the parser keeps its ticks (a real access arrives
        // decoded, e.g. `` `my::pkg`::f `` as `my::pkg::f`, which
        // `split_qualified` keys on the literal `my::pkg`).
        if name.starts_with('`') && name.ends_with('`') && name.len() >= 2 {
            return;
        }
        let Some((package, _)) = crate::resolve::split_qualified(name) else {
            return;
        };
        if !scope.failed_namespaces.contains(package) {
            return;
        }
        // The operator is the split `split_qualified` made: `:::`
        // only when the raw package part ends in a third colon, so a
        // quoted package containing `:::` (`` `a:::b`::c ``) still
        // keys the rebound test on `::`.
        let operator = match crate::semantic_lists::rsplit_double_colon(name) {
            Some((pkg_raw, _)) if pkg_raw.ends_with(':') => ":::",
            _ => "::",
        };
        if ops_chooser::operator_rebound(self, operator, scope) {
            return;
        }
        self.emit(
            Severity::Warning,
            span,
            "RY123",
            format!(
                "`{name}` needs the `{package}` namespace, but `requireNamespace(\"{package}\")` returned `FALSE` on this branch"
            ),
        );
    }

    /// Infer a caught `tryCatch` probe expression with RY123 silenced:
    /// the depth inc/dec pairing lives in this one small function so
    /// early returns inside inference cannot unbalance it.
    pub(crate) fn infer_caught_namespace_probe(&mut self, expr: &Expr, scope: &mut Scope) -> RType {
        self.caught_namespace_probe_depth += 1;
        let result = self.infer(expr, scope);
        self.caught_namespace_probe_depth -= 1;
        result
    }

    /// The narrowing for a condition that selects code: an `if` test, the
    /// left of `&&`/`||`, or an assertion (`stopifnot()`) whose passing path
    /// is the continuation. A defaulted parameter's type describes only the
    /// omitted-argument call shape (`diagnostic_parameter_type`). A passing
    /// test that reads it but proves nothing about it (`is_tensor(dims)`,
    /// `"pt" %in% colnames(width)`) may be exactly the test that default
    /// fails, so the arm it selects sees what a supplied argument would
    /// (#710).
    pub(crate) fn extract_branch_narrowing(&self, cond: &Expr, scope: &Scope) -> Narrowing {
        // `if (has_x)` / `if (!has_x)` test the predicate `has_x` holds.
        let negated;
        let cond = match cond {
            Expr::Ident { name, .. } => scope.condition_alias(name).unwrap_or(cond),
            Expr::UnaryOp {
                op: UnaryOpKind::Not,
                expr,
                span,
            } => match ident_name(expr).and_then(|name| scope.condition_alias(name)) {
                Some(alias) => {
                    negated = Expr::UnaryOp {
                        op: UnaryOpKind::Not,
                        expr: Box::new(alias.clone()),
                        span: *span,
                    };
                    &negated
                }
                None => cond,
            },
            _ => cond,
        };
        let narrowing = self.extract_type_narrowing(cond, scope);
        if scope.default_parameter_bindings.is_empty() {
            return narrowing;
        }
        let undecided = |truth: bool| -> Vec<Narrowing> {
            self.tested_names(cond, truth, scope)
                .into_iter()
                .filter(|name| {
                    scope.is_default_parameter(name)
                        && scope.get(name).is_some_and(|t| !t.mode.is_unknown())
                        && !narrowing.mentions(name)
                })
                .map(|var| Narrowing::Supplied { var })
                .collect()
        };
        let (on_true, on_false) = (undecided(true), undecided(false));
        if on_true.is_empty() && on_false.is_empty() {
            return narrowing;
        }
        Narrowing::Compound {
            base: Box::new(narrowing),
            on_true,
            on_false,
        }
    }

    /// The names that some passing (TRUE) test ry cannot decide read, on
    /// every way `cond` can evaluate to `truth`. A failing test proves
    /// nothing, and neither does a test ry narrows itself (`missing(x)`,
    /// `is.null(x)`). `a && b` is TRUE one way (both TRUE) and FALSE two
    /// ways (`a` FALSE, or `a` TRUE then `b` FALSE), so the names of a
    /// two-way path are those both ways share; `||` is the mirror image and
    /// `!` flips the path.
    fn tested_names(&self, cond: &Expr, truth: bool, scope: &Scope) -> BTreeSet<String> {
        match cond {
            Expr::BinOp {
                op: op @ (BinOpKind::And | BinOpKind::AndAnd | BinOpKind::Or | BinOpKind::OrOr),
                lhs,
                rhs,
                ..
            } => {
                let both = self.tested_names(rhs, truth, scope);
                let lhs_decides = self.tested_names(lhs, truth, scope);
                if matches!(op, BinOpKind::And | BinOpKind::AndAnd) == truth {
                    lhs_decides.union(&both).cloned().collect()
                } else {
                    let mut rhs_decides = self.tested_names(lhs, !truth, scope);
                    rhs_decides.extend(both);
                    lhs_decides.intersection(&rhs_decides).cloned().collect()
                }
            }
            Expr::UnaryOp {
                op: UnaryOpKind::Not,
                expr,
                ..
            } => self.tested_names(expr, !truth, scope),
            _ if truth => {
                let mut names = BTreeSet::new();
                let _ = self.visit_evaluated_names(cond, UnseenReads::Read, &mut |name| {
                    names.insert(name.to_owned());
                    ControlFlow::Continue(())
                });
                let decided = self.extract_type_narrowing(cond, scope);
                names.retain(|name| !decided.mentions(name));
                names
            }
            _ => BTreeSet::new(),
        }
    }

    /// Calls `on_read` with each name `expr` evaluates, until it breaks.
    /// Field names, assignment targets, closures, formulas, and arguments a
    /// stub quotes, captures, or evaluates in a data mask (`quote(x)`,
    /// `substitute(x)`, `filter(df, x > 1)`, where `x` may be a column) are
    /// not reads. `unseen` decides the calls ry cannot see into.
    pub(crate) fn visit_evaluated_names(
        &self,
        expr: &Expr,
        unseen: UnseenReads,
        on_read: &mut dyn FnMut(&str) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        ry_core::stack::grow(|| {
            let walk = Walk {
                assign_targets: false,
                assign_operands: false,
                dollar_args: false,
                fn_bodies: false,
                ..Walk::ALL
            };
            let unseen_call = || match unseen {
                UnseenReads::Read => ControlFlow::Continue(Descend::Into),
                UnseenReads::Skip => ControlFlow::Continue(Descend::Skip),
            };
            walk_expr(expr, walk, |node, _| match node {
                AstNode::Expr(Expr::Ident { name, .. }) => {
                    on_read(name)?;
                    ControlFlow::Continue(Descend::Into)
                }
                AstNode::Expr(Expr::Call { func, args, .. }) => {
                    let Some(callee) = ident_name(func) else {
                        return unseen_call();
                    };
                    if crate::semantic_lists::is_quoting_form(callee) {
                        return ControlFlow::Continue(Descend::Skip);
                    }
                    if unseen == UnseenReads::Skip && crate::collect::probes_promise(func) {
                        return ControlFlow::Continue(Descend::Skip);
                    }
                    let Some(signature) = self.resolve_typeshed_sig_ref(callee) else {
                        return unseen_call();
                    };
                    let bindings = match_params(&signature.params, args);
                    for (index, argument) in args.iter().enumerate() {
                        if !matches!(
                            eval_mode_for_arg(signature, &bindings, index),
                            Some(
                                EvalMode::QuotedSymbol
                                    | EvalMode::QuotedExpression
                                    | EvalMode::CapturesPromise
                                    | EvalMode::DataMask
                                    | EvalMode::TidySelect
                            )
                        ) {
                            self.visit_evaluated_names(&argument.value, unseen, on_read)?;
                        }
                    }
                    ControlFlow::Continue(Descend::Skip)
                }
                _ => ControlFlow::Continue(Descend::Into),
            })
        })
    }
}

/// How [`Checker::visit_evaluated_names`] treats what ry cannot see into:
/// a call no stub resolves (or whose callee is computed) and `missing(x)`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnseenReads {
    /// Such a call reads its callee and arguments, and `missing(x)` reads
    /// `x`: the branch analysis counts every possible read, so a test it
    /// cannot decide drops a default's omitted-call type (#710).
    Read,
    /// Such a call is opaque, and `missing(x)` probes without reading:
    /// a default that may force a parameter errs toward silence (#790).
    Skip,
}
