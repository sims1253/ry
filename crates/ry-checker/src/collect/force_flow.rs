//! Whether a body must force a parameter before it returns.

use super::*;

/// Return whether evaluating a block must force `name`, whether control
/// always falls through it, and whether a missing argument may be rebound
/// in the frame before being forced. All answers come from the same
/// statement walk: force detection stops at the first forcing,
/// non-falling, or rebinding statement (later reads see the new value, not
/// the argument), while fall-through continues across the whole block.
/// `relax` lets an `if` whose condition never mentions `name` count as
/// rebinding when either branch may bind it. It holds only until a
/// statement that may read `name`: such a read forces the argument in R
/// even where the force model cannot tell (`n <- length(x)`), and a local
/// may carry its value into a later condition (`isnull <- is.null(x);
/// if (isnull) x <- 1`, or `supplied <- !missing(x); if (supplied) x <- 1`).
pub(super) fn block_force_flow(
    statements: &[Stmt],
    name: &str,
    relax: bool,
    return_masked: bool,
) -> (bool, bool, bool) {
    block_force_flow_impl(statements, name, relax, return_masked, &|_, _, _| false)
}

/// Interprocedural variant of [`block_force_flow`] (#360) that consults
/// `call_forces_arg(func, args, formal_name)` on `Expr::Call` expressions.
pub(crate) fn block_must_force_with_calls(
    statements: &[Stmt],
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
) -> bool {
    block_force_flow_impl(statements, name, relax, return_masked, call_forces_arg).0
}

fn block_force_flow_impl(
    statements: &[Stmt],
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
) -> (bool, bool, bool) {
    ry_core::stack::grow(|| {
        block_force_flow_depth(statements, name, relax, return_masked, call_forces_arg, 1)
    })
}

