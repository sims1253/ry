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

/// One `initialize` formal, as `Gen$new()` forwards its arguments to it.
struct R6Formal<'a> {
    name: &'a str,
    required: bool,
}

impl CallFormal for R6Formal<'_> {
    fn name(&self) -> &str {
        self.name
    }

    fn required(&self) -> bool {
        self.required
    }
}

/// What a closed generator chain proves about its instances.
struct R6Instance {
    /// Every name `ls(obj, all.names = TRUE)` lists.
    members: Vec<String>,
    /// The nearest `initialize`'s formals; `None` when no class defines one.
    initialize: Option<Vec<(String, bool, bool)>>,
    /// The defining package namespace of the selected `initialize`.
    initialize_package: Option<String>,
}

/// Longest `inherit` chain followed; deeper hierarchies stay unchecked.
const MAX_R6_DEPTH: usize = 8;

impl Checker {
    /// `Gen$new(...)` on a closed generator: check the arguments against
    /// `initialize` and type the result as an instance whose members are
    /// known. `obj$m(...)` on such an instance: `m` must be a member.
    /// `None` hands the call back to the general path.
    pub(super) fn infer_r6_call(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        let Expr::Index {
            base,
            kind: IndexKind::Dollar,
            args: index_args,
            ..
        } = func
        else {
            return None;
        };
        let Expr::Ident {
            name: base_name, ..
        } = base.as_ref()
        else {
            return None;
        };
        // A data mask may bind either name to something else.
        if scope.data_mask.is_some() {
            return None;
        }
        let base_name = semantic_argument_name(base_name);
        let member = index_args.first()?.name.as_deref()?;
        if member == "new"
            && let Some(result) = self.infer_r6_new(func, base_name, args, scope, span)
        {
            return Some(result);
        }
        self.check_r6_member_call(base_name, member, scope, span);
        None
    }

