use super::*;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr};
use std::ops::ControlFlow;

/// Whether a `[` receiver is table-shaped, making its index arguments
/// data-masked positions (data.table semantics): free names resolve
/// against the receiver's columns before scope functions, and a
/// receiver without usable column knowledge keeps bare names opaque
/// rather than borrowing a scope function's type (#369). Only
/// data.table's `[` masks its arguments: a receiver classed
/// `data.table`, or an opaque value. The data.table stub types its
/// constructors (`data.table()`, `rbindlist()`, `CJ()`, `SJ()`) with
/// that class, while `fread()`, `as.data.table()`, and `setDT()`
/// results, parameters, and package data type as opaque (#369's corpus
/// shape). Base R does not data-mask
/// `[`: `[.data.frame` evaluates `i`/`j` as ordinary promises in the
/// calling frame (R-lang §2.1.8), so class-`data.frame` receivers,
/// plain lists, atomic vectors, and matrices evaluate their indices
/// eagerly and keep the eager diagnostics — `flights[month == 6L]` on a
/// base data.frame errors at runtime when `month` is a closure.
pub(super) fn table_index_receiver(bt: &RType) -> bool {
    !bt.class().contains("matrix")
        && (bt.class().contains("data.table") || bt.mode.is_unknown_or_non_vector())
}

/// A light table mask: the receiver is opaque without column knowledge,
/// so the mask is enumerable-free but keeps names eager (see
/// [`Checker::table_index_mask_scope`]). Named `[` arguments there can
/// only be a table method's controls, never base-vector subsetting.
pub(super) fn light_table_mask(scope: &Scope) -> bool {
    !scope.data_mask_unknown && scope.data_mask_columns_first()
}

/// Base `[` is a primitive that evaluates its subscripts in the calling
/// frame, so `x[iu <- upper.tri(x)]` binds `iu` there (#713). The table
/// mask is a scratch scope, so copy those writes back as opaque bindings:
/// an opaque receiver may be a matrix or a data.table, and data.table's
/// `[` keeps the write in its own frame. A proven data.table keeps every
/// write local. `<<-` writes an enclosing frame, never this one.
pub(super) fn merge_subscript_assignments(
    scope: &mut Scope,
    mask: &Scope,
    args: &[Arg],
    receiver: &RType,
) {
    if receiver.class().contains("data.table") {
        return;
    }
    let mut names = HashSet::new();
    for argument in args {
        let _ = walk_expr(
            &argument.value,
            Walk {
                assign_targets: false,
                fn_bodies: false,
                ..Walk::ALL
            },
            |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
                let target = match node {
                    AstNode::Expr(Expr::BinOp {
                        op: BinOpKind::Assign,
                        lhs,
                        ..
                    }) => lhs.as_ref(),
                    // The statement form `x <<- v` keeps its marker on the value.
                    AstNode::Stmt(Stmt::Assign { target, value, .. })
                        if !matches!(
                            value,
                            Expr::BinOp {
                                op: BinOpKind::SuperAssign,
                                ..
                            }
                        ) =>
                    {
                        target
                    }
                    _ => return ControlFlow::Continue(Descend::Into),
                };
                if let Expr::Ident { name, .. } = target {
                    names.insert(name.clone());
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
    }
    for name in names {
        if mask.get(&name).is_some() {
            scope.insert(name, RType::unknown());
        }
    }
}

impl Checker {
    /// Infer every `[` index argument through
    /// [`Checker::infer_table_index_argument`], recording the receiver's
    /// type and each argument's effective `[.data.table` role on the
    /// scope (see [`SelectSubscript`]; issue #367) so the unary-operator
    /// diagnostics recognize data.table select forms (`dt[, -c("col")]`,
    /// `dt[, !c("col")]`, `dt[!"key"]`, `dt[!list()]`) while the
    /// mask-aware argument walk runs. The role comes from the argument's
    /// name when given (`j = `, `.SDcols = `) and from its positional
    /// slot otherwise. The previous context is saved and restored around
    /// every argument, so nested subscripts inside a selector do not
    /// leak their receiver into sibling arguments.
    pub(super) fn infer_table_index_args(
        &mut self,
        args: &[Arg],
        receiver: &RType,
        scope: &mut Scope,
    ) -> Vec<RType> {
        let mut types = Vec::with_capacity(args.len());
        for (slot, argument) in args.iter().enumerate() {
            let previous = scope.select_subscript.take();
            scope.select_subscript = Some(SelectSubscript {
                receiver: receiver.clone(),
                role: SelectSlotRole::resolve(slot, argument.name.as_deref()),
            });
            let ty = self.infer_table_index_argument(argument, scope);
            scope.select_subscript = previous;
            types.push(ty);
        }
        types
    }

    /// Infer one `[` index argument. data.table's `:=` column assignment
    /// names its targets on the call's left side -- a bare symbol, a
    /// `c()` of names, or named arguments in the functional
    /// `` `:=`(col = value) `` form -- so those names denote columns to
    /// create or replace. They are targets, not references: they must
    /// not resolve to scope functions or fire RY010 (#369). `:=` is not
    /// defined outside data.table, so this reading applies only while a
    /// table mask is active. A named argument of a light mask belongs to
    /// a table method's controls (`by`, `.SDcols`, `drop`, ...);
    /// base-vector subsetting has none, so its value resolves through an
    /// unenumerable mask. Every other argument is an ordinary expression
    /// of the surrounding mask.
    fn infer_table_index_argument(&mut self, argument: &Arg, scope: &mut Scope) -> RType {
        if let Expr::Call { func, args, .. } = &argument.value
            && matches!(
                func.as_ref(),
                Expr::Ident { name, .. } if name == ":=" || name == "`:=`"
            )
            && scope.data_mask.is_some()
        {
            // Infix shape `target := value`, also spelled `` `:=`(target, value) ``.
            if args.len() == 2 && args.iter().all(|operand| operand.name.is_none()) {
                self.check_table_assign_target(&args[0].value, scope);
                return self.infer(&args[1].value, scope);
            }
            // Functional shape `` `:=`(col = value, ...) ``: every formal
            // name is a column target; only the values are expressions.
            if !args.is_empty() && args.iter().all(|operand| operand.name.is_some()) {
                let mut result = RType::unknown();
                for operand in args {
                    result = self.infer(&operand.value, scope);
                }
                return result;
            }
        } else if argument.name.is_some() && light_table_mask(scope) {
            let mut control = scope.independent_execution_scope().with_unknown_data_mask();
            // The control scope isolates name resolution only — the named
            // argument's value is still the syntactic operand of the
            // in-flight `[` call (`.SDcols = !c("a")` keeps its select
            // form), so the subscript context rides along explicitly.
            control.select_subscript = scope.select_subscript.clone();
            return self.infer(&argument.value, &mut control);
        }
        self.infer(&argument.value, scope)
    }

    /// A `:=` target is a column name, not a reference: bare symbols and
    /// a `c()`/`list()` of string literals name columns directly, while
    /// any other shape is a computed target that evaluates in the mask.
    fn check_table_assign_target(&mut self, target: &Expr, scope: &mut Scope) {
        let names_only = matches!(target, Expr::Ident { .. })
            || matches!(
                target,
                Expr::Call { func, args, .. }
                    if matches!(
                        func.as_ref(),
                        Expr::Ident { name, .. } if name == "c" || name == "list"
                    ) && args
                        .iter()
                        .all(|operand| matches!(operand.value, Expr::String(_, _)))
            );
        if !names_only {
            let _ = self.infer(target, scope);
        }
    }
}
