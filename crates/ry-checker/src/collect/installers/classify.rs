use super::*;

/// Whether `expr` provably evaluates to a non-function value, which R's
/// function-mode lookup skips when resolving bare calls (`env()`, `quote()`).
pub(super) fn is_non_callable_expr<'a>(expr: &'a Expr, relied_helpers: &mut Vec<&'a str>) -> bool {
    match expr {
        Expr::Integer(..)
        | Expr::Double(..)
        | Expr::Logical(..)
        | Expr::String(..)
        | Expr::Null(..)
        | Expr::Na(..) => true,
        Expr::Call { func, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return false;
            };
            let known_non_fn = matches!(
                base_bare_name(name),
                Some(
                    "new.env"
                        | "environment"
                        | "parent.frame"
                        | "sys.frame"
                        | "globalenv"
                        | "emptyenv"
                        | "baseenv"
                        | "topenv"
                        | "asNamespace"
                        | "getNamespace"
                        | "as.environment"
                        | "pos.to.env"
                        | "list"
                        | "c"
                        | "data.frame"
                )
            ) || matches!(
                rlang_bare_name(name),
                Some(
                    "new_environment"
                        | "env"
                        | "current_env"
                        | "caller_env"
                        | "global_env"
                        | "ns_env"
                        | "empty_env"
                        | "base_env"
                )
            );
            if known_non_fn {
                record_bare_helper(name, relied_helpers);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

pub(super) fn record_bare_helper<'a>(name: &'a str, out: &mut Vec<&'a str>) {
    let semantic = semantic_argument_name(name);
    if !semantic.contains("::") {
        out.push(semantic);
    }
}

/// Whether `name` looks like an S3 method (`<generic>.<class>`) whose
/// `<generic>` prefix appears in `generics`.
pub(super) fn s3_generic_in_set(name: &str, generics: &FxSet<String>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

pub(super) fn s3_generic_in_str_set(name: &str, generics: &FxSet<&str>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

pub(super) fn is_safe_external_qualified_callee(
    callee: &str,
    source_package: Option<&str>,
) -> bool {
    let semantic = semantic_argument_name(callee);
    matches!(
        Callee::parse(semantic),
        Callee::Qualified { package, .. } if source_package != Some(package)
    ) && !is_any_installer_name(callee)
}

pub(super) fn is_pipe_op(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::PipeNative | BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
    )
}

/// Expand `lhs |> f(args)` / `lhs %>% f(args)` into `(effective_args, prepended)`.
/// `prepended` is true when `lhs` was inserted at index 0 rather than replacing
/// a placeholder in place.
pub(super) fn expand_piped_args(op: BinOpKind, lhs: &Expr, args: &[Arg]) -> (Vec<Arg>, bool) {
    // A nested pipe LHS is a computed call result, never a direct env/literal
    // expression, so avoid deep recursive cloning on long pipe chains.
    let lhs_value = if matches!(lhs, Expr::BinOp { op, .. } if is_pipe_op(*op)) {
        Expr::Unknown(Span::default())
    } else {
        lhs.clone()
    };
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut substituted = false;
    for arg in args {
        let is_placeholder = match op {
            BinOpKind::PipeNative => {
                arg.name.is_some() && matches!(&arg.value, Expr::Ident { name, .. } if name == "_")
            }
            BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign => {
                matches!(&arg.value, Expr::Ident { name, .. } if name == ".")
            }
            _ => false,
        };
        if is_placeholder {
            substituted = true;
            out.push(Arg {
                name: arg.name.clone(),
                value: lhs_value.clone(),
                span: arg.span,
            });
        } else {
            out.push(arg.clone());
        }
    }
    if !substituted {
        out.insert(
            0,
            Arg {
                name: None,
                value: lhs_value,
                span: Span::default(),
            },
        );
        (out, true)
    } else {
        (out, false)
    }
}

/// Base bare name if `name` is bare or `base::`/`base:::`.
fn base_bare_name(name: &str) -> Option<&str> {
    let name = semantic_argument_name(name);
    if let Some(stripped) = strip_package(name, "base") {
        Some(stripped)
    } else if !name.contains("::") {
        Some(name)
    } else {
        None
    }
}

/// Rlang bare name if `name` is bare or `rlang::`/`rlang:::`.
fn rlang_bare_name(name: &str) -> Option<&str> {
    let name = semantic_argument_name(name);
    if let Some(stripped) = strip_package(name, "rlang") {
        Some(stripped)
    } else if !name.contains("::") {
        Some(name)
    } else {
        None
    }
}

pub(super) fn is_do_call(name: &str) -> bool {
    base_bare_name(name) == Some("do.call")
}

pub(super) fn is_any_installer_name(name: &str) -> bool {
    matches!(
        base_bare_name(name),
        Some(
            "load"
                | "source"
                | "sys.source"
                | "eval.parent"
                | "list2env"
                | "eval"
                | "evalq"
                | "assign"
                | "delayedAssign"
                | "makeActiveBinding"
                | "rm"
                | "remove"
        )
    ) || matches!(rlang_bare_name(name), Some("eval_bare"))
}

/// Read-only base/rlang functions that commonly receive `.GlobalEnv`,
/// `globalenv()`, or `topenv()` without mutating them.
pub(super) fn is_readonly_env_consumer(name: &str) -> bool {
    matches!(
        base_bare_name(name),
        Some(
            "new.env"
                | "identical"
                | "isNamespace"
                | "environmentName"
                | "parent.env"
                | "exists"
                | "get"
                | "get0"
                | "mget"
                | "ls"
                | "objects"
                | "names"
        )
    ) || matches!(
        rlang_bare_name(name),
        Some("env_has" | "env_get" | "env_names" | "env_parent" | "is_environment")
    )
}

pub(super) fn is_direct_env_accessor(expr: &Expr) -> bool {
    match expr {
        Expr::Ident { name, .. } => base_bare_name(name) == Some(".GlobalEnv"),
        Expr::Call { func, .. } => matches!(
            func.as_ref(),
            Expr::Ident { name, .. }
                if matches!(
                    base_bare_name(name),
                    Some("globalenv" | "topenv" | "sys.frame" | "as.environment" | "pos.to.env")
                )
        ),
        _ => false,
    }
}

/// Classify a non-callee identifier reference (e.g. `f <- list2env`, `.GlobalEnv$G <- ...`).
pub(super) fn classify_value_ident(name: &str) -> Option<InstallerTarget> {
    if let Some(bare) = base_bare_name(name) {
        let base_result = match bare {
            ".GlobalEnv" => Some(InstallerTarget::GlobalEnv),
            "load" | "source" | "sys.source" | "eval.parent" | "list2env" | "eval" | "evalq"
            | "assign" | "delayedAssign" | "makeActiveBinding" | "rm" | "remove" | "do.call"
            | "globalenv" | "sys.frame" | "as.environment" | "pos.to.env" | "topenv" => {
                Some(InstallerTarget::AnyFrame)
            }
            _ => None,
        };
        if let Some(found) = base_result {
            return Some(found);
        }
    }
    if rlang_bare_name(name) == Some("eval_bare") {
        return Some(InstallerTarget::AnyFrame);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvCallPosition {
    /// Passed directly as an argument to a closure installer (e.g.
    /// `list2env(x, envir = pos.to.env(-1))`), where R's lazy evaluation forces
    /// `pos.to.env(-1)` / `as.environment(-1)` inside the installer's frame.
    InstallerArg,
    /// Evaluated directly in the enclosing function's frame (e.g.
    /// `e <- pos.to.env(-1)`), where `-1` resolves to that function's caller.
    Standalone,
}

/// Classify a standalone call to an environment accessor (`globalenv()`,
/// `topenv()`, `sys.frame(-1)`, `as.environment(...)`, `pos.to.env(...)`).
pub(super) fn classify_standalone_accessor_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    used_helpers: &mut Vec<&'a str>,
) -> Option<InstallerTarget> {
    let bare = base_bare_name(name)?;
    if !matches!(
        bare,
        "globalenv" | "topenv" | "sys.frame" | "as.environment" | "pos.to.env"
    ) {
        return None;
    }
    Some(classify_env_call(
        name,
        args,
        EnvCallPosition::Standalone,
        used_helpers,
    ))
}

pub(super) fn has_dots_arg(args: &[Arg]) -> bool {
    args.iter()
        .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
}

fn literal_int(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Integer(n, _) => Some(*n),
        Expr::Double(n, _)
            if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 =>
        {
            Some(*n as i64)
        }
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr,
            ..
        } => literal_int(expr).and_then(i64::checked_neg),
        Expr::UnaryOp {
            op: UnaryOpKind::Pos,
            expr,
            ..
        } => literal_int(expr),
        _ => None,
    }
}

/// Whether `expr` is `quote(body)` / `base::quote(body)`.
fn quoted_body<'a>(expr: &'a Expr, used_helpers: &mut Vec<&'a str>) -> Option<&'a Expr> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    if let Expr::Ident { name, .. } = func.as_ref()
        && base_bare_name(name) == Some("quote")
    {
        record_bare_helper(name, used_helpers);
        args.first().map(|arg| &arg.value)
    } else {
        None
    }
}

