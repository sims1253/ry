//! Whether a body must force a parameter before it returns.

use super::*;

/// Return whether evaluating a block must force `name`, whether control
/// always falls through it, and whether a missing argument may be rebound
/// in the frame before being forced. All answers come from the same
/// statement walk: force detection stops at the first forcing,
/// non-falling, or rebinding statement (later reads see the new value, not
/// the argument), while fall-through continues across the whole block.
/// `relax` lets an `if` whose condition never mentions `name` count as
/// rebinding when either branch may bind it; see [`tests_missing`]. It
/// holds only until a statement that may read `name`: such a read forces
/// the argument in R even where the force model cannot tell
/// (`n <- length(x)`), and a local may carry its value into a later
/// condition (`isnull <- is.null(x); if (isnull) x <- 1`).
pub(super) fn block_force_flow(statements: &[Stmt], name: &str, relax: bool) -> (bool, bool, bool) {
    let mut forces = false;
    let mut rebinds = false;
    let mut can_still_force = true;
    let mut falls_through = true;
    let relaxed = relax;
    let mut relax = relax;

    for statement in statements {
        let (statement_forces, statement_falls_through, statement_rebinds) =
            statement_force_flow(statement, name, relax);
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

/// Whether `body` tests `missing(name)` anywhere outside nested functions,
/// whose `missing()` asks about their own formals. A local can then carry
/// the answer into a condition that never mentions `name`
/// (`supplied <- !missing(x); if (supplied) x <- 1`), so a branch that binds
/// `name` under such a condition need not be able to run with it missing.
/// The scan is syntactic: `missing` called through an alias
/// (`m <- missing; m(x)`) is not seen.
pub(super) fn tests_missing(body: &[Stmt], name: &str) -> bool {
    let policy = Walk {
        fn_bodies: false,
        ..Walk::ALL
    };
    body.iter().any(|statement| {
        walk_stmt(statement, policy, |node, _| match node {
            AstNode::Expr(expression) if missing_test(expression, name) == Some(true) => {
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(Descend::Into),
        })
        .is_break()
    })
}

/// Whether evaluating an `if` condition or `for` iterable may read `name`:
/// an identifier or a string spelling it (`exists("x")`), outside member
/// names R never evaluates as variables: `$`/`@` fields (`opts$x`) and
/// string subscripts (`opts[["x"]]`). Strings elsewhere stay conservative,
/// so `if (mode == "x")` counts as a read.
fn may_read_formal(expression: &Expr, name: &str) -> bool {
    let name = semantic_argument_name(name);
    let policy = Walk {
        dollar_args: false,
        ..Walk::ALL
    };
    walk_expr(expression, policy, |node, _| match node {
        AstNode::Expr(
            Expr::Ident {
                name: mentioned, ..
            }
            | Expr::String(mentioned, _),
        ) if semantic_argument_name(mentioned) == name => ControlFlow::Break(()),
        AstNode::Expr(Expr::Index {
            base,
            kind: IndexKind::Single | IndexKind::Double,
            args,
            ..
        }) => {
            let reads = may_read_formal(base, name)
                || args.iter().any(|argument| {
                    !matches!(argument.value, Expr::String(..))
                        && may_read_formal(&argument.value, name)
                });
            if reads {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(Descend::Skip)
            }
        }
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}

/// Whether a loop body may bind `name` before reading it. Statements are
/// judged strictly in order: a read first (`y <- x + 1; x <- 1`) or a bind
/// guarded by a branch that may skip it on the first pass
/// (`if (i > 1) x <- 1`) leaves the name unbound. A statement that need not
/// fall through (`if (i == 1) next`, `while (cond) ...`) may end this pass
/// and let a later pass reach a bind after it. From there on, the first
/// statement that may read or may bind the name decides, so a read before
/// the bind (`y <- x + 1; x <- 1`) still leaves it unbound.
fn loop_body_may_bind(body: &[Stmt], name: &str) -> bool {
    for (index, statement) in body.iter().enumerate() {
        let (forces, falls_through, rebinds) = statement_force_flow(statement, name, false);
        if forces {
            return false;
        }
        if rebinds {
            return true;
        }
        if statement_may_read(statement, name) {
            return false;
        }
        if !falls_through {
            for statement in &body[index..] {
                let (forces, _, rebinds) = statement_force_flow(statement, name, false);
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
            return false;
        }
    }
    false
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
        argument.name.as_deref().is_some_and(|tag| {
            matches!(semantic_argument_name(tag), "pos" | "envir" | "assign.env")
        })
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

/// `Some(true)` for `missing(name)`, `Some(false)` for `!missing(name)`.
/// With `name` missing, a disjunction is TRUE once one disjunct is
/// (`missing(x) || is.null(x)`) and a conjunction is FALSE once one
/// conjunct is (`!missing(x) && ...`), provided nothing evaluated alongside
/// that test can touch the missing argument: `||`/`&&` skip their rhs, but
/// their lhs and both sides of `|`/`&` always run, and `is.null(x)` there
/// errors. Such an operand must itself be a missingness test or not
/// mention `name` (`missing(xlim) | missing(ylim)`).
fn missing_test(condition: &Expr, name: &str) -> Option<bool> {
    match condition {
        Expr::UnaryOp {
            op: UnaryOpKind::Not,
            expr,
            ..
        } => missing_test(expr, name).map(|missing| !missing),
        Expr::BinOp { op, lhs, rhs, .. } => {
            let decided = match op {
                BinOpKind::OrOr | BinOpKind::Or => true,
                BinOpKind::AndAnd | BinOpKind::And => false,
                _ => return None,
            };
            let short_circuits = matches!(op, BinOpKind::OrOr | BinOpKind::AndAnd);
            let (left, right) = (missing_test(lhs, name), missing_test(rhs, name));
            let safe = |test: Option<bool>, operand: &Expr| {
                test.is_some() || !expr_mentions(operand, name)
            };
            ((left == Some(decided) && (short_circuits || safe(right, rhs)))
                || (right == Some(decided) && safe(left, lhs)))
            .then_some(decided)
        }
        Expr::Call { func, args, .. } => {
            let [argument] = args.as_slice() else {
                return None;
            };
            (matches!(func.as_ref(), Expr::Ident { name: callee, .. } if bare_name(callee) == "missing")
                && matches!(&argument.value, Expr::Ident { name: probed, .. } if probed == name))
            .then_some(true)
        }
        _ => None,
    }
}

fn statement_force_flow(statement: &Stmt, name: &str, relax: bool) -> (bool, bool, bool) {
    ry_core::stack::grow(|| statement_force_flow_inner(statement, name, relax))
}

fn statement_force_flow_inner(statement: &Stmt, name: &str, relax: bool) -> (bool, bool, bool) {
    match statement {
        Stmt::Assign { value, .. } | Stmt::Expr(value) => {
            if let Some(returned) = return_call_value(value) {
                (
                    returned.is_some_and(|value| expression_must_force(value, name, relax)),
                    false,
                    false,
                )
            } else if is_dispatch_call(value) {
                (false, false, false)
            } else {
                let forces = expression_must_force(value, name, relax);
                (forces, true, !forces && statement_binds(statement, name))
            }
        }
        Stmt::If {
            cond, then, else_, ..
        } => {
            let (then_forces, then_falls, then_rebinds) = block_force_flow(then, name, relax);
            let (else_forces, else_falls, else_rebinds) = else_
                .as_ref()
                .map(|statements| block_force_flow(statements, name, relax))
                .unwrap_or((false, true, false));
            let forces = expression_must_force(cond, name, relax) || (then_forces && else_forces);
            // A missing argument takes the `missing(name)` branch; any
            // other branch only runs with a supplied argument. Under
            // `relax`, a condition that never mentions the name lets either
            // branch run, and one that binds it may give a later read a value
            // (`if (init) x <- 1; x + 1` with `x` missing and `init` TRUE), so
            // that read no longer proves the argument is required. A
            // condition that does mention it (`if (is.null(x)) x <- 0`) reads
            // the missing argument first.
            // A literal condition runs only its own branch.
            let rebinds = match missing_test(cond, name).or_else(|| literal_truth(cond)) {
                Some(true) => then_rebinds,
                Some(false) => else_rebinds,
                None if relax && !may_read_formal(cond, name) => then_rebinds || else_rebinds,
                None => then_rebinds && else_rebinds,
            };
            (forces, then_falls && else_falls, !forces && rebinds)
        }
        // A `for` loop always falls through for force-flow purposes: an
        // empty iterable never runs the body, so a name forced only
        // inside the body is not guaranteed on any path (and the code
        // after the loop is always reachable, even when the body
        // `return`s on its first iteration). Reporting the body's
        // fall-through as the loop's own could wrongly mark a parameter
        // required.
        Stmt::For {
            name: binder,
            iter,
            body,
            ..
        } => {
            let forces = expression_must_force(iter, name, relax);
            // Under `relax`, a body that may bind the name before a later
            // read is like an `if` branch that may run, unless the iterable
            // mentions the name (`seq_along(x)` reads it first).
            let rebinds = semantic_argument_name(binder) == semantic_argument_name(name)
                || (relax && !may_read_formal(iter, name) && loop_body_may_bind(body, name));
            (forces, true, !forces && rebinds)
        }
        // `while (FALSE)` never runs its body and always falls through.
        Stmt::While { cond, .. } => (
            expression_must_force(cond, name, relax),
            literal_truth(cond) == Some(false),
            false,
        ),
        Stmt::Return { value, .. } => (
            value
                .as_ref()
                .is_some_and(|value| expression_must_force(value, name, relax)),
            false,
            false,
        ),
        Stmt::FunctionDef { .. } => (false, true, false),
    }
}

fn return_call_value(expression: &Expr) -> Option<Option<&Expr>> {
    let Expr::Call { func, args, .. } = expression else {
        return None;
    };
    if !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "return") {
        return None;
    }
    Some(args.first().map(|argument| &argument.value))
}

fn expression_must_force(expression: &Expr, name: &str, relax: bool) -> bool {
    ry_core::stack::grow(|| expression_must_force_inner(expression, name, relax))
}

fn expression_must_force_inner(expression: &Expr, name: &str, relax: bool) -> bool {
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
        } if binding_name(lhs).is_some() => expression_must_force(rhs, name, relax),
        Expr::BinOp { op, lhs, rhs, .. } => {
            expression_must_force(lhs, name, relax)
                || (!matches!(op, BinOpKind::AndAnd | BinOpKind::OrOr)
                    && expression_must_force(rhs, name, relax))
        }
        Expr::UnaryOp { expr, .. } => expression_must_force(expr, name, relax),
        // `x$tt` and `x@tt` name a member; `tt` is never evaluated.
        Expr::Index {
            base,
            kind: IndexKind::Dollar | IndexKind::Slot,
            ..
        } => expression_must_force(base, name, relax),
        // A missing formal passed bare to `[` is the empty subscript
        // (`x[i, j]` with `i` missing selects every row); `[[` has no
        // empty subscript and errors instead.
        Expr::Index {
            base, args, kind, ..
        } => {
            expression_must_force(base, name, relax)
                || args.iter().any(|argument| {
                    !(*kind == IndexKind::Single && matches!(argument.value, Expr::Ident { .. }))
                        && expression_must_force(&argument.value, name, relax)
                })
        }
        Expr::Call { func, .. } => expression_must_force(func, name, relax),
        Expr::Block { body, .. } => block_force_flow(body, name, relax).0,
        Expr::If {
            cond, then, else_, ..
        } => {
            expression_must_force(cond, name, relax)
                || (expression_must_force(then, name, relax)
                    && else_
                        .as_ref()
                        .is_some_and(|else_| expression_must_force(else_, name, relax)))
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
