use super::*;

/// A constant argument RY111 can report: `TRUE`/`FALSE`, `NULL`, or a
/// single string. All are literals no binding can redefine.
#[derive(Clone, Copy)]
pub(super) enum PinnedConstant<'a> {
    Logical(bool),
    Null,
    String(&'a str),
}

/// RY111's dead-formal index: for every function the file defines, the
/// set of that function's own formals its body reads. Keyed by the
/// function's span and computed once per pass-3 run in the
/// `emit_diagnostics` prologue, the same shape RY110's
/// continuation/shadow indexes use. `EnclosingFormals::function_span`
/// pushes exactly these spans for named assignments
/// (`g <- function(...)`, `infer/mod.rs`'s assign arm) and statement
/// definitions; an expression-position literal's entry exists too, but
/// nothing inside such a literal emits today (its body is only inferred
/// in discarding mode), so the entry simply waits for the day it is
/// walked. A missing entry means no read was found: the dead-formal
/// gate treats that as dead, the firing direction.
///
/// The scan is a hand-rolled recursion rather than the shared
/// `ry_core` walker (like RY109's force analysis) because its rules
/// select individual children and carry scope: each identifier
/// attributes to the *innermost* frame whose formals contain the name,
/// so a nested closure redeclaring `na.rm` shadows the outer formal
/// for its subtree exactly like R's scoping, and a `for` loop's
/// variable does the same for its body subtree (the binding is a write
/// of the promise like any assignment target, while the iterated
/// expression evaluates before it and still reads); a plain-identifier
/// assignment target is a *write* of the promise, not a read of the
/// caller's value; and formal default expressions (`force = na.rm`)
/// evaluate in the function's own scope and count as reads of the
/// sibling formals they name.
pub(crate) fn index_formal_reads(stmts: &[Stmt], map: &mut FxMap<Span, FxSet<String>>) {
    let mut frames: Vec<ReadFrame> = Vec::new();
    ry_core::stack::grow(|| scan_stmts(stmts, &mut frames, map, 1));
}

/// One function on the scan stack: its span (the entry key), its own
/// formal names, and the reads attributed to it so far.
struct ReadFrame {
    span: Span,
    formals: FxSet<String>,
    reads: FxSet<String>,
    /// A `for` loop variable's shadow frame, not a function.
    loop_binding: bool,
}

/// Enter one function: push its frame, scan its defaults and body, and
/// record the entry. Nested functions encountered on the way push their
/// own frames, so the whole file is indexed in a single pass.
fn scan_function(
    params: &[Param],
    body: &[Stmt],
    span: Span,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    frames.push(ReadFrame {
        span,
        formals: params
            .iter()
            .filter(|parameter| parameter.name != "...")
            .map(|parameter| semantic_argument_name(&parameter.name).to_owned())
            .collect(),
        reads: FxSet::default(),
        loop_binding: false,
    });
    // Formal defaults evaluate in the function's own scope: a default
    // naming a sibling formal (`force = na.rm`) consumes the caller's
    // value and is a read.
    for parameter in params {
        if let Some(default) = &parameter.default {
            scan_expr(default, frames, map, depth);
        }
    }
    scan_stmts(body, frames, map, depth);
    let frame = frames.pop().expect("scan_function pushed a frame");
    map.insert(frame.span, frame.reads);
}

fn scan_stmts(
    stmts: &[Stmt],
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    for statement in stmts {
        scan_stmt(statement, frames, map, depth);
    }
}

fn scan_stmt(
    stmt: &Stmt,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    ry_core::stack::grow_depth(depth, || scan_stmt_inner(stmt, frames, map, depth + 1))
}

fn scan_stmt_inner(
    stmt: &Stmt,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    match stmt {
        Stmt::Assign { target, value, .. } => {
            scan_target(target, frames, map, depth);
            scan_expr(value, frames, map, depth);
        }
        Stmt::Expr(expression) => scan_expr(expression, frames, map, depth),
        Stmt::If {
            cond, then, else_, ..
        } => {
            scan_expr(cond, frames, map, depth);
            scan_stmts(then, frames, map, depth);
            if let Some(else_) = else_ {
                scan_stmts(else_, frames, map, depth);
            }
        }
        Stmt::For {
            name,
            iter,
            body,
            span,
            ..
        } => {
            // The iterated value is evaluated before the binding, so its
            // reads attribute normally (`for (p in p)` forces the
            // promise). The binding itself is a write of the promise,
            // like a plain assignment target, and the loop variable
            // shadows an identically-named formal for the body subtree
            // exactly like a closure redeclaring it: push a shadow frame
            // so innermost-owner attribution puts body reads of `name`
            // on the loop variable instead. The frame is popped without
            // an entry -- it is a binding, not a function.
            scan_expr(iter, frames, map, depth);
            if frames.is_empty() {
                scan_stmts(body, frames, map, depth);
            } else {
                frames.push(ReadFrame {
                    span: *span,
                    formals: [semantic_argument_name(name).to_owned()]
                        .into_iter()
                        .collect(),
                    reads: FxSet::default(),
                    loop_binding: true,
                });
                scan_stmts(body, frames, map, depth);
                frames.pop();
            }
        }
        Stmt::While { cond, body, .. } => {
            scan_expr(cond, frames, map, depth);
            scan_stmts(body, frames, map, depth);
        }
        Stmt::FunctionDef { params, body, span } => {
            scan_function(params, body, *span, frames, map, depth);
        }
        Stmt::Return { value, .. } => {
            if let Some(value) = value {
                scan_expr(value, frames, map, depth);
            }
        }
    }
}

