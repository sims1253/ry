//! S3 and S4 method registrations a file makes.

use super::*;

/// Names a top-level `evalqOnLoad()` block registers with
/// `registerS3method(generic, class, name)` or
/// `.S3method(generic, class, name)` (#348). R runs the block in the
/// namespace after sourcing every file, so `name` then has its final
/// global binding. Only calls the block always runs count: directly, in
/// braces, or in a `for` over nonempty string literals without `break` or
/// `next`. Calls under `if`, `local()`, `quote()`, or a function body, and
/// plain top-level calls, which may run before the definition, prove
/// nothing.
pub(super) fn s3_registrations(stmts: &[Stmt], names: &mut FxSet<String>) {
    for stmt in stmts {
        if let Stmt::Expr(Expr::Call { func, args, .. }) = stmt
            && matches!(func.as_ref(), Expr::Ident { name, .. } if name == "evalqOnLoad")
            // A `where` argument evaluates the block in another environment.
            && let [block] = args.as_slice()
            && block.name.is_none()
        {
            expr_s3_registrations(&block.value, names);
        }
    }
}

fn block_s3_registrations(stmts: &[Stmt], names: &mut FxSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Expr(expr) => expr_s3_registrations(expr, names),
            Stmt::For {
                name, iter, body, ..
            } if nonempty_strings(iter) && !exits_loop_early(body) => {
                let mut registered = FxSet::default();
                block_s3_registrations(body, &mut registered);
                // Inside the loop, its variable names a string.
                registered.remove(semantic_argument_name(name));
                names.extend(registered);
            }
            _ => {}
        }
    }
}

fn expr_s3_registrations(expr: &Expr, names: &mut FxSet<String>) {
    match expr {
        Expr::Block { body, .. } => block_s3_registrations(body, names),
        Expr::Call { func, args, .. }
            if matches!(
                func.as_ref(),
                Expr::Ident { name, .. } if name == "registerS3method" || name == ".S3method"
            ) =>
        {
            if let [generic, class, method, ..] = args.as_slice()
                && [generic, class, method]
                    .iter()
                    .all(|arg| arg.name.is_none())
                && let Expr::Ident { name, .. } = &method.value
                && let Some(name) = identifier_name(name)
            {
                names.insert(name.to_string());
            }
        }
        _ => {}
    }
}

/// Whether a loop body contains `break` or `next` anywhere.
fn exits_loop_early(body: &[Stmt]) -> bool {
    walk_stmts(body, Walk::ALL, |node, _| match node {
        AstNode::Expr(Expr::Ident { name, .. }) if name == "break" || name == "next" => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}

/// `"a"` or `c("a", ...)`: a `for` over it runs its body at least once.
fn nonempty_strings(expr: &Expr) -> bool {
    match expr {
        Expr::String(..) => true,
        Expr::Call { func, args, .. } => {
            matches!(func.as_ref(), Expr::Ident { name, .. } if name == "c")
                && !args.is_empty()
                && args.iter().all(|arg| string_literal(&arg.value).is_some())
        }
        _ => false,
    }
}

/// Whether `s` binds a name S4 registration collection reads by spelling
/// (`signature <- function(...) ...`), so a registering call may not reach
/// the methods function it is read as. A formal or a plain local of a
/// function lives in that function's frame, so it masks only registrations
/// the function itself makes (#780); `<<-` and `assign()` may reach any
/// frame, and so may any binding in a function that may install bindings
/// elsewhere (`evalq(c <- f, globalenv())`).
pub(super) fn masks_s4_registration(s: &Stmt) -> bool {
    walk_stmt(s, Walk::ALL, |node, _| match node {
        AstNode::Expr(function @ Expr::Function { .. })
            if !registers_s4(function) && !contains(function, node_installs_bindings) =>
        {
            if contains(function, |inner| binds_s4_helper(inner, false)) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(Descend::Skip)
            }
        }
        node if binds_s4_helper(node, true) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(Descend::Into),
    })
    .is_break()
}

/// Whether `function` makes an S4 registration call anywhere inside it, or
/// is a generic body whose `standardGeneric()` call a formal may mask.
/// `bare_name` also admits a qualified `methods::setMethod(...)`.
fn registers_s4(function: &Expr) -> bool {
    contains(function, |node| {
        matches!(node, AstNode::Expr(Expr::Call { func, .. })
            if matches!(func.as_ref(), Expr::Ident { name, .. }
                if matches!(bare_name(name), "setMethod" | "setGeneric" | "standardGeneric")))
    })
}

/// Whether any node of `expr` satisfies `found`.
fn contains(expr: &Expr, found: impl Fn(AstNode<'_>) -> bool) -> bool {
    walk_expr(expr, Walk::ALL, |node, _| {
        if found(node) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Descend::Into)
        }
    })
    .is_break()
}

