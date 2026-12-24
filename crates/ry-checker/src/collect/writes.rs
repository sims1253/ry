//! Which bindings a function, expression, or `on.exit` block may write.

use super::*;

/// Bindings some code may replace. `opaque` marks a write no name
/// summarizes: a computed target, an escaped identifier (equating it with
/// another spelling needs R's decoder), or code with unknown effects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WriteSet {
    pub(crate) names: FxSet<String>,
    pub(crate) opaque: bool,
    /// Cached bitmask of base list-apply / namespace bindings (`REBIND_*`)
    /// present in `names`, so rebind queries stay O(1) instead of scanning
    /// every name in `names`.
    rebind_mask: u8,
}

impl WriteSet {
    pub(crate) fn may_write(&self, name: &str) -> bool {
        self.opaque || self.names.contains(name)
    }

    #[inline]
    pub(crate) fn rebind_mask(&self) -> u8 {
        if self.opaque {
            crate::scope::REBIND_OPAQUE
        } else {
            self.rebind_mask
        }
    }

    pub(crate) fn insert_owned(&mut self, name: String) {
        self.rebind_mask |= crate::scope::base_apply_rebind_bit(&name);
        self.names.insert(name);
    }

    pub(super) fn insert_name(&mut self, name: Option<&str>) {
        match name {
            Some(name) => {
                self.rebind_mask |= crate::scope::base_apply_rebind_bit(name);
                self.names.insert(name.to_string());
            }
            None => self.opaque = true,
        }
    }

    pub(crate) fn extend(&mut self, other: WriteSet) {
        self.rebind_mask |= other.rebind_mask;
        self.names.extend(other.names);
        self.opaque |= other.opaque;
    }
}

/// The R name a plain binding target writes; `None` when it is escaped.
fn target_name(target: &Expr) -> Option<&str> {
    match target {
        Expr::Ident { name, .. } => identifier_name(name),
        Expr::String(name, _) => Some(name),
        _ => None,
    }
}

pub(super) fn identifier_name(name: &str) -> Option<&str> {
    (!name.contains('\\')).then(|| semantic_argument_name(name))
}

/// The binding `node` makes in the frame it runs in, with the assigned
/// value. Statement `<<-` is an assignment whose value repeats the
/// operation; only that inner operation writes, and it writes outward.
/// `a <- b <- value` assigns `value` to `a` as well as to `b`.
pub(super) fn frame_binding(node: AstNode<'_>) -> Option<(Option<&str>, Option<&Expr>)> {
    fn chain_value(mut value: &Expr) -> &Expr {
        while let Expr::BinOp {
            op: BinOpKind::Assign,
            rhs,
            ..
        } = value
        {
            value = rhs;
        }
        value
    }
    match node {
        AstNode::Stmt(Stmt::Assign {
            target,
            value,
            span,
        }) if binding_name(target).is_some()
            && !matches!(value, Expr::BinOp { op: BinOpKind::SuperAssign, span: operation, .. } if operation == span) =>
        {
            Some((target_name(target), Some(chain_value(value))))
        }
        AstNode::Expr(Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            rhs,
            ..
        }) if binding_name(lhs).is_some() => Some((target_name(lhs), Some(chain_value(rhs)))),
        AstNode::Stmt(Stmt::For { name, .. }) => Some((identifier_name(name), None)),
        _ => None,
    }
}