/// An assignment target: a plain identifier root is a *write* of the
/// promise (the caller's value is replaced without being read), so it
/// is not a read. Complex targets keep their evaluated parts: `x[p] <- v`
/// reads `p`, and the root identifier of each index level stays a write.
fn scan_target(
    expr: &Expr,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    match expr {
        Expr::Ident { .. } => {}
        Expr::Index {
            base, kind, args, ..
        } => {
            scan_target(base, frames, map, depth);
            if !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                for argument in args {
                    scan_expr(&argument.value, frames, map, depth);
                }
            }
        }
        other => scan_expr(other, frames, map, depth),
    }
}

/// Whether this call reaches the current frame's own arguments. Only the
/// zero-argument `environment()` / `rlang::current_env()` / `rlang::current_call()`
/// refer to the current frame (`environment(f)` is another function's
/// environment), `rlang::call_match()` reflects the current call when `call` is
/// omitted / `NULL` / a current-call capture, and `mget()` / `get()` / `get0()`
/// read the current frame only when their environment argument is absent or is
/// the current frame itself.
fn reflects_own_arguments(func: &Expr, args: &[Arg]) -> bool {
    let Some(raw) = ident_name(func) else {
        return false;
    };
    let (pkg, member) = match crate::resolve::split_qualified(raw) {
        Some((pkg, member)) => (
            Some(semantic_argument_name(pkg)),
            semantic_argument_name(member),
        ),
        None => (None, semantic_argument_name(raw)),
    };
    if !crate::semantic_lists::ARGUMENT_REFLECTION.contains(&member) {
        return false;
    }
    if let Some(pkg) = pkg {
        let expected_pkg = match member {
            "call_match" | "current_call" | "current_env" => "rlang",
            "callNextMethod" | "callGeneric" => "methods",
            _ => "base",
        };
        if pkg != expected_pkg {
            return false;
        }
    }
    let current_frame = |expr: &Expr| {
        let Expr::Call { func, args, .. } = expr else {
            return false;
        };
        if !args.is_empty() {
            return false;
        }
        let Some(raw) = ident_name(func) else {
            return false;
        };
        match crate::resolve::split_qualified(raw) {
            None => matches!(semantic_argument_name(raw), "environment" | "current_env"),
            Some((pkg, member)) => {
                let pkg = semantic_argument_name(pkg);
                let member = semantic_argument_name(member);
                (pkg == "base" && member == "environment")
                    || (pkg == "rlang" && member == "current_env")
            }
        }
    };
    let is_current_sys_call = |call_args: &[Arg]| {
        let matched = match_arguments(&["which"], call_args);
        matched
            .arg_for_param(0)
            .map(|index| &call_args[index].value)
            .filter(|expr| !matches!(expr, Expr::Missing(_)))
            .is_none_or(|expr| match expr {
                Expr::Integer(v, _) => *v == 0,
                Expr::Double(v, _) => *v == 0.0,
                Expr::UnaryOp {
                    op: UnaryOpKind::Neg,
                    expr,
                    ..
                } if matches!(expr.as_ref(), Expr::Integer(v, _) if *v > 0)
                    || matches!(expr.as_ref(), Expr::Double(v, _) if *v > 0.0) =>
                {
                    false
                }
                // Computed selectors (e.g. `frame <- sys.nframe(); sys.call(frame)`)
                // may target the current frame; keep them conservatively reflected.
                _ => true,
            })
    };
    let current_call_expr = |expr: &Expr| {
        if matches!(expr, Expr::Null(_)) {
            return true;
        }
        let Expr::Call { func, args, .. } = expr else {
            return false;
        };
        let Some(raw) = ident_name(func) else {
            return false;
        };
        let (pkg, member) = match crate::resolve::split_qualified(raw) {
            Some((pkg, member)) => (
                Some(semantic_argument_name(pkg)),
                semantic_argument_name(member),
            ),
            None => (None, semantic_argument_name(raw)),
        };
        match member {
            "current_call" => args.is_empty() && pkg.is_none_or(|p| p == "rlang"),
            "sys.call" => is_current_sys_call(args) && pkg.is_none_or(|p| p == "base"),
            "match.call" => pkg.is_none_or(|p| p == "base"),
            _ => false,
        }
    };
    let current_frame_pos = |expr: &Expr| {
        current_frame(expr)
            || matches!(
                expr,
                Expr::UnaryOp {
                    op: UnaryOpKind::Neg,
                    expr: inner,
                    ..
                } if matches!(inner.as_ref(), Expr::Integer(1, _))
                    || matches!(inner.as_ref(), Expr::Double(v, _) if *v == 1.0)
            )
    };
    let present_arg = |matched: &ArgumentMatch, param: usize| {
        matched
            .arg_for_param(param)
            .map(|index| &args[index].value)
            .filter(|expr| !matches!(expr, Expr::Missing(_)))
    };
    match member {
        "environment" | "current_env" | "current_call" => args.is_empty(),
        "sys.call" => is_current_sys_call(args),
        "call_match" => {
            let matched = match_arguments(
                &["call", "fn", "...", "defaults", "dots_env", "dots_expand"],
                args,
            );
            present_arg(&matched, 0).is_none_or(current_call_expr)
        }
        "mget" => {
            let matched = match_arguments(
                &["x", "envir", "mode", "ifnotfound", "inherits", "pos"],
                args,
            );
            if let Some(envir) = present_arg(&matched, 1) {
                return current_frame(envir);
            }
            present_arg(&matched, 5).is_none_or(current_frame_pos)
        }
        "get0" => {
            let matched = match_arguments(&["x", "envir", "mode", "inherits", "ifnotfound"], args);
            present_arg(&matched, 1).is_none_or(current_frame)
        }
        "get" => {
            let matched = match_arguments(&["x", "pos", "envir", "mode", "inherits"], args);
            if let Some(envir) = present_arg(&matched, 2) {
                return current_frame(envir);
            }
            present_arg(&matched, 1).is_none_or(current_frame_pos)
        }
        _ => true,
    }
}

