//! R6 class generator calls and member bindings.

use super::*;

impl Checker {
    /// Whether `expr` is a `new(...)` call whose head provably is `methods::new`.
    pub(super) fn is_proven_new_call(&self, expr: &Expr, scope: &Scope) -> bool {
        let Expr::Call { func, .. } = expr else {
            return false;
        };
        let Some(name) = callee_name(func) else {
            return false;
        };
        let semantic_name = scope.function_alias(&name).unwrap_or(&name);
        crate::semantic_lists::bare_name(semantic_name) == "new"
            && matches!(
                self.special_call_provenance(&name, func, semantic_name, "new", "methods", scope),
                crate::resolve::SpecialCallProvenance::Proven
            )
    }

    /// The names declared in the `public` / `private` / `active` lists of an
    /// `R6Class()` call, paired with the type of their declared initialiser.
    ///
    /// Only a literal `list(...)` can be enumerated; a member list produced by
    /// a helper call contributes nothing, so the injected set stays limited to
    /// names R6 is known to define on the object.
    pub(super) fn r6_member_bindings(
        &mut self,
        args: &[Arg],
        params: &[&str],
        matches: &ArgumentMatch,
        scope: &Scope,
    ) -> Vec<(String, RType)> {
        // `active` is kept separate: R6 turns each of its members into an
        // active binding, so a sibling method reading the bare name gets the
        // getter's *result*, not the function. Typing it `function` makes
        // `total + n` an RY040 error on correct code.
        let member_lists: Vec<(&Expr, bool)> = args
            .iter()
            .enumerate()
            .filter_map(|(index, argument)| {
                let parameter = matches.param_for_arg[index]
                    .and_then(|index| params.get(index))
                    .copied()?;
                matches!(parameter, "public" | "private" | "active")
                    .then_some((&argument.value, parameter == "active"))
            })
            .collect();
        let only_lists: Vec<&Expr> = member_lists.iter().map(|(list, _)| *list).collect();
        let rebound = r6_rebound_members(&only_lists);
        let mut bindings = Vec::new();
        for (list, is_active) in member_lists {
            let Expr::Call {
                func,
                args: members,
                ..
            } = list
            else {
                continue;
            };
            if ident_name(func) != Some("list") {
                continue;
            }
            for member in members {
                let Some(name) = member.name.as_deref() else {
                    continue;
                };
                let member_type = if rebound.contains(name) || is_active {
                    // An active member's type is whatever its getter returns.
                    // Return-type inference through an R6 active binding is
                    // not modelled, so stay unknown rather than claim it is
                    // the function itself.
                    RType::unknown()
                } else {
                    self.r6_member_type(&member.value, scope)
                };
                bindings.push((name.to_string(), member_type));
            }
        }
        bindings
    }

    /// The type a declared R6 member contributes to sibling method bodies.
    ///
    /// A literal initialiser carries the field's mode (`character(0)` is a
    /// character field). `NULL` is the conventional placeholder for a field
    /// that `initialize()` fills in later, so it declares nothing about the
    /// eventual value and stays unknown.
    fn r6_member_type(&mut self, initialiser: &Expr, scope: &Scope) -> RType {
        match initialiser {
            Expr::Function { .. } => RType::scalar(Mode::Function),
            Expr::Null(_) => RType::unknown(),
            other => {
                // Inferred against a throwaway scope and in discarding mode:
                // the member list is walked again for diagnostics below, and
                // this probe must not emit them twice.
                let mut probe = scope.independent_execution_scope();
                self.infer_discarding(other, &mut probe)
            }
        }
    }
}

/// Whether an `R6Class()` call opts out of R6's portable evaluation model.
///
/// Only a literal `portable = FALSE` counts. R6's default is portable, and a
/// computed value cannot be resolved here, so anything else keeps the strict
/// reading in which bare member names do not resolve.
pub(super) fn r6_call_is_non_portable(
    args: &[Arg],
    params: &[&str],
    matches: &ArgumentMatch,
) -> bool {
    args.iter().enumerate().any(|(index, argument)| {
        matches.param_for_arg[index]
            .and_then(|index| params.get(index))
            .is_some_and(|parameter| *parameter == "portable")
            && matches!(argument.value, Expr::Logical(false, _))
    })
}

/// The member names an R6 class body assigns to after declaring them.
///
/// A declared initialiser only describes the member while the declaration
/// holds. R6 classes routinely declare a placeholder that `initialize()`
/// overwrites with the real object -- shiny's `msg = "<MessageLogger>"` names
/// the eventual class rather than storing a string -- so a member that the
/// body assigns to (`x <<- v`, `self$x <- v`, `private$x <- v`, `x[[i]] <- v`)
/// contributes no type. Over-approximating costs precision, never soundness:
/// the member is still bound, just untyped.
fn r6_rebound_members(member_lists: &[&Expr]) -> HashSet<String> {
    fn record_target(target: &Expr, names: &mut HashSet<String>) {
        match target {
            Expr::Ident { name, .. } => {
                names.insert(name.clone());
            }
            Expr::Index {
                base, kind, args, ..
            } => {
                // `self$x <- v` / `private$x <- v` rebind the member itself;
                // any other subscripted target rebinds its base.
                if *kind == IndexKind::Dollar
                    && matches!(ident_name(base), Some("self" | "private"))
                    && let Some(field) = args.first()
                {
                    match &field.value {
                        Expr::Ident { name, .. } | Expr::String(name, _) => {
                            names.insert(name.clone());
                        }
                        _ => {}
                    }
                }
                record_target(base, names);
            }
            // `class(x) <- v`, `names(x) <- v`, `attr(x, "k") <- v`:
            // a replacement-function assignment rebinds its first argument.
            Expr::Call { args, .. } => {
                if let Some(first) = args.first() {
                    record_target(&first.value, names);
                }
            }
            _ => {}
        }
    }
    let mut names = HashSet::new();
    // Skips assignment targets (recorded by `record_target` instead);
    // walks nested function bodies, where activators and methods do
    // their rebinding.
    let policy = Walk {
        assign_targets: false,
        assign_operands: false,
        ..Walk::ALL
    };
    let mut visit = |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
        match node {
            AstNode::Stmt(Stmt::Assign { target, .. }) => record_target(target, &mut names),
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::Assign | BinOpKind::SuperAssign,
                lhs,
                ..
            }) => record_target(lhs, &mut names),
            _ => {}
        }
        ControlFlow::Continue(Descend::Into)
    };
    for list in member_lists {
        let _ = walk_expr(list, policy, &mut visit);
    }
    names
}