/// The plain assignments a top-level `on_load(expr)` makes in the package
/// namespace (#691). rlang's `on_load()`, and the package-local copies of
/// it, store `expr` for `.onLoad()` to evaluate there, so these bindings
/// become package bindings. Only an assignment that is the hook expression
/// itself, a statement of its braced block, or made by both arms of an
/// `if`/`else` statement there counts; `<<-`, `assign()`,
/// loop binders (as at top level), and anything nested deeper prove
/// nothing. `evalqOnLoad()` does not count: an installed package evaluates
/// its block in a child of the namespace. rlang's lazy `name %<~% expr`
/// binds `name` to a promise, so it comes with no value (`None`).
pub(super) fn load_hook_assignments(
    stmts: &[Stmt],
) -> impl Iterator<Item = (&Expr, Option<&Expr>)> {
    stmts
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::Expr(Expr::Call { func, args, .. })
                if matches!(
                    func.as_ref(),
                    Expr::Ident { name, .. } if name == "on_load" || name == "rlang::on_load"
                ) =>
            {
                // An `env` argument evaluates `expr` somewhere else.
                match args.as_slice() {
                    [hook] if matches!(hook.name.as_deref(), None | Some("expr")) => {
                        Some(&hook.value)
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .flat_map(|hook| match hook {
            Expr::Block { body, .. } => hook_block_bindings(body),
            Expr::BinOp {
                op: BinOpKind::Assign,
                lhs,
                rhs,
                ..
            } => vec![(lhs.as_ref(), Some(rhs.as_ref()))],
            _ => lazy_assignment_target(hook)
                .map(|target| (target, None))
                .into_iter()
                .collect(),
        })
}

/// The bindings the statements of an `on_load({...})` block make. An
/// `if`/`else` statement binds a name only when both arms bind it, and then
/// with no single value; an `if` without `else` binds nothing.
fn hook_block_bindings(body: &[Stmt]) -> Vec<(&Expr, Option<&Expr>)> {
    body.iter()
        .flat_map(|stmt| match stmt {
            // Statement `<<-` repeats itself as the value.
            Stmt::Assign {
                target,
                value,
                span,
            } if !matches!(
                value,
                Expr::BinOp { op: BinOpKind::SuperAssign, span: operation, .. }
                    if operation == span
            ) =>
            {
                vec![(target, Some(value))]
            }
            Stmt::Expr(expr) => lazy_assignment_target(expr)
                .map(|target| (target, None))
                .into_iter()
                .collect(),
            Stmt::If {
                then,
                else_: Some(else_),
                ..
            } => {
                let otherwise = hook_block_bindings(else_);
                hook_block_bindings(then)
                    .into_iter()
                    .filter(|(target, _)| {
                        otherwise
                            .iter()
                            .any(|(other, _)| binding_name(other) == binding_name(target))
                    })
                    .map(|(target, _)| (target, None))
                    .collect()
            }
            _ => Vec::new(),
        })
        .collect()
}

/// The `name` in rlang's `name %<~% expr` (or `` rlang::`%<~%`(name, expr) ``).
fn lazy_assignment_target(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::Call { func, args, .. }
            if matches!(
                func.as_ref(),
                Expr::Ident { name, .. } if name == "%<~%" || name == "rlang::%<~%"
            ) =>
        {
            match args.as_slice() {
                [target, _] if target.name.is_none() => Some(&target.value),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Writes `node` can make outside the frame it runs in: a `<<-`, a
/// recognized binding installer, or a nested function's defaults (forcing
/// one runs it in that function's frame, where it may itself write outward).
pub(crate) fn note_outward_write(node: AstNode<'_>, writes: &mut WriteSet) {
    match node {
        AstNode::Expr(Expr::BinOp {
            op: BinOpKind::SuperAssign,
            lhs,
            ..
        }) if binding_name(lhs).is_some() => writes.insert_name(target_name(lhs)),
        AstNode::Expr(Expr::Call { func, args, .. }) => {
            collect_callable_binding_write(func, args, writes);
        }
        AstNode::Stmt(Stmt::FunctionDef { params, .. })
        | AstNode::Expr(Expr::Function { params, .. }) => {
            for default in params.iter().filter_map(|param| param.default.as_ref()) {
                let _ = walk_expr(
                    default,
                    CAPTURE_WALK,
                    |node, _| -> ControlFlow<(), Descend> {
                        note_outward_write(node, writes);
                        ControlFlow::Continue(Descend::Into)
                    },
                );
            }
        }
        _ => {}
    }
}

/// Code that runs in the walked frame: nested function bodies run in their
/// own frame and `$`/`@` field names are never evaluated.
pub(super) const FRAME_WALK: Walk = Walk {
    fn_bodies: false,
    dollar_args: false,
    ..Walk::ALL
};

/// Everything a closure may later run, including nested function bodies.
pub(super) const CAPTURE_WALK: Walk = Walk {
    dollar_args: false,
    ..Walk::ALL
};

fn collect_quoted_global_writes(expr: &Expr, writes: &mut WriteSet) {
    let _ = walk_expr(expr, FRAME_WALK, |node, _| -> ControlFlow<(), Descend> {
        match node {
            AstNode::Stmt(Stmt::Assign { target, .. }) => {
                if binding_name(target).is_some() {
                    writes.insert_name(target_name(target));
                }
            }
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                ..
            }) if binding_name(lhs).is_some() => {
                writes.insert_name(target_name(lhs));
            }
            _ => {}
        }
        ControlFlow::Continue(Descend::Into)
    });
}

fn collect_rm_list(expr: &Expr, writes: &mut WriteSet) {
    match expr {
        Expr::String(name, _) => {
            writes.insert_owned(name.clone());
        }
        // Bare `c` can be masked and return a different name; only the
        // namespace-qualified constructor justifies inspecting its literals.
        Expr::Call { func, args, .. } if is_base_qualified_call(func, "c") => {
            for argument in args {
                collect_rm_list(&argument.value, writes);
            }
        }
        _ => writes.opaque = true,
    }
}

fn collect_rm_targets(args: &[Arg], writes: &mut WriteSet) {
    for argument in args {
        match argument.name.as_deref() {
            Some("list") => collect_rm_list(&argument.value, writes),
            Some("pos" | "envir" | "inherits") => {}
            _ => writes.insert_name(target_name(&argument.value)),
        }
    }
}

/// Whether `func` names `base::bare` explicitly; a bare spelling can be
/// masked.
fn is_base_qualified_call(func: &Expr, bare: &str) -> bool {
    matches!(func, Expr::Ident { name, .. } if strip_package(semantic_argument_name(name), "base") == Some(bare))
}

/// The names `Rcpp::loadModule(module, what)` assigns in the package
/// namespace (#704): each module object `what` names, under its `names()`
/// entry where one is given. `what = TRUE` binds every object the C++
/// module declares, which `modules` lists when the package's `src/` holds
/// a readable `RCPP_MODULE` of that literal name. `None` when ry cannot list
/// them: an unread module, or a computed `what` that may name any of its
/// objects. An `env` other than the default
/// `topenv(parent.frame())`, `topenv()` or `asNamespace(pkg)` binds nothing
/// in the namespace;
/// so does `environment()` inside a function, where it is the call's frame.
pub(super) fn rcpp_module_bindings(
    args: &[Arg],
    top_level: bool,
    modules: &BTreeMap<String, BTreeSet<String>>,
) -> Option<Vec<String>> {
    // A bare or `base::` call head named one of `names`.
    fn base_head(func: &Expr, names: &[&str]) -> bool {
        matches!(func, Expr::Ident { name, .. }
            if names.contains(&strip_package(name, "base").unwrap_or(name)))
    }
    fn no_arg_call(expr: &Expr, names: &[&str]) -> bool {
        matches!(expr, Expr::Call { func, args, .. } if args.is_empty() && base_head(func, names))
    }
    let matched = match_arguments(&["module", "what", "loadNow", "env"], args);
    let namespace_env = matched.arg_for_param(3).is_none_or(|index| {
        let env = &args[index].value;
        no_arg_call(env, &["topenv"])
            || (top_level && no_arg_call(env, &["environment"]))
            || matches!(env, Expr::Call { func, args, .. }
                if base_head(func, &["topenv"])
                    && matches!(args.as_slice(), [frame] if frame.name.is_none()
                        && no_arg_call(&frame.value, &["parent.frame", "environment"])))
            // `.onLoad(libname, pkgname)` spells it `asNamespace(pkgname)`.
            || matches!(env, Expr::Call { func, args, .. }
                if base_head(func, &["asNamespace", "getNamespace"]) && args.len() == 1)
    });
    let Some(what) = matched
        .arg_for_param(1)
        .filter(|_| namespace_env)
        .map(|index| &args[index])
    else {
        return Some(Vec::new());
    };
    match &what.value {
        Expr::String(name, _) => Some(vec![name.clone()]),
        Expr::Call { func, args, .. } if is_c_call_head(func) => args
            .iter()
            .map(|element| match (&element.name, &element.value) {
                (Some(alias), Expr::String(..)) => Some(alias.clone()),
                (None, Expr::String(name, _)) => Some(name.clone()),
                _ => None,
            })
            .collect(),
        // Like an omitted `what`, `NULL` binds nothing.
        Expr::Null(_) => Some(Vec::new()),
        Expr::Logical(true, _) => matched
            .arg_for_param(0)
            .and_then(|index| modules.get(string_literal(&args[index].value)?))
            .map(|names| names.iter().cloned().collect()),
        _ => None,
    }
}

/// The argument named `formal`, else the first positional one.
pub(super) fn named_or_first_positional<'a>(args: &'a [Arg], formal: &str) -> Option<&'a Arg> {
    args.iter()
        .find(|argument| argument.name.as_deref() == Some(formal))
        .or_else(|| args.iter().find(|argument| argument.name.is_none()))
}

pub(crate) fn collect_callable_binding_write(func: &Expr, args: &[Arg], writes: &mut WriteSet) {
    let Expr::Ident { name, .. } = func else {
        return;
    };
    let mut target = |formal: &str| {
        writes.insert_name(
            named_or_first_positional(args, formal)
                .and_then(|argument| string_literal(&argument.value)),
        )
    };
    let name = semantic_argument_name(name);
    match strip_package(name, "base").unwrap_or(name) {
        // `pos`, an environment alias, and omitted `envir` can all reach a
        // captured frame. Even a `new.env()` spelling is not proof of
        // freshness when that name can be masked. A delayed promise
        // replaces the binding before its value is forced, and its
        // assign.env can identify a captured/global frame.
        "assign" | "delayedAssign" => target("x"),
        "makeActiveBinding" => target("sym"),
        "rm" | "remove" => collect_rm_targets(args, writes),
        "eval" | "eval.parent" | "eval_bare" | "rlang::eval_bare" => {
            // Bare `quote` can be masked to return an unrelated mutating
            // expression, so only a base-qualified quote is inspected.
            if let Some(Expr::Call {
                func,
                args: quote_args,
                ..
            }) = named_or_first_positional(args, "expr").map(|argument| &argument.value)
                && is_base_qualified_call(func, "quote")
                && let Some(quoted) = quote_args.first()
            {
                collect_quoted_global_writes(&quoted.value, writes);
            } else {
                writes.opaque = true;
            }
        }
        "evalq" => match named_or_first_positional(args, "expr") {
            Some(expression) => collect_quoted_global_writes(&expression.value, writes),
            None => writes.opaque = true,
        },
        // Code these run may target a captured frame (an explicit `envir`,
        // or an environment as data); its plain writes are recorded by name.
        // `local(expr)` alone evaluates in a fresh environment.
        "local" if args.len() < 2 => {}
        "local" | "with" | "within" | "with_env" | "rlang::with_env" => {
            for argument in args {
                collect_quoted_global_writes(&argument.value, writes);
            }
        }
        // A runtime-chosen function, object list, or file may write any name.
        "do.call" | "list2env" | "load" | "source" | "sys.source" => writes.opaque = true,
        _ => match strip_package(name, "methods").unwrap_or(name) {
            // Installing a generic can replace an ordinary binding in the
            // current/global environment. The method table can also change
            // an existing callable's behavior without an R assignment.
            "setGeneric" => target("name"),
            "setMethod" => target("f"),
            _ => {}
        },
    }
}

/// Bindings that running a function can replace outside its own frame:
/// its plain `<<-` targets. Anything that may run other code makes the
/// effect unknown: a call, operator, or index (each may dispatch or force
/// an active binding), a read of anything but a formal, or a complex
/// assignment target. Defaults are included because forcing one runs it.
pub(crate) fn function_outward_writes(params: &[Param], body: &[Stmt]) -> WriteSet {
    let formals: FxSet<&str> = params
        .iter()
        .map(|param| semantic_argument_name(&param.name))
        .collect();
    let mut writes = WriteSet::default();
    let policy = Walk {
        assign_targets: false,
        assign_operands: false,
        ..FRAME_WALK
    };
    let mut visit = |node: AstNode<'_>, _| -> ControlFlow<(), Descend> {
        let opaque = match node {
            AstNode::Stmt(Stmt::Assign { target, .. }) => binding_name(target).is_none(),
            AstNode::Expr(Expr::BinOp {
                op: op @ (BinOpKind::Assign | BinOpKind::SuperAssign),
                lhs,
                ..
            }) => {
                if *op == BinOpKind::SuperAssign && binding_name(lhs).is_some() {
                    writes.insert_name(target_name(lhs));
                }
                binding_name(lhs).is_none()
            }
            AstNode::Expr(Expr::Ident { name, .. }) => {
                !formals.contains(semantic_argument_name(name))
            }
            AstNode::Expr(
                Expr::Call { .. }
                | Expr::BinOp { .. }
                | Expr::UnaryOp { .. }
                | Expr::Index { .. }
                | Expr::Unknown(_),
            ) => true,
            _ => false,
        };
        if opaque {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Descend::Into)
        }
    };
    let unsummarized = params
        .iter()
        .filter_map(|param| param.default.as_ref())
        .any(|default| walk_expr(default, policy, &mut visit).is_break())
        || walk_stmts(body, policy, &mut visit).is_break();
    // An undecodable `<<-` target already marked the set opaque.
    writes.opaque |= unsummarized;
    writes
}