fn contains_superassign(expr: &Expr) -> bool {
    let mut found = false;
    let _ = walk_expr(expr, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
        if matches!(
            node,
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::SuperAssign,
                ..
            })
        ) {
            found = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(Descend::Into)
    });
    found
}

/// Classify an environment expression passed as `envir` / `local` / `env`.
pub(super) fn classify_env_expr<'a>(
    expr: &'a Expr,
    used_helpers: &mut Vec<&'a str>,
) -> InstallerTarget {
    match expr {
        Expr::Ident { name, .. } => match base_bare_name(name) {
            Some(".GlobalEnv") => InstallerTarget::GlobalEnv,
            _ => InstallerTarget::AnyFrame,
        },
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return InstallerTarget::AnyFrame;
            };
            classify_env_call(name, args, EnvCallPosition::InstallerArg, used_helpers)
        }
        _ => InstallerTarget::AnyFrame,
    }
}

fn classify_env_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    position: EnvCallPosition,
    used_helpers: &mut Vec<&'a str>,
) -> InstallerTarget {
    if let Some(bare) = base_bare_name(name) {
        let base_match = match bare {
            "environment" if args.is_empty() => Some(InstallerTarget::OwnFrame),
            "parent.frame" => Some(match args {
                [] => InstallerTarget::CallerFrame,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("n")
                    ) && literal_int(&arg.value) == Some(1) =>
                {
                    InstallerTarget::CallerFrame
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "sys.frame" => Some(match args {
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("which")
                    ) =>
                {
                    match literal_int(&arg.value) {
                        Some(-1) => InstallerTarget::CallerFrame,
                        Some(0) => InstallerTarget::GlobalEnv,
                        _ => InstallerTarget::AnyFrame,
                    }
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "globalenv" if args.is_empty() => Some(InstallerTarget::GlobalEnv),
            "topenv" => Some(match args {
                [] => InstallerTarget::Namespace,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("envir")
                    ) =>
                {
                    InstallerTarget::Namespace
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "asNamespace" | "getNamespace" => Some(InstallerTarget::Namespace),
            "new.env" | "list" | "emptyenv" | "baseenv" => Some(InstallerTarget::Fresh),
            "as.environment" | "pos.to.env" => Some(match args {
                [arg] => match literal_int(&arg.value) {
                    // When evaluated directly in a function (`e <- pos.to.env(-1)`),
                    // `-1` resolves to the function's caller (`CallerFrame`). When
                    // passed lazily as `envir = pos.to.env(-1)` to a closure
                    // installer (`list2env`, `assign`, `eval`, ...), R forces it
                    // inside the installer's frame, so `-1` resolves to the
                    // enclosing function's own frame (`OwnFrame`).
                    Some(-1) => match position {
                        EnvCallPosition::Standalone => InstallerTarget::CallerFrame,
                        EnvCallPosition::InstallerArg => InstallerTarget::OwnFrame,
                    },
                    Some(1) => InstallerTarget::GlobalEnv,
                    None if matches!(&arg.value, Expr::String(s, _) if s.starts_with("package:")) => {
                        InstallerTarget::Namespace
                    }
                    _ => InstallerTarget::AnyFrame,
                },
                _ => InstallerTarget::AnyFrame,
            }),
            _ => None,
        };
        if let Some(target) = base_match {
            record_bare_helper(name, used_helpers);
            return target;
        }
    }
    if let Some(bare) = rlang_bare_name(name) {
        let rlang_match = match bare {
            "current_env" if args.is_empty() => Some(InstallerTarget::OwnFrame),
            "caller_env" => Some(match args {
                [] => InstallerTarget::CallerFrame,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("n")
                    ) && literal_int(&arg.value) == Some(1) =>
                {
                    InstallerTarget::CallerFrame
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "global_env" if args.is_empty() => Some(InstallerTarget::GlobalEnv),
            "ns_env" => Some(InstallerTarget::Namespace),
            "new_environment" | "env" | "empty_env" | "base_env" => Some(InstallerTarget::Fresh),
            _ => None,
        };
        if let Some(target) = rlang_match {
            record_bare_helper(name, used_helpers);
            return target;
        }
    }
    InstallerTarget::AnyFrame
}

/// Classify a call to a recognized binding installer. Returns `Some((target,
/// env_arg_indices))` when `name` is an installer call that may bind unknown
/// names; `env_arg_indices` lists argument positions already classified as the
/// target environment so the caller does not double-count their top-level
/// accessor.
pub(super) fn classify_installer_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    used_helpers: &mut Vec<&'a str>,
) -> Option<(InstallerTarget, Vec<usize>)> {
    if let Some(bare) = base_bare_name(name) {
        let base_result = match bare {
            "list2env" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["x", "envir", "parent", "hash", "size"], args);
                let Some(env_idx) = matched.arg_for_param(1) else {
                    return Some((InstallerTarget::Fresh, Vec::new()));
                };
                let target = match &args[env_idx].value {
                    Expr::Null(_) => InstallerTarget::Fresh,
                    other => classify_env_expr(other, used_helpers),
                };
                Some((target, vec![env_idx]))
            }
            "load" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["file", "envir", "verbose"], args);
                match matched.arg_for_param(1) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::OwnFrame, Vec::new())),
                }
            }
            "source" | "sys.source" => {
                // Sourced files run opaque code not visible in the AST (e.g.
                // `G <<- ...` or `assign(..., topenv())`) even with `local = TRUE`.
                return Some((InstallerTarget::AnyFrame, Vec::new()));
            }
            "eval" => Some(classify_eval_call(args, false, used_helpers)),
            "evalq" => Some(classify_eval_call(args, true, used_helpers)),
            "eval.parent" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["expr", "n"], args);
                // Opaque evaluated code may run arbitrary mutations (`<<-`,
                // `assign(..., topenv())`); only a literal `quote(...)` body is
                // syntactically visible to the scanner.
                let Some(body) = matched
                    .arg_for_param(0)
                    .and_then(|i| quoted_body(&args[i].value, used_helpers))
                else {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                };
                if contains_superassign(body) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let target = match matched.arg_for_param(1) {
                    None => InstallerTarget::CallerFrame,
                    Some(n_idx) if literal_int(&args[n_idx].value) == Some(1) => {
                        InstallerTarget::CallerFrame
                    }
                    Some(_) => InstallerTarget::AnyFrame,
                };
                return Some((target, Vec::new()));
            }
            "assign" => {
                let matched = match_arguments(
                    &["x", "value", "pos", "envir", "inherits", "immediate"],
                    args,
                );
                // Literal string targets are already tracked by name in `R6Inventory::uses`.
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if matched
                    .arg_for_param(4)
                    .is_some_and(|i| !matches!(args[i].value, Expr::Logical(false, _)))
                {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if let Some(env_idx) = matched.arg_for_param(3) {
                    return Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    ));
                }
                if let Some(pos_idx) = matched.arg_for_param(2) {
                    let target = match literal_int(&args[pos_idx].value) {
                        Some(-1) => InstallerTarget::OwnFrame,
                        Some(1) => InstallerTarget::GlobalEnv,
                        _ => InstallerTarget::AnyFrame,
                    };
                    return Some((target, Vec::new()));
                }
                Some((InstallerTarget::OwnFrame, Vec::new()))
            }
            "delayedAssign" => {
                let matched = match_arguments(&["x", "value", "eval.env", "assign.env"], args);
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                match matched.arg_for_param(3) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::OwnFrame, Vec::new())),
                }
            }
            "makeActiveBinding" => {
                let matched = match_arguments(&["sym", "fun", "env"], args);
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                match matched.arg_for_param(2) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::AnyFrame, Vec::new())),
                }
            }
            "rm" | "remove" => {
                let mut writes = WriteSet::default();
                collect_callable_binding_write(
                    &Expr::Ident {
                        name: name.to_string(),
                        span: Span::default(),
                    },
                    args,
                    &mut writes,
                );
                if !writes.opaque {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if args.iter().any(|arg| {
                    arg.name.as_deref().map(semantic_argument_name) == Some("inherits")
                        && !matches!(arg.value, Expr::Logical(false, _))
                }) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                for (index, arg) in args.iter().enumerate() {
                    if arg.name.as_deref().map(semantic_argument_name) == Some("envir") {
                        return Some((classify_env_expr(&arg.value, used_helpers), vec![index]));
                    }
                }
                for arg in args {
                    if arg.name.as_deref().map(semantic_argument_name) == Some("pos") {
                        let target = match literal_int(&arg.value) {
                            Some(-1) => InstallerTarget::OwnFrame,
                            Some(1) => InstallerTarget::GlobalEnv,
                            _ => InstallerTarget::AnyFrame,
                        };
                        return Some((target, Vec::new()));
                    }
                }
                Some((InstallerTarget::OwnFrame, Vec::new()))
            }
            _ => None,
        };
        if let Some(found) = base_result {
            return Some(found);
        }
    }
    if rlang_bare_name(name) == Some("eval_bare") {
        if has_dots_arg(args) {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        }
        let matched = match_arguments(&["expr", "env"], args);
        let Some(body) = matched
            .arg_for_param(0)
            .and_then(|i| quoted_body(&args[i].value, used_helpers))
        else {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        };
        if contains_superassign(body) {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        }
        return match matched.arg_for_param(1) {
            Some(env_idx) => Some((
                classify_env_expr(&args[env_idx].value, used_helpers),
                vec![env_idx],
            )),
            None => Some((InstallerTarget::OwnFrame, Vec::new())),
        };
    }
    None
}