    fn infer_r6_new(
        &mut self,
        func: &Expr,
        generator: &str,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> Option<RType> {
        let instance = self.r6_instance(generator, scope)?;
        self.infer(func, scope);
        if let Some(formals) = &instance.initialize
            && !self.discarding
        {
            let return_masked =
                self.return_may_be_masked_for(instance.initialize_package.as_deref());
            let params: Vec<R6Formal<'_>> = formals
                .iter()
                .map(|(name, required, required_without_return)| R6Formal {
                    name,
                    required: if return_masked {
                        *required_without_return
                    } else {
                        *required
                    },
                })
                .collect();
            let names: Vec<&str> = params.iter().map(|param| param.name).collect();
            let bindings = match_arguments(&names, args);
            let call = format!("{generator}$new");
            self.check_call_arity(&call, &params, None, args, &bindings, true, span);
        }
        for argument in args {
            self.infer_with_injection(&argument.value, scope, Some(InjectionMode::Full));
        }
        let members = instance
            .members
            .into_iter()
            .map(|name| (name, RType::unknown()))
            .collect();
        Some(
            RType::new(Mode::Environment, Length::Unknown).with_columns(Arc::new(ColumnSchema {
                columns: members,
                complete: true,
                locally_constructed: false,
            })),
        )
    }

    /// RY070 for `obj$m(...)` when `obj` holds a proven R6 instance that has
    /// no member `m`: R6 returns `NULL` for it, and calling `NULL` errors.
    fn check_r6_member_call(&mut self, object: &str, member: &str, scope: &Scope, span: Span) {
        if self.discarding || scope.has_outward_binding(object) {
            return;
        }
        let Some(schema) = scope.get(object).and_then(|ty| {
            matches!(ty.mode, Mode::Environment)
                .then_some(ty.columns())
                .flatten()
        }) else {
            return;
        };
        // An escape sequence spells the member differently from its name.
        if !schema.complete || schema.get(member).is_some() || member.contains('\\') {
            return;
        }
        // A `$` method bound in this frame after construction dispatches
        // the call instead of R6's lookup.
        if scope
            .bindings
            .keys()
            .any(|name| semantic_argument_name(name).starts_with('$'))
        {
            return;
        }
        let inventory = &self.fn_table.r6;
        // Code elsewhere may rebind the name without this walk seeing it, a
        // replacement function may change its class, and a probe such as
        // `"m" %in% names(x)` or `!is.null(x$m)` may guard the call.
        if inventory.probed.contains(member)
            || inventory
                .uses
                .get(object)
                .is_some_and(|uses| uses.dynamic_writes || uses.replaced || uses.introspected)
        {
            return;
        }
        self.emit(
            Severity::Error,
            span,
            "RY070",
            format!("`{object}` has no member `{member}`; `{object}${member}` is NULL and cannot be called"),
        );
    }

    /// The instance a closed generator chain constructs, or `None` when any
    /// link may differ at run time.
    fn r6_instance(&self, generator: &str, scope: &Scope) -> Option<R6Instance> {
        // Code that installs bindings by computed name could rebind the
        // generator, `list`, `R6Class`, or a `$` method in the top-level frame
        // or in an enclosing lexical frame; code that registers methods or
        // attaches environments at run time could change dispatch.
        let inventory = &self.fn_table.r6;
        // Skip non-generator `$new()` calls before checking installer taint.
        if !inventory.generators.contains_key(generator) {
            return None;
        }
        if inventory.top_level_installers_tainted()
            || self.installer_tainted_frames > 0
            || self
                .enclosing_formals
                .iter()
                .any(|frame| frame.has_installer_write)
            || inventory.runtime_dispatch
        {
            return None;
        }
        // A project binding of an operator R6 relies on replaces it.
        if ["$", "$<-", "[[<-", "[<-"].iter().any(|operator| {
            inventory
                .uses
                .get(*operator)
                .is_some_and(|uses| uses.bindings > 0 || uses.dynamic_writes)
        }) {
            return None;
        }
        // A project `R6Class` function would replace the constructor.
        let masked = inventory
            .uses
            .get("R6Class")
            .is_some_and(|uses| uses.bindings > 0 || uses.dynamic_writes);
        // A project `list` would build the member lists read as literals.
        if inventory
            .uses
            .get("list")
            .is_some_and(|uses| uses.bindings > 0 || uses.dynamic_writes)
        {
            return None;
        }
        let mut classes = Vec::new();
        let mut members = vec![".__enclos_env__".to_string()];
        let mut initialize = None;
        let mut initialize_package = None;
        let mut initialize_found = false;
        let mut cloneable = false;
        let mut current = Some(generator.to_string());
        let mut seen: Vec<String> = Vec::new();
        while let Some(name) = current {
            if seen.contains(&name) || seen.len() >= MAX_R6_DEPTH {
                return None;
            }
            let definition = inventory.closed(&name)?;
            // A project or attached-package `R6Class` would replace the
            // constructor a bare head names.
            if definition.bare_head && (masked || scope.has_open_search_path()) {
                return None;
            }
            if let Some(classname) = &definition.classname {
                classes.push(classname.clone());
            }
            for member in &definition.members {
                if !members.contains(member) {
                    members.push(member.clone());
                }
            }
            // Whether `clone` survives a mixed chain depends on R6's copy
            // order, so any cloneable class keeps it a member.
            cloneable |= definition.cloneable;
            // R6 installs inherited fields after methods, so a non-function
            // `initialize` anywhere in the chain may be the one `new()` runs.
            if definition.opaque_initialize {
                return None;
            }
            if !initialize_found {
                if let Some(formals) = &definition.initialize {
                    initialize = Some(formals.clone());
                    initialize_package = definition.source_package.clone();
                    initialize_found = true;
                }
            }
            seen.push(name);
            current = definition.inherit.clone();
        }
        if cloneable && !members.iter().any(|member| member == "clone") {
            members.push("clone".to_string());
        }
        classes.push("R6".to_string());
        // A method for one of the instance classes, or for the generator,
        // would replace R6's own lookup and assignment. R6 registers none of
        // these generics, and the other classes are the project's own
        // classnames, so only a method the project can see may apply; an
        // unrelated package with an incomplete stub cannot know them.
        let class_names: Vec<&str> = classes.iter().map(String::as_str).collect();
        let instance = ClassVector::from_slice(&class_names);
        let generator = ClassVector::from_slice(&["R6ClassGenerator"]);
        // R tries `<generic>.default` after the class vector.
        let default = ClassVector::from_slice(&["default"]);
        let project_defines_member_method = self
            .fn_table
            .s3_methods
            .keys()
            .any(|(generic, _)| matches!(generic.as_str(), "$" | "$<-" | "[[<-" | "[<-"));
        if project_defines_member_method
            || ["$", "$<-", "[[<-", "[<-"].iter().any(|generic| {
                self.class_may_have_method(generic, instance.as_ref(), scope)
                    || self.class_may_have_method(generic, default.as_ref(), scope)
            })
            || self.class_may_have_method("$", generator.as_ref(), scope)
        {
            return None;
        }
        Some(R6Instance {
            members,
            initialize,
            initialize_package,
        })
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