/// Whether `name` (bare or `base::`) is a binding installer.
fn installs_bindings(name: &str) -> bool {
    let name = semantic_argument_name(name);
    BINDING_INSTALLERS.contains(&strip_package(name, "base").unwrap_or(name))
}

/// Whether `node` may replace a binding in any frame, including the global
/// one call contracts rely on: a binding installer, called, passed, or named
/// to `do.call`, or `assign`/`delayedAssign`/`makeActiveBinding`/`rm` with a
/// computed name.
pub(crate) fn node_installs_bindings(node: AstNode<'_>) -> bool {
    match node {
        AstNode::Expr(Expr::Ident { name, .. }) => installs_bindings(name),
        AstNode::Expr(Expr::Call { func, args, .. }) => {
            let mut writes = WriteSet::default();
            collect_callable_binding_write(func, args, &mut writes);
            writes.opaque
                || matches!(func.as_ref(), Expr::Ident { name, .. } if bare_name(name) == "do.call")
                    && args.first().is_some_and(|first| {
                        matches!(&first.value, Expr::String(name, _) if installs_bindings(name))
                    })
        }
        _ => false,
    }
}

/// Whether a call to `name` may bind anything in the frame it runs in: an
/// installer, or any frame-reflective function.
fn reflects_frame(name: &str) -> bool {
    let name = semantic_argument_name(name);
    installs_bindings(name)
        || FRAME_REFLECTION.contains(&strip_package(name, "base").unwrap_or(name))
}