fn block_force_flow_depth(
    statements: &[Stmt],
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> (bool, bool, bool) {
    let mut forces = false;
    let mut rebinds = false;
    let mut can_still_force = true;
    let mut falls_through = true;
    let relaxed = relax;
    let mut relax = relax;

    for statement in statements {
        let (statement_forces, statement_falls_through, statement_rebinds) = statement_force_flow(
            statement,
            name,
            relax,
            return_masked,
            call_forces_arg,
            depth,
        );
        if can_still_force {
            if statement_forces {
                forces = true;
                can_still_force = false;
            } else if !statement_falls_through || statement_rebinds {
                // Under `relax`, a bind after a read no longer counts: the
                // read already needed the argument.
                rebinds = statement_rebinds && (relax || !relaxed);
                can_still_force = false;
            }
        }
        relax &= !statement_may_read(statement, name);
        falls_through &= statement_falls_through;
    }

    (forces, falls_through, rebinds)
}

/// Whether evaluating an `if` condition or `for` iterable may read `name`:
/// an identifier outside `$`/`@` fields (`opts$x`) and closures that shadow
/// `name`, or a string spelling `name` passed to a frame-reading helper
/// (`exists("x")`, `get("x")`, `mget("x")`). Plain string literals elsewhere
/// (`label <- "x"`, `if (mode == "x")`) are data, not variable reads.
fn may_read_formal(expression: &Expr, name: &str) -> bool {
    let name = semantic_argument_name(name);
    let policy = Walk {
        dollar_args: false,
        ..Walk::ALL
    };
    walk_expr(expression, policy, |node, _| match node {
        AstNode::Expr(Expr::Function { params, .. })
        | AstNode::Stmt(Stmt::FunctionDef { params, .. })
            if params
                .iter()
                .any(|param| semantic_argument_name(&param.name) == name) =>
        {
            ControlFlow::Continue(Descend::Skip)
        }
        AstNode::Expr(Expr::Ident {
            name: mentioned, ..
        }) if semantic_argument_name(mentioned) == name => ControlFlow::Break(()),
        AstNode::Expr(Expr::Call { func, args, .. })
            if matches!(
                func.as_ref(),
                Expr::Ident { name: callee, .. }
                    if matches!(
                        crate::semantic_lists::bare_name(callee),
                        "exists" | "get" | "get0" | "mget" | "assign" | "delayedAssign" | "rm" | "remove"
                    )
            ) && args.iter().any(|argument| {
                matches!(&argument.value, Expr::String(mentioned, _) if mentioned == name)
            }) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}

/// Whether a loop body may bind `name` before reading it. Statements are
/// judged in order: a read before an unconditional bind (`y <- x + 1; x <- 1`)
/// leaves the name unbound; a conditional bind (`if (i == 1) x <- 1`) may
/// supply `name` for code after the loop only if no later statement in the
/// loop body forces or reads `name` on a pass that skipped the bind. A
/// statement that need not fall through (`if (i == 1) next`) may end this
/// pass and let a later pass reach a bind after it.
fn loop_body_may_bind(
    body: &[Stmt],
    name: &str,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> bool {
    let mut conditional_bind = false;
    for (index, statement) in body.iter().enumerate() {
        let (forces, falls_through, strict_rebinds) = statement_force_flow(
            statement,
            name,
            false,
            return_masked,
            call_forces_arg,
            depth,
        );
        if forces {
            return false;
        }
        if strict_rebinds {
            return true;
        }
        if statement_may_read(statement, name) {
            return false;
        }
        let (_, _, relaxed_rebinds) =
            statement_force_flow(statement, name, true, return_masked, call_forces_arg, depth);
        if relaxed_rebinds {
            conditional_bind = true;
        }
        if !falls_through {
            for statement in &body[index..] {
                let (forces, _, rebinds) = statement_force_flow(
                    statement,
                    name,
                    false,
                    return_masked,
                    call_forces_arg,
                    depth,
                );
                if forces {
                    return false;
                }
                if rebinds {
                    return true;
                }
                if statement_may_read(statement, name) {
                    return false;
                }
                if statement_binds(statement, name) {
                    return true;
                }
            }
            return conditional_bind;
        }
    }
    conditional_bind
}

/// Whether running `statement` may read `name`: any expression in it other
/// than a plain assignment target (`x <- 1` writes `x`; `x[1] <- 1` reads
/// it) or a function it only defines.
fn statement_may_read(statement: &Stmt, name: &str) -> bool {
    let block = |statements: &[Stmt]| {
        statements
            .iter()
            .any(|statement| statement_may_read(statement, name))
    };
    match statement {
        // Defining a function reads nothing until it is called.
        Stmt::Assign {
            value: Expr::Function { .. },
            ..
        } => false,
        Stmt::Assign { target, value, .. } => {
            may_read_formal(value, name)
                || (!matches!(target, Expr::Ident { .. } | Expr::String(..))
                    && may_read_formal(target, name))
        }
        Stmt::Expr(value) => may_read_formal(value, name),
        Stmt::If {
            cond, then, else_, ..
        } => may_read_formal(cond, name) || block(then) || else_.as_deref().is_some_and(block),
        Stmt::For { iter, body, .. } => may_read_formal(iter, name) || block(body),
        Stmt::While { cond, body, .. } => may_read_formal(cond, name) || block(body),
        Stmt::Return { value, .. } => value
            .as_ref()
            .is_some_and(|value| may_read_formal(value, name)),
        Stmt::FunctionDef { .. } => false,
    }
}

/// The branch a literal `if` condition always takes: `TRUE`/`FALSE`, or a
/// number, which R reads as `TRUE` unless it is zero.
fn literal_truth(condition: &Expr) -> Option<bool> {
    match condition {
        Expr::Logical(value, _) => Some(*value),
        Expr::Integer(value, _) => Some(*value != 0),
        Expr::Double(value, _) if !value.is_nan() => Some(*value != 0.0),
        _ => None,
    }
}

/// Whether `statement` may bind `name` in the function's own frame. An
/// undecodable binding target may be any name.
pub(super) fn statement_binds(statement: &Stmt, name: &str) -> bool {
    let name = semantic_argument_name(name);
    walk_stmt(statement, FRAME_WALK, |node, _| match frame_binding(node) {
        Some((bound, _)) if bound.is_none_or(|bound| bound == name) => ControlFlow::Break(()),
        _ if installs_in_frame(node) == Some(name) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}

/// The literal name an `assign()`/`delayedAssign()` call binds in the
/// calling frame: no argument selects another environment.
fn installs_in_frame<'a>(node: AstNode<'a>) -> Option<&'a str> {
    let AstNode::Expr(Expr::Call { func, args, .. }) = node else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    let name = semantic_argument_name(name);
    // `assign(x, value, pos, envir)`, `delayedAssign(x, value, eval.env, assign.env)`.
    let positional_limit = match strip_package(name, "base").unwrap_or(name) {
        "assign" => 2,
        "delayedAssign" => 3,
        _ => return None,
    };
    let elsewhere = args.iter().any(|argument| {
        matches!(
            argument.name.as_deref(),
            Some("pos" | "envir" | "assign.env")
        )
    }) || args
        .iter()
        .filter(|argument| argument.name.is_none())
        .count()
        > positional_limit;
    if elsewhere {
        return None;
    }
    named_or_first_positional(args, "x").and_then(|argument| string_literal(&argument.value))
}

/// `UseMethod()` and `standardGeneric()` never return to the generic body.
pub(super) fn is_dispatch_call(expression: &Expr) -> bool {
    matches!(expression, Expr::Call { func, .. }
        if matches!(func.as_ref(), Expr::Ident { name, .. }
            if matches!(bare_name(semantic_argument_name(name)), "UseMethod" | "standardGeneric")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MissingCond {
    /// Guaranteed `TRUE` when `name` is missing (`missing(x)`, `missing(x) || is.null(x)`).
    AlwaysTrue,
    /// Guaranteed `FALSE` when `name` is missing (`!missing(x)`, `!missing(x) && ...`).
    AlwaysFalse,
    /// A positive `missing(name)` conjunction whose sibling operands do not
    /// mention `name` (`missing(x) && !binned`, `!binned && missing(x)`):
    /// evaluates without forcing `name` and can take the `then` branch.
    MayTakeThen,
}

/// Evaluate `condition` with `name` missing, provided nothing evaluated
/// alongside the missingness test can touch the missing argument: `||`/`&&`
/// skip their rhs when short-circuiting, but their lhs and both sides of
/// `|`/`&` always run, and `is.null(x)` there errors. Such an operand must
/// itself be a missingness test or not mention `name`
/// (`missing(xlim) | missing(ylim)`).
fn missing_test(condition: &Expr, name: &str) -> Option<MissingCond> {
    match condition {
        Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } => match missing_test(expr, name)? {
            MissingCond::AlwaysTrue => Some(MissingCond::AlwaysFalse),
            MissingCond::AlwaysFalse => Some(MissingCond::AlwaysTrue),
            MissingCond::MayTakeThen => None,
        },
        Expr::BinOp { op, lhs, rhs, .. } => {
            let decided = match op {
                BinOpKind::OrOr | BinOpKind::Or => MissingCond::AlwaysTrue,
                BinOpKind::AndAnd | BinOpKind::And => MissingCond::AlwaysFalse,
                _ => return None,
            };
            let short_circuits = matches!(op, BinOpKind::OrOr | BinOpKind::AndAnd);
            let (left, right) = (missing_test(lhs, name), missing_test(rhs, name));
            let safe = |test: Option<MissingCond>, operand: &Expr| {
                test.is_some() || !expr_mentions(operand, name)
            };
            if (left == Some(decided) && (short_circuits || safe(right, rhs)))
                || (right == Some(decided) && safe(left, lhs))
            {
                return Some(decided);
            }
            if short_circuits && decided == MissingCond::AlwaysFalse {
                let positive = |test: Option<MissingCond>| {
                    matches!(
                        test,
                        Some(MissingCond::AlwaysTrue | MissingCond::MayTakeThen)
                    )
                };
                if left == Some(MissingCond::AlwaysTrue) && right == Some(MissingCond::AlwaysTrue) {
                    return Some(MissingCond::AlwaysTrue);
                }
                if (positive(left) && safe(right, rhs)) || (positive(right) && safe(left, lhs)) {
                    return Some(MissingCond::MayTakeThen);
                }
            }
            None
        }
        Expr::Call { func, args, .. } => {
            let [argument] = args.as_slice() else {
                return None;
            };
            (matches!(func.as_ref(), Expr::Ident { name: callee, .. } if bare_name(callee) == "missing")
                && matches!(
                    &argument.value,
                    Expr::Ident { name: probed, .. }
                        if semantic_argument_name(probed) == semantic_argument_name(name)
                ))
            .then_some(MissingCond::AlwaysTrue)
        }
        _ => literal_truth(condition).map(|truth| {
            if truth {
                MissingCond::AlwaysTrue
            } else {
                MissingCond::AlwaysFalse
            }
        }),
    }
}

/// Precomputed summary of every name a function's formals or body may bind
/// (via plain assignment, `for`, frame-local `assign`/`delayedAssign`, or
/// `box::use`), plus whether the body contains any bare `return(...)` call.
/// Cached on [`UserFn`] so interprocedural force propagation answers
/// `body_binds_name` in O(1) instead of re-walking the body on every call site.
#[derive(Debug, Default)]
pub(crate) struct BodyBoundNames {
    names: FxSet<String>,
    opaque: bool,
    pub(crate) has_bare_return: bool,
}

impl BodyBoundNames {
    pub(crate) fn compute(params: &[Param], body: &[Stmt]) -> Self {
        let mut names = FxSet::default();
        for param in params {
            names.insert(semantic_argument_name(&param.name).to_string());
        }
        let mut opaque = false;
        let mut has_bare_return = false;
        let _ = walk_stmts(body, FRAME_WALK, |node, _| -> ControlFlow<(), Descend> {
            if !opaque {
                if let Some((bound, _)) = frame_binding(node) {
                    match bound {
                        Some(bound) => {
                            names.insert(bound.to_string());
                        }
                        None => opaque = true,
                    }
                } else if let Some(installed) = installs_in_frame(node) {
                    names.insert(installed.to_string());
                }
            }
            if let AstNode::Expr(expr @ Expr::Call { func, args, .. }) = node {
                if !has_bare_return && is_bare_return_call(expr) {
                    has_bare_return = true;
                }
                if !opaque && ident_name(func) == Some("box::use") {
                    crate::box_imports::collect_box_use_attached_names(
                        args,
                        &mut names,
                        &mut opaque,
                    );
                }
            }
            ControlFlow::Continue(Descend::Into)
        });
        Self {
            names,
            opaque,
            has_bare_return,
        }
    }

    #[inline]
    pub(crate) fn binds(&self, target: &str) -> bool {
        self.opaque || self.names.contains(semantic_argument_name(target))
    }
}

/// Whether `params` or `body` may bind `target` in the function's own frame
/// (including `box::use(...)` attachments inside the body).
fn body_binds_name(params: &[Param], body: &[Stmt], target: &str) -> bool {
    let target = semantic_argument_name(target);
    params
        .iter()
        .any(|param| semantic_argument_name(&param.name) == target)
        || body
            .iter()
            .any(|statement| statement_binds(statement, target))
        || crate::box_imports::stmts_may_attach_name(body, target)
}

/// If `body` unconditionally dispatches via `UseMethod("generic")` or
/// `UseMethod("generic", object)` before any early exit or rebinding of the
/// dispatched formal, return `(formal_index, required_base_symbol)` where
/// `required_base_symbol` is `"UseMethod"`, `"::"`, or `":::"` (#360).
pub(crate) fn use_method_dispatch_formal(
    params: &[Param],
    body: &[Stmt],
    bound_names: &BodyBoundNames,
) -> Option<(usize, &'static str)> {
    let [Stmt::Expr(Expr::Call { func, args, .. })] = body else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    let bare = semantic_argument_name(name);
    let required_symbol = if bare == "UseMethod" {
        "UseMethod"
    } else if strip_package(bare, "base") == Some("UseMethod") {
        if crate::semantic_lists::has_triple_colon(bare) {
            ":::"
        } else {
            "::"
        }
    } else {
        return None;
    };
    if bound_names.binds(required_symbol) {
        return None;
    }
    if args.is_empty() || args.len() > 2 {
        return None;
    }
    let matched = ry_core::args::match_arguments(&["generic", "object"], args);
    if !matched.unmatched_named.is_empty() {
        return None;
    }
    let formal_index = match matched.arg_for_param(1) {
        Some(obj_idx) => {
            let Expr::Ident { name: obj_name, .. } = &args[obj_idx].value else {
                return None;
            };
            let obj_semantic = semantic_argument_name(obj_name);
            params
                .iter()
                .position(|p| semantic_argument_name(&p.name) == obj_semantic)?
        }
        None => 0,
    };
    let param = params.get(formal_index)?;
    (param.name != "..." && param.default.is_none()).then_some((formal_index, required_symbol))
}

/// Whether `params` or `body` may bind `return` in the function's own frame
/// (including `box::use(...)` attachments inside the body).
pub(super) fn body_may_mask_return(params: &[Param], body: &[Stmt]) -> bool {
    body_binds_name(params, body, "return")
}

fn statement_force_flow(
    statement: &Stmt,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> (bool, bool, bool) {
    ry_core::stack::grow_depth(depth, || {
        statement_force_flow_inner(
            statement,
            name,
            relax,
            return_masked,
            call_forces_arg,
            depth + 1,
        )
    })
}

fn statement_force_flow_inner(
    statement: &Stmt,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> (bool, bool, bool) {
    match statement {
        Stmt::Assign { value, .. } | Stmt::Expr(value) => {
            if let Some(returned) = return_call_value(value, return_masked) {
                (
                    returned.is_some_and(|value| {
                        expression_must_force(
                            value,
                            name,
                            relax,
                            return_masked,
                            call_forces_arg,
                            depth,
                        )
                    }),
                    false,
                    false,
                )
            } else if is_bare_return_call(value) {
                // Bare `return(...)` when `return` may be masked (#1007):
                // a masking function may not force its argument, while a
                // late-bound, conditional, or non-callable binding still lets
                // `base::return` exit.
                let forces = expression_must_force(
                    value,
                    name,
                    relax,
                    return_masked,
                    call_forces_arg,
                    depth,
                );
                (forces, false, !forces && statement_binds(statement, name))
            } else if is_dispatch_call(value) {
                (
                    expression_must_force(
                        value,
                        name,
                        relax,
                        return_masked,
                        call_forces_arg,
                        depth,
                    ),
                    false,
                    false,
                )
            } else {
                let forces = expression_must_force(
                    value,
                    name,
                    relax,
                    return_masked,
                    call_forces_arg,
                    depth,
                );
                (forces, true, !forces && statement_binds(statement, name))
            }
        }
        Stmt::If {
            cond, then, else_, ..
        } => {
            let (then_forces, then_falls, then_rebinds) =
                block_force_flow_depth(then, name, relax, return_masked, call_forces_arg, depth);
            let (else_forces, else_falls, else_rebinds) = else_
                .as_ref()
                .map(|statements| {
                    block_force_flow_depth(
                        statements,
                        name,
                        relax,
                        return_masked,
                        call_forces_arg,
                        depth,
                    )
                })
                .unwrap_or((false, true, false));
            let then_forces = then_forces
                || condition_forces_if_true(
                    cond,
                    name,
                    relax,
                    return_masked,
                    call_forces_arg,
                    depth,
                );
            let forces =
                expression_must_force(cond, name, relax, return_masked, call_forces_arg, depth)
                    || (then_forces && else_forces);
            let branch = missing_test(cond, name);
            let then_no_early_escape = then_forces || then_falls;
            let else_no_early_escape = else_forces || else_falls;
            let falls_through = match branch {
                Some(MissingCond::AlwaysTrue) => then_no_early_escape,
                Some(MissingCond::AlwaysFalse) => else_no_early_escape,
                Some(MissingCond::MayTakeThen) | None => {
                    then_no_early_escape && else_no_early_escape
                }
            };
            let rebinds = match branch {
                Some(MissingCond::AlwaysTrue | MissingCond::MayTakeThen) => then_rebinds,
                Some(MissingCond::AlwaysFalse) => else_rebinds,
                None if relax && !may_read_formal(cond, name) => then_rebinds || else_rebinds,
                None => then_rebinds && else_rebinds,
            };
            (forces, falls_through, !forces && rebinds)
        }
        Stmt::For {
            name: binder,
            iter,
            body,
            ..
        } => {
            let forces =
                expression_must_force(iter, name, relax, return_masked, call_forces_arg, depth);
            // Under `relax`, a body that may bind the name before a later
            // read is like an `if` branch that may run, unless the iterable
            // mentions the name (`seq_along(x)` reads it first).
            let rebinds = semantic_argument_name(binder) == semantic_argument_name(name)
                || (relax
                    && !may_read_formal(iter, name)
                    && loop_body_may_bind(body, name, return_masked, call_forces_arg, depth));
            (forces, true, !forces && rebinds)
        }
        // `while (FALSE)` never runs its body and always falls through.
        Stmt::While { cond, .. } => (
            expression_must_force(cond, name, relax, return_masked, call_forces_arg, depth),
            literal_truth(cond) == Some(false),
            false,
        ),
        Stmt::Return { value, .. } => (
            value.as_ref().is_some_and(|value| {
                expression_must_force(value, name, relax, return_masked, call_forces_arg, depth)
            }),
            false,
            false,
        ),
        Stmt::FunctionDef { .. } => (false, true, false),
    }
}

fn is_bare_return_call(expression: &Expr) -> bool {
    let Expr::Call { func, .. } = expression else {
        return false;
    };
    matches!(
        func.as_ref(),
        Expr::Ident { name, .. }
            if !crate::semantic_lists::has_double_colon(name)
                && semantic_argument_name(name) == "return"
    )
}

fn return_call_value(expression: &Expr, return_masked: bool) -> Option<Option<&Expr>> {
    let Expr::Call { func, args, .. } = expression else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    let is_base_return =
        strip_package(name, "base").is_some_and(|bare| semantic_argument_name(bare) == "return");
    let is_unmasked_return = !return_masked
        && !crate::semantic_lists::has_double_colon(name)
        && semantic_argument_name(name) == "return";
    if !is_base_return && !is_unmasked_return {
        return None;
    }
    Some(args.first().map(|argument| &argument.value))
}

/// Whether evaluating `condition` to `TRUE` must have forced `name`
/// (e.g. `(missing(x) && flag) && x` cannot take its `then` branch without
/// evaluating `x`).
fn condition_forces_if_true(
    condition: &Expr,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> bool {
    match condition {
        Expr::BinOp {
            op: BinOpKind::AndAnd | BinOpKind::And,
            lhs,
            rhs,
            ..
        } => {
            condition_forces_if_true(lhs, name, relax, return_masked, call_forces_arg, depth + 1)
                || condition_forces_if_true(
                    rhs,
                    name,
                    relax,
                    return_masked,
                    call_forces_arg,
                    depth + 1,
                )
        }
        _ => expression_must_force(
            condition,
            name,
            relax,
            return_masked,
            call_forces_arg,
            depth,
        ),
    }
}

pub(crate) fn expression_must_force_with_calls(
    expression: &Expr,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
) -> bool {
    ry_core::stack::grow(|| {
        expression_must_force(expression, name, relax, return_masked, call_forces_arg, 1)
    })
}

fn expression_must_force(
    expression: &Expr,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> bool {
    match expression {
        Expr::Ident {
            name: identifier, ..
        } => identifier == name,
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Function { .. }
        | Expr::Missing(_)
        | Expr::Unknown(_) => false,
        _ => ry_core::stack::grow_depth(depth, || {
            expression_must_force_inner(
                expression,
                name,
                relax,
                return_masked,
                call_forces_arg,
                depth + 1,
            )
        }),
    }
}

fn expression_must_force_inner(
    expression: &Expr,
    name: &str,
    relax: bool,
    return_masked: bool,
    call_forces_arg: &dyn Fn(&Expr, &[Arg], &str) -> bool,
    depth: usize,
) -> bool {
    match expression {
        Expr::Ident {
            name: identifier, ..
        } => identifier == name,
        // The inner target of `a <- b <- v` is written, not read: R
        // evaluates only `v` before binding `b`. A replacement target
        // (`names(x) <- v`) does read `x`, so it falls through below.
        Expr::BinOp {
            op: BinOpKind::Assign | BinOpKind::SuperAssign,
            lhs,
            rhs,
            ..
        } if binding_name(lhs).is_some() => {
            expression_must_force(rhs, name, relax, return_masked, call_forces_arg, depth)
        }
        Expr::BinOp { op, lhs, rhs, .. } => {
            let rhs_always_runs = match op {
                BinOpKind::AndAnd => missing_test(lhs, name) == Some(MissingCond::AlwaysTrue),
                BinOpKind::OrOr => missing_test(lhs, name) == Some(MissingCond::AlwaysFalse),
                _ => true,
            };
            expression_must_force(lhs, name, relax, return_masked, call_forces_arg, depth)
                || (rhs_always_runs
                    && expression_must_force(
                        rhs,
                        name,
                        relax,
                        return_masked,
                        call_forces_arg,
                        depth,
                    ))
        }
        Expr::UnaryOp { expr, .. } => {
            expression_must_force(expr, name, relax, return_masked, call_forces_arg, depth)
        }
        // `x$tt` and `x@tt` name a member; `tt` is never evaluated.
        Expr::Index {
            base,
            kind: IndexKind::Dollar | IndexKind::Slot,
            ..
        } => expression_must_force(base, name, relax, return_masked, call_forces_arg, depth),
        // A missing formal passed bare to `[` is the empty subscript
        // (`x[i, j]` with `i` missing selects every row); `[[` has no
        // empty subscript and errors instead.
        Expr::Index {
            base, args, kind, ..
        } => {
            expression_must_force(base, name, relax, return_masked, call_forces_arg, depth)
                || args.iter().any(|argument| {
                    !(*kind == IndexKind::Single && matches!(argument.value, Expr::Ident { .. }))
                        && expression_must_force(
                            &argument.value,
                            name,
                            relax,
                            return_masked,
                            call_forces_arg,
                            depth,
                        )
                })
        }
        Expr::Call { func, args, .. } => {
            expression_must_force(func, name, relax, return_masked, call_forces_arg, depth)
                || call_forces_arg(func, args, name)
        }
        Expr::Block { body, .. } => {
            block_force_flow_depth(body, name, relax, return_masked, call_forces_arg, depth).0
        }
        Expr::If {
            cond, then, else_, ..
        } => {
            expression_must_force(cond, name, relax, return_masked, call_forces_arg, depth)
                || (expression_must_force(then, name, relax, return_masked, call_forces_arg, depth)
                    && else_.as_ref().is_some_and(|else_| {
                        expression_must_force(
                            else_,
                            name,
                            relax,
                            return_masked,
                            call_forces_arg,
                            depth,
                        )
                    }))
        }
        Expr::Function { .. }
        | Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Unknown(_)
        | Expr::Missing(_) => false,
    }
}
