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