/// Names the frame of `function(params) body` may bind while it runs:
/// assignments and recognized installers in its body and defaults. Any
/// frame-reflective call (`list2env(..., envir = environment())`,
/// `source(local = TRUE)`) or `load` (which binds into its caller's frame
/// by default) may bind anything.
pub(crate) fn frame_writes(params: &[Param], body: &[Stmt]) -> WriteSet {
    let mut writes = WriteSet::default();
    let mut visit = |node: AstNode<'_>, _| -> ControlFlow<(), Descend> {
        if let Some((name, _)) = frame_binding(node) {
            writes.insert_name(name);
        }
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node {
            collect_callable_binding_write(func, args, &mut writes);
            if let Expr::Ident { name, .. } = func.as_ref() {
                writes.opaque |= reflects_frame(name);
            }
        }
        ControlFlow::Continue(Descend::Into)
    };
    for default in params.iter().filter_map(|param| param.default.as_ref()) {
        let _ = walk_expr(default, FRAME_WALK, &mut visit);
    }
    let _ = walk_stmts(body, FRAME_WALK, &mut visit);
    writes
}

/// Names the frame of `function(params) body` may bind out of the body's
/// statement flow: any binding a forced default makes, an installer
/// anywhere, and anything a frame-reflective call (`helper(environment())`)
/// may bind. Plain body assignments are left out; the walk tracks those in
/// order. Installer and reflective calls count inside nested function
/// bodies too, since a local helper such as
/// `function() assign("v", f, envir = parent.frame())` writes this frame.
pub(crate) fn untracked_frame_writes(params: &[Param], body: &[Stmt]) -> WriteSet {
    let mut writes = default_local_writes(params);
    let mut visit = |node: AstNode<'_>, _| -> ControlFlow<(), Descend> {
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node {
            collect_callable_binding_write(func, args, &mut writes);
            if let Expr::Ident { name, .. } = func.as_ref() {
                writes.opaque |= reflects_frame(name);
            }
        }
        ControlFlow::Continue(Descend::Into)
    };
    for default in params.iter().filter_map(|param| param.default.as_ref()) {
        let _ = walk_expr(default, FRAME_WALK, &mut visit);
    }
    let nested = Walk {
        fn_bodies: true,
        ..FRAME_WALK
    };
    let _ = walk_stmts(body, nested, &mut visit);
    writes
}