fn scan_expr(
    expr: &Expr,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    match expr {
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Unknown(_)
        | Expr::Missing(_) => {}
        Expr::Ident { name, .. } => {
            if !frames.is_empty() {
                let tag = semantic_argument_name(name);
                if let Some(frame) = frames
                    .iter_mut()
                    .rev()
                    .find(|frame| frame.formals.contains(tag))
                {
                    frame.reads.insert(tag.to_owned());
                }
            }
        }
        _ => ry_core::stack::grow_depth(depth, || scan_expr_inner(expr, frames, map, depth + 1)),
    }
}

fn scan_expr_inner(
    expr: &Expr,
    frames: &mut Vec<ReadFrame>,
    map: &mut FxMap<Span, FxSet<String>>,
    depth: usize,
) {
    match expr {
        Expr::Function {
            params, body, span, ..
        } => scan_function(params, body, *span, frames, map, depth),
        Expr::Block { body, .. } => scan_stmts(body, frames, map, depth),
        Expr::Call { func, args, .. } => {
            // An argument-reflection call (`match.call()`,
            // `environment()`, `mget()`, ...) can forward every argument
            // without naming it, as in `do.call(helper,
            // as.list(match.call())[-1L])`: all the function's formals
            // count as read.
            if !frames.is_empty()
                && reflects_own_arguments(func, args)
                && let Some(ReadFrame { formals, reads, .. }) =
                    frames.iter_mut().rev().find(|frame| !frame.loop_binding)
            {
                reads.extend(formals.iter().cloned());
            }
            scan_expr(func, frames, map, depth);
            // Argument tags are names, not identifier reads; the values
            // are (`missing(p)` arrives as an identifier argument).
            for argument in args {
                scan_expr(&argument.value, frames, map, depth);
            }
        }
        Expr::BinOp { lhs, rhs, .. } => {
            scan_expr(lhs, frames, map, depth);
            scan_expr(rhs, frames, map, depth);
        }
        Expr::UnaryOp { expr, .. } => scan_expr(expr, frames, map, depth),
        Expr::Index {
            base, kind, args, ..
        } => {
            scan_expr(base, frames, map, depth);
            // `$` and `@` select a literal field or slot name, never a
            // lexical read of a formal sharing that name (#1014).
            if !matches!(kind, IndexKind::Dollar | IndexKind::Slot) {
                for argument in args {
                    scan_expr(&argument.value, frames, map, depth);
                }
            }
        }
        Expr::If {
            cond, then, else_, ..
        } => {
            scan_expr(cond, frames, map, depth);
            scan_expr(then, frames, map, depth);
            if let Some(else_) = else_ {
                scan_expr(else_, frames, map, depth);
            }
        }
        Expr::Ident { .. }
        | Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Unknown(_)
        | Expr::Missing(_) => {}
    }
}
