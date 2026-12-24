use super::*;

/// The root identifier of an assignment target. `x[1] <- v` can coerce
/// the whole vector's mode, so an index target counts as a rebind of
/// its root.
pub(crate) fn assignment_root_name(target: &Expr) -> Option<&str> {
    match target {
        Expr::Index { base, .. } => assignment_root_name(base),
        Expr::Ident { name, .. } => Some(name),
        _ => None,
    }
}

/// Span covering a nonempty statement list; `None` for an empty one.
pub(super) fn stmt_list_span(stmts: &[Stmt]) -> Option<Span> {
    let start = stmt_span(stmts.first()?);
    let end = stmt_span(stmts.last()?);
    Some(Span {
        start: start.start,
        end: end.end,
        line: start.line,
        col: start.col,
    })
}

pub(crate) fn stmt_span(stmt: &Stmt) -> Span {
    match stmt {
        Stmt::Assign { span, .. }
        | Stmt::If { span, .. }
        | Stmt::For { span, .. }
        | Stmt::While { span, .. }
        | Stmt::FunctionDef { span, .. }
        | Stmt::Return { span, .. } => *span,
        Stmt::Expr(expression) => span_of(expression),
    }
}

/// Index, in one walk, the byte range of the statements that follow each
/// statement in its list (the accepted path of a rejecting guard), and
/// each function's formal names with the function's span (the shadow
/// set).
pub(crate) fn index_statement_continuations(
    stmts: &[Stmt],
    map: &mut std::collections::HashMap<Span, Span>,
    shadows: &mut Vec<(String, Span)>,
) {
    ry_core::stack::grow(|| index_statement_continuations_depth(stmts, map, shadows, 1))
}

fn index_statement_continuations_depth(
    stmts: &[Stmt],
    map: &mut std::collections::HashMap<Span, Span>,
    shadows: &mut Vec<(String, Span)>,
    depth: usize,
) {
    ry_core::stack::grow_depth(depth, || {
        index_statement_continuations_inner(stmts, map, shadows, depth + 1)
    })
}

fn index_statement_continuations_inner(
    stmts: &[Stmt],
    map: &mut std::collections::HashMap<Span, Span>,
    shadows: &mut Vec<(String, Span)>,
    depth: usize,
) {
    for (index, statement) in stmts.iter().enumerate() {
        if index + 1 < stmts.len() {
            let start = stmt_span(&stmts[index + 1]);
            let last = stmt_span(stmts.last().expect("index + 1 < len"));
            map.insert(
                stmt_span(statement),
                Span {
                    start: start.start,
                    end: last.end,
                    line: start.line,
                    col: start.col,
                },
            );
        }
        match statement {
            Stmt::Assign { value, .. } => index_expr_lists_depth(value, map, shadows, depth),
            Stmt::Expr(expression) => index_expr_lists_depth(expression, map, shadows, depth),
            Stmt::If { then, else_, .. } => {
                index_statement_continuations_depth(then, map, shadows, depth);
                if let Some(else_) = else_ {
                    index_statement_continuations_depth(else_, map, shadows, depth);
                }
            }
            Stmt::For { body, .. } | Stmt::While { body, .. } => {
                index_statement_continuations_depth(body, map, shadows, depth);
            }
            Stmt::FunctionDef { params, body, span } => {
                index_formals(params, *span, shadows);
                index_statement_continuations_depth(body, map, shadows, depth);
            }
            Stmt::Return { .. } => {}
        }
    }
}

/// Record each formal's name against the function's whole span. `...`
/// binds no name a call site could resolve to.
fn index_formals(params: &[Param], span: Span, shadows: &mut Vec<(String, Span)>) {
    for param in params {
        if param.name != "..." {
            shadows.push((param.name.clone(), span));
        }
    }
}

/// Statement lists nested inside expressions. Each function body gets
/// its own continuation ranges, so a guard at the end of one function
/// cannot reach the next definition.
fn index_expr_lists_depth(
    expr: &Expr,
    map: &mut std::collections::HashMap<Span, Span>,
    shadows: &mut Vec<(String, Span)>,
    depth: usize,
) {
    match expr {
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Ident { .. }
        | Expr::Unknown(_)
        | Expr::Missing(_) => {}
        _ => ry_core::stack::grow_depth(depth, || {
            index_expr_lists_inner(expr, map, shadows, depth + 1)
        }),
    }
}

fn index_expr_lists_inner(
    expr: &Expr,
    map: &mut std::collections::HashMap<Span, Span>,
    shadows: &mut Vec<(String, Span)>,
    depth: usize,
) {
    match expr {
        Expr::Function {
            params, body, span, ..
        } => {
            index_formals(params, *span, shadows);
            index_statement_continuations_depth(body, map, shadows, depth);
        }
        Expr::Block { body, .. } => index_statement_continuations_depth(body, map, shadows, depth),
        Expr::Call { func, args, .. } => {
            index_expr_lists_depth(func, map, shadows, depth);
            for argument in args {
                index_expr_lists_depth(&argument.value, map, shadows, depth);
            }
        }
        Expr::BinOp { lhs, rhs, .. } => {
            index_expr_lists_depth(lhs, map, shadows, depth);
            index_expr_lists_depth(rhs, map, shadows, depth);
        }
        Expr::UnaryOp { expr, .. } => index_expr_lists_depth(expr, map, shadows, depth),
        Expr::Index { base, args, .. } => {
            index_expr_lists_depth(base, map, shadows, depth);
            for argument in args {
                index_expr_lists_depth(&argument.value, map, shadows, depth);
            }
        }
        Expr::If {
            cond, then, else_, ..
        } => {
            index_expr_lists_depth(cond, map, shadows, depth);
            index_expr_lists_depth(then, map, shadows, depth);
            if let Some(else_) = else_ {
                index_expr_lists_depth(else_, map, shadows, depth);
            }
        }
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Ident { .. }
        | Expr::Unknown(_)
        | Expr::Missing(_) => {}
    }
}