/// Whether `node` binds a name S4 registration reads by spelling. With
/// `frame_local` false, only writes that may leave the current frame count.
fn binds_s4_helper(node: AstNode<'_>, frame_local: bool) -> bool {
    let masks = |name: &str| {
        matches!(
            semantic_argument_name(name),
            "setMethod" | "setGeneric" | "signature" | "standardGeneric" | "c"
        )
    };
    fn root(target: &Expr) -> Option<&str> {
        match target {
            Expr::String(name, _) => Some(name),
            _ => crate::infer::vacuous::assignment_root_name(target),
        }
    }
    match node {
        AstNode::Expr(Expr::BinOp {
            op: BinOpKind::SuperAssign,
            lhs,
            ..
        }) => root(lhs).is_some_and(masks),
        AstNode::Expr(Expr::Call { func, args, .. }) => {
            matches!(func.as_ref(), Expr::Ident { name, .. }
                if matches!(bare_name(name), "assign" | "delayedAssign" | "makeActiveBinding"))
                && args
                    .first()
                    .and_then(|argument| string_literal(&argument.value))
                    .is_some_and(masks)
        }
        _ if !frame_local => false,
        AstNode::Stmt(Stmt::Assign { target, .. }) => root(target).is_some_and(masks),
        AstNode::Stmt(Stmt::For { name, .. }) => masks(name),
        AstNode::Expr(Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            ..
        }) => root(lhs).is_some_and(masks),
        AstNode::Expr(Expr::Function { params, .. }) => {
            params.iter().any(|param| masks(&param.name))
        }
        _ => false,
    }
}

/// A `setMethod` signature: a class string, or `signature()` of class
/// strings, all positional or all named by formal.
pub(super) fn s4_signature_entries(expr: &Expr) -> Option<Vec<(Option<String>, String)>> {
    match expr {
        Expr::String(class, _) => Some(vec![(None, class.clone())]),
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name, .. } if bare_name(name) == "signature") => {
            args.iter()
                .map(|argument| {
                    let class = string_literal(&argument.value)?;
                    let formal = argument.name.as_deref().map(semantic_argument_name);
                    Some((formal.map(str::to_string), class.to_string()))
                })
                .collect()
        }
        _ => None,
    }
}

/// A `setGeneric` definition that only forwards to its methods, with its
/// formals and declared dispatch signature. A body that computes anything
/// else is not the selected method's result.
pub(super) fn literal_generic(generic: &str, def: &Expr, signature: Option<&Expr>) -> GenericDecl {
    let Expr::Function { params, body, .. } = def else {
        return GenericDecl::Opaque;
    };
    let forwards = matches!(
        body.as_slice(),
        [Stmt::Expr(Expr::Call { func, args, .. })]
            if matches!(func.as_ref(), Expr::Ident { name, .. }
                if name == "standardGeneric" || name == "methods::standardGeneric")
                && matches!(args.as_slice(), [only] if only.name.is_none()
                    && string_literal(&only.value) == Some(generic))
    );
    let formals: Vec<String> = params.iter().map(|param| param.name.clone()).collect();
    let signature = match signature {
        None => formals.iter().filter(|f| *f != "...").cloned().collect(),
        Some(Expr::String(only, _)) => vec![only.clone()],
        Some(Expr::Call { func, args, .. }) if is_c_call_head(func) => {
            match args
                .iter()
                .map(|argument| string_literal(&argument.value).map(str::to_string))
                .collect::<Option<Vec<_>>>()
            {
                Some(entries) => entries,
                None => return GenericDecl::Opaque,
            }
        }
        Some(_) => return GenericDecl::Opaque,
    };
    if !forwards
        || signature
            .iter()
            .any(|entry| entry == "..." || !formals.contains(entry))
    {
        return GenericDecl::Opaque;
    }
    GenericDecl::Literal { formals, signature }
}