fn classify_eval_call<'a>(
    args: &'a [Arg],
    is_evalq: bool,
    used_helpers: &mut Vec<&'a str>,
) -> (InstallerTarget, Vec<usize>) {
    if has_dots_arg(args) {
        return (InstallerTarget::AnyFrame, Vec::new());
    }
    let matched = match_arguments(&["expr", "envir", "enclos"], args);
    let expr_arg = matched.arg_for_param(0).map(|i| &args[i].value);
    // Opaque evaluated code (e.g. `eval(parse(...))` or `eval(setup_code, ...)`)
    // can execute arbitrary mutations not visible in the AST. Only `evalq(body, ...)`
    // and `eval(quote(body), ...)` expose their body to static scanning.
    let body = if is_evalq {
        expr_arg
    } else {
        expr_arg.and_then(|expr| quoted_body(expr, used_helpers))
    };
    let Some(body) = body else {
        return (InstallerTarget::AnyFrame, Vec::new());
    };
    if contains_superassign(body) {
        // `eval()` ignores `enclos` for an environment `envir`, and `<<-` can
        // assign outside the evaluation frame (including `.GlobalEnv` when
        // unbound in the chain).
        return (InstallerTarget::AnyFrame, Vec::new());
    }
    let mut skip = Vec::new();
    let env_target = match matched.arg_for_param(1) {
        Some(env_idx) => {
            skip.push(env_idx);
            classify_env_expr(&args[env_idx].value, used_helpers)
        }
        None => InstallerTarget::OwnFrame,
    };
    if let Some(idx) = matched.arg_for_param(2) {
        skip.push(idx);
    }
    (env_target, skip)
}
