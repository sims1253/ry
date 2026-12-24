//! A parameter's first use in a body: normal, defused, or probed.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FirstParameterUse {
    Defused,
    Normal,
}

/// Whether `parameter`'s first use is defused. `skipped` holds the start
/// offsets of calls that only probe it like `missing()` does, so its direct
/// symbol argument there is no use.
pub(crate) fn parameter_is_defused(
    body: &[Stmt],
    parameter: &str,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
) -> bool {
    if parameter == "..." {
        let mut uses = ParameterUses::default();
        for statement in body {
            collect_parameter_uses_in_stmt(statement, parameter, stubs, &mut uses, true);
            if uses.normal {
                return false;
            }
        }
        return uses.defused && !uses.normal;
    }
    body.iter().find_map(|statement| {
        first_parameter_use_in_stmt(statement, parameter, None, skipped, stubs)
    }) == Some(FirstParameterUse::Defused)
}

/// Fast path for [`parameter_is_defused`] inside `record_fn` when a
/// [`BodyParamScan`] has already scanned the body once.
pub(super) fn parameter_is_defused_with_scan(
    body: &[Stmt],
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    scan: &BodyParamScan<'_>,
) -> bool {
    if parameter == "..." {
        if !scan.has_any_defuse_call || !scan.has_any_raw_ident(parameter) {
            return false;
        }
    } else if !scan.has_frame_defuse_construct() || !scan.has_frame_ident(parameter) {
        return false;
    }
    parameter_is_defused(body, parameter, &[], stubs)
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct ParameterUses {
    pub(super) defused: bool,
    pub(super) normal: bool,
}

/// Collect whether `parameter` is used defused or normally across one
/// statement subtree, on the shared walker (`Walk::ALL`): every position
/// is visited, including nested function bodies that do not shadow the
/// parameter. Three rules depend on the ENCLOSING construct, so they are
/// decided when the walker hands over the parent and the classified leaf
/// visits that follow are suppressed:
///
/// - a simple `p <- value` binding: R never evaluates the left-hand side
///   of a plain binding, so re-binding the parameter is not a use (a
///   complex target such as `arr[p] <- v` does evaluate its substructure
///   and stays visited);
/// - a defusing call's direct symbol argument (`substitute(p)`,
///   promise-capture helpers, `match.call`) records a defused use;
/// - `missing(p)` inspects whether a promise was supplied without
///   forcing it, so it records neither kind.
pub(super) fn collect_parameter_uses_in_stmt(
    statement: &Stmt,
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    uses: &mut ParameterUses,
    stop_on_normal: bool,
) {
    let mut classified: Vec<*const Expr> = Vec::new();
    let _ = walk_stmt(statement, Walk::ALL, |node, _| {
        collect_parameter_uses_step(
            node,
            parameter,
            stubs,
            uses,
            stop_on_normal,
            &mut classified,
        )
    });
}

/// Expression-level counterpart of [`collect_parameter_uses_in_stmt`] so
/// formal defaults can be inspected in place without cloning into `Stmt::Expr`.
pub(super) fn collect_parameter_uses_in_expr(
    expression: &Expr,
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    uses: &mut ParameterUses,
    stop_on_normal: bool,
) {
    let mut classified: Vec<*const Expr> = Vec::new();
    let _ = walk_expr(expression, Walk::ALL, |node, _| {
        collect_parameter_uses_step(
            node,
            parameter,
            stubs,
            uses,
            stop_on_normal,
            &mut classified,
        )
    });
}

fn collect_parameter_uses_step(
    node: AstNode<'_>,
    parameter: &str,
    stubs: &BTreeMap<String, Typeshed>,
    uses: &mut ParameterUses,
    stop_on_normal: bool,
    classified: &mut Vec<*const Expr>,
) -> ControlFlow<(), Descend> {
    match node {
        AstNode::Stmt(Stmt::Assign { target, .. }) => {
            if matches!(target, Expr::Ident { name, .. } if name == parameter) {
                classified.push(target);
            }
        }
        AstNode::Stmt(Stmt::For { name, .. }) => {
            // The loop variable re-binds the name on every
            // iteration; that re-binding counts as an ordinary
            // use so downstream analysis stays conservative.
            if name == parameter {
                uses.normal = true;
                if stop_on_normal {
                    return ControlFlow::Break(());
                }
            }
        }
        // A closure has its own formals: a same-named formal
        // shadows the parameter, and uses inside its body belong
        // to the inner scope.
        AstNode::Stmt(Stmt::FunctionDef { params, .. })
        | AstNode::Expr(Expr::Function { params, .. }) => {
            if params.iter().any(|formal| formal.name == parameter) {
                return ControlFlow::Continue(Descend::Skip);
            }
        }
        AstNode::Expr(Expr::Call { func, args, .. }) => {
            if args
                .iter()
                .any(|argument| is_parameter(&argument.value, parameter))
            {
                let bare = ident_name(func).map(bare_name);
                let probes_promise = probes_promise(func);
                let captured = captured_arguments(func, args, stubs);
                for (index, argument) in args.iter().enumerate() {
                    let defused = captured.get(index).copied().unwrap_or(false)
                        || matches!(bare, Some("match.call"));
                    if (probes_promise || defused) && is_parameter(&argument.value, parameter) {
                        uses.defused |= defused;
                        classified.push(&argument.value);
                    }
                }
            }
        }
        AstNode::Expr(ident @ Expr::Ident { name, .. })
            if name == parameter && !classified.iter().any(|seen| std::ptr::eq(*seen, ident)) =>
        {
            uses.normal = true;
            if stop_on_normal {
                return ControlFlow::Break(());
            }
        }
        _ => {}
    }
    ControlFlow::Continue(Descend::Into)
}

// The `first_parameter_use` family below is deliberately NOT expressed
// through the shared walker in `ry_core::walk`: it is a first-use query
// in evaluation order whose rules select individual children of a node
// rather than whole subtrees. `Stmt::Assign` answers from the value side
// before the target substructure because R evaluates the right-hand side
// of a complex assignment first (R-lang, "Complex assignments"), while
// the walker descends target-first; `if` arms are combined by
// `conservative_branch_use`, which must walk BOTH branches past their
// first hits (a Normal use in either branch dominates a Defused use in
// the other), while the walker's `Break` halts the entire walk at the
// first payload; and a `for` loop's variable re-binding is checked
// strictly between the iterator walk and the body walk, where the walker
// provides no hook. Same judgment as the force family in `infer/quoting.rs`.
// `alias` names a sibling formal whose default reads `parameter`: forcing
// it counts as a normal use of `parameter` (#790).
pub(super) fn first_parameter_use_in_stmt(
    statement: &Stmt,
    parameter: &str,
    alias: Option<&str>,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
) -> Option<FirstParameterUse> {
    ry_core::stack::grow(|| {
        first_parameter_use_in_stmt_depth(statement, parameter, alias, skipped, stubs, 1)
    })
}

fn first_parameter_use_in_stmt_depth(
    statement: &Stmt,
    parameter: &str,
    alias: Option<&str>,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
    depth: usize,
) -> Option<FirstParameterUse> {
    ry_core::stack::grow_depth(depth, || {
        first_parameter_use_in_stmt_inner(statement, parameter, alias, skipped, stubs, depth + 1)
    })
}

fn first_parameter_use_in_stmt_inner(
    statement: &Stmt,
    parameter: &str,
    alias: Option<&str>,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
    depth: usize,
) -> Option<FirstParameterUse> {
    match statement {
        Stmt::Assign { target, value, .. } => first_parameter_use_in_expr(
            value, parameter, alias, skipped, stubs, depth,
        )
        .or_else(|| match target {
            Expr::Ident { .. } => None,
            target => first_parameter_use_in_expr(target, parameter, alias, skipped, stubs, depth),
        }),
        Stmt::Expr(expression) => {
            first_parameter_use_in_expr(expression, parameter, alias, skipped, stubs, depth)
        }
        Stmt::If {
            cond, then, else_, ..
        } => first_parameter_use_in_expr(cond, parameter, alias, skipped, stubs, depth).or_else(
            || {
                conservative_branch_use([
                    then.iter().find_map(|statement| {
                        first_parameter_use_in_stmt_depth(
                            statement, parameter, alias, skipped, stubs, depth,
                        )
                    }),
                    else_.as_ref().and_then(|statements| {
                        statements.iter().find_map(|statement| {
                            first_parameter_use_in_stmt_depth(
                                statement, parameter, alias, skipped, stubs, depth,
                            )
                        })
                    }),
                ])
            },
        ),
        Stmt::For {
            name, iter, body, ..
        } => first_parameter_use_in_expr(iter, parameter, alias, skipped, stubs, depth).or_else(
            || {
                if name == parameter {
                    Some(FirstParameterUse::Normal)
                } else {
                    body.iter().find_map(|statement| {
                        first_parameter_use_in_stmt_depth(
                            statement, parameter, alias, skipped, stubs, depth,
                        )
                    })
                }
            },
        ),
        Stmt::While { cond, body, .. } => first_parameter_use_in_expr(
            cond, parameter, alias, skipped, stubs, depth,
        )
        .or_else(|| {
            body.iter().find_map(|statement| {
                first_parameter_use_in_stmt_depth(
                    statement, parameter, alias, skipped, stubs, depth,
                )
            })
        }),
        Stmt::FunctionDef { .. } => None,
        Stmt::Return { value, .. } => value.as_ref().and_then(|expression| {
            first_parameter_use_in_expr(expression, parameter, alias, skipped, stubs, depth)
        }),
    }
}

fn first_parameter_use_in_expr(
    expression: &Expr,
    parameter: &str,
    alias: Option<&str>,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
    depth: usize,
) -> Option<FirstParameterUse> {
    match expression {
        Expr::Ident { name, .. } => {
            (name == parameter || alias == Some(name.as_str())).then_some(FirstParameterUse::Normal)
        }
        Expr::Function { .. }
        | Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Unknown(_)
        | Expr::Missing(_) => None,
        _ => ry_core::stack::grow_depth(depth, || {
            first_parameter_use_in_expr_inner(
                expression,
                parameter,
                alias,
                skipped,
                stubs,
                depth + 1,
            )
        }),
    }
}

fn first_parameter_use_in_expr_inner(
    expression: &Expr,
    parameter: &str,
    alias: Option<&str>,
    skipped: &[usize],
    stubs: &BTreeMap<String, Typeshed>,
    depth: usize,
) -> Option<FirstParameterUse> {
    match expression {
        Expr::Ident { name, .. } => {
            (name == parameter || alias == Some(name.as_str())).then_some(FirstParameterUse::Normal)
        }
        Expr::Call { func, args, span } => {
            let has_direct_target = args.iter().any(|argument| {
                is_parameter(&argument.value, parameter)
                    || alias.is_some_and(|alias| is_parameter(&argument.value, alias))
            });
            let captured = if has_direct_target {
                captured_arguments(func, args, stubs)
            } else {
                Vec::new()
            };
            // `check(col)(col)` shares its start with the inner call.
            let probes = has_direct_target
                && (probes_promise(func)
                    || (matches!(func.as_ref(), Expr::Ident { .. })
                        && skipped.contains(&span.start)));
            first_parameter_use_in_expr(func, parameter, alias, skipped, stubs, depth).or_else(
                || {
                    // Actual order is not promise force order. A normal use in
                    // another actual must dominate a captured occurrence.
                    conservative_branch_use(args.iter().enumerate().map(|(index, argument)| {
                        let captures = has_direct_target
                            && (captured.get(index).copied().unwrap_or(false)
                                || matches!(
                                    ident_name(func).map(bare_name),
                                    Some("match.call" | "bquote")
                                ));
                        if is_parameter(&argument.value, parameter) && probes {
                            None
                        } else if is_parameter(&argument.value, parameter) && captures {
                            Some(FirstParameterUse::Defused)
                        } else if alias.is_some_and(|alias| is_parameter(&argument.value, alias))
                            && (probes || captures)
                        {
                            // Probing or capturing the alias does not run its default.
                            None
                        } else {
                            first_parameter_use_in_expr(
                                &argument.value,
                                parameter,
                                alias,
                                skipped,
                                stubs,
                                depth,
                            )
                        }
                    }))
                },
            )
        }
        Expr::BinOp { lhs, rhs, .. } => first_parameter_use_in_expr(
            lhs, parameter, alias, skipped, stubs, depth,
        )
        .or_else(|| first_parameter_use_in_expr(rhs, parameter, alias, skipped, stubs, depth)),
        Expr::UnaryOp { expr, .. } => {
            first_parameter_use_in_expr(expr, parameter, alias, skipped, stubs, depth)
        }
        Expr::Index { base, args, .. } => first_parameter_use_in_expr(
            base, parameter, alias, skipped, stubs, depth,
        )
        .or_else(|| {
            args.iter().find_map(|argument| {
                first_parameter_use_in_expr(
                    &argument.value,
                    parameter,
                    alias,
                    skipped,
                    stubs,
                    depth,
                )
            })
        }),
        Expr::Function { .. } => None,
        Expr::Block { body, .. } => {
            match embraced_symbol(body) {
                Some((name, _)) if name == parameter => Some(FirstParameterUse::Defused),
                // An embraced alias is captured, not forced, here.
                Some((name, _)) if alias == Some(name) => None,
                _ => body.iter().find_map(|statement| {
                    first_parameter_use_in_stmt_depth(
                        statement, parameter, alias, skipped, stubs, depth,
                    )
                }),
            }
        }
        Expr::If {
            cond, then, else_, ..
        } => first_parameter_use_in_expr(cond, parameter, alias, skipped, stubs, depth).or_else(
            || {
                conservative_branch_use([
                    first_parameter_use_in_expr(then, parameter, alias, skipped, stubs, depth),
                    else_.as_ref().and_then(|expression| {
                        first_parameter_use_in_expr(
                            expression, parameter, alias, skipped, stubs, depth,
                        )
                    }),
                ])
            },
        ),
        Expr::Logical(_, _)
        | Expr::Integer(_, _)
        | Expr::Double(_, _)
        | Expr::String(_, _)
        | Expr::Null(_)
        | Expr::Na(_, _)
        | Expr::Unknown(_)
        | Expr::Missing(_) => None,
    }
}

fn conservative_branch_use(
    uses: impl IntoIterator<Item = Option<FirstParameterUse>>,
) -> Option<FirstParameterUse> {
    let mut first = None;
    for use_ in uses.into_iter().flatten() {
        if use_ == FirstParameterUse::Normal {
            return Some(FirstParameterUse::Normal);
        }
        first = Some(FirstParameterUse::Defused);
    }
    first
}

impl Checker {
    /// Sibling formals whose default reads the defused `parameter` (`label =
    /// col`) and which the body uses before `parameter`'s defused first use
    /// (#790). A call that omits one runs that default, which forces
    /// `parameter` first. A formal the body or a default may rebind is left
    /// out, since its default might never run, and so is every formal when
    /// `parameter` itself may be rebound, since a default may then read the
    /// local value instead.
    pub(super) fn defaults_forcing_parameter(
        &self,
        body: &[Stmt],
        params: &[Param],
        parameter: &str,
        default_writes: &WriteSet,
    ) -> Vec<String> {
        if !params.iter().any(|formal| {
            formal.name != parameter && formal.name != "..." && formal.default.is_some()
        }) {
            return Vec::new();
        }
        let may_rebind = |name: &str| {
            default_writes.may_write(semantic_argument_name(name))
                || body
                    .iter()
                    .any(|statement| statement_binds(statement, name))
        };
        if may_rebind(parameter) {
            return Vec::new();
        }
        let first_use = |alias: &str| {
            body.iter().find_map(|statement| {
                first_parameter_use_in_stmt(
                    statement,
                    parameter,
                    Some(alias),
                    &[],
                    &self.user_stubs,
                )
            })
        };
        params
            .iter()
            .filter(|formal| {
                formal.name != parameter
                    && formal.name != "..."
                    && formal
                        .default
                        .as_ref()
                        .is_some_and(|default| self.evaluates_name(default, parameter))
                    && !may_rebind(&formal.name)
                    && first_use(&formal.name) == Some(FirstParameterUse::Normal)
            })
            .map(|formal| formal.name.clone())
            .collect()
    }

    /// Whether evaluating `expr` may read `name` anywhere ry can see.
    fn evaluates_name(&self, expr: &Expr, name: &str) -> bool {
        self.visit_evaluated_names(expr, UnseenReads::Skip, &mut |read| {
            if read == name {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_break()
    }
}