/// Names that evaluating `expr` in the current frame visibly binds: plain
/// assignments and recognized installers outside nested function bodies.
/// An installer with a computed target only sets `opaque`.
pub(crate) fn expression_frame_writes(expr: &Expr) -> WriteSet {
    let mut writes = WriteSet::default();
    let _ = walk_expr(expr, FRAME_WALK, |node, _| -> ControlFlow<(), Descend> {
        if let Some((name, _)) = frame_binding(node) {
            writes.insert_name(name);
        }
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node {
            collect_callable_binding_write(func, args, &mut writes);
        }
        ControlFlow::Continue(Descend::Into)
    });
    writes
}

/// Names the `on.exit()` expressions in `body` visibly bind in its frame.
/// That code runs after the body's last statement.
pub(crate) fn on_exit_frame_writes(body: &[Stmt]) -> WriteSet {
    let mut writes = WriteSet::default();
    let _ = walk_stmts(body, FRAME_WALK, |node, _| -> ControlFlow<(), Descend> {
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node
            && let Expr::Ident { name, .. } = func.as_ref()
            && strip_package(semantic_argument_name(name), "base")
                .unwrap_or(semantic_argument_name(name))
                == "on.exit"
            && let Some(expression) = named_or_first_positional(args, "expr")
        {
            writes.extend(expression_frame_writes(&expression.value));
        }
        ControlFlow::Continue(Descend::Into)
    });
    writes
}

/// Names that forcing a default may bind in the function's own frame.
/// None is an unconditional effect at definition time.
pub(crate) fn default_local_writes(params: &[Param]) -> WriteSet {
    let mut writes = WriteSet::default();
    for default in params.iter().filter_map(|param| param.default.as_ref()) {
        let _ = walk_expr(default, FRAME_WALK, |node, _| -> ControlFlow<(), Descend> {
            if let Some((name, _)) = frame_binding(node) {
                writes.insert_name(name);
            }
            ControlFlow::Continue(Descend::Into)
        });
    }
    writes
}
