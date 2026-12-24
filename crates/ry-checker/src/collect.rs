use super::*;
use crate::definitions::GenericDecl;
use crate::infer::*;
use crate::semantic_lists::{BINDING_INSTALLERS, FRAME_REFLECTION, bare_name, strip_package};
use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmt, walk_stmts};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

mod capture;
pub(crate) mod force_flow;
mod installers;
mod parameter_use;
mod r6;
mod registration;
mod s4;
mod writes;

use capture::*;
pub(crate) use capture::{captured_arguments, formals_read_by, probes_promise};
use force_flow::*;
use installers::*;
pub(crate) use installers::{InstallerFingerprint, InstallerInventory};
pub(crate) use parameter_use::parameter_is_defused;
use parameter_use::*;
pub(crate) use r6::{MemberFingerprint, R6Inventory};
use registration::*;
use writes::*;
pub(crate) use writes::{
    WriteSet, collect_callable_binding_write, default_local_writes, expression_frame_writes,
    frame_writes, function_outward_writes, node_installs_bindings, note_outward_write,
    on_exit_frame_writes, untracked_frame_writes,
};

impl Checker {
    pub(crate) fn collect_fns(&mut self, stmts: &[Stmt]) {
        // Collection adds methods and functions; clear fn-table-derived caches.
        self.method_screens = std::sync::OnceLock::new();
        self.clear_fn_table_caches();
        self.file_box_masks_return = crate::box_imports::stmts_may_attach_name(stmts, "return");
        // Project refinement has no single source file; carry escaped local
        // names and formals through the collected table as well as emission.
        if custom_operator::has_escaped_names(stmts) {
            Arc::make_mut(&mut self.fn_table).has_escaped_operator_names = true;
        }
        if custom_operator::has_escaped_slot_names(stmts) {
            Arc::make_mut(&mut self.fn_table).has_escaped_slot_names = true;
        }
        // Statement-level walk on the shared core: a binding statement can
        // appear at the top level, in `if` branches, and in `for`/`while`
        // bodies, so those are the only statements whose children this
        // traversal enters — never the tests (`control_tests` off), never
        // assignment values or expression interiors (a literal without a
        // binding name has nothing to record; literals inside a bound body
        // go through `collect_nested_fns_in_body`). The declared-globals
        // scan below still covers tests and expression interiors because
        // it walks each reached statement's whole subtree.
        let _ = walk_stmts(
            stmts,
            Walk {
                control_tests: false,
                ..Walk::ALL
            },
            |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
                let AstNode::Stmt(statement) = node else {
                    // Expression interiors are not definition sites.
                    return ControlFlow::Continue(Descend::Skip);
                };
                self.collect_declared_globals_stmt(statement);
                if let Stmt::Assign { target, value, .. } = statement {
                    // `a <- b <- value` (also `=`, and `->` once lowered)
                    // binds every target to the innermost value. R binds
                    // `b` first; record the outer target last so it names
                    // a literal bound twice, as before.
                    let mut targets = vec![target];
                    let mut value = value;
                    while let Expr::BinOp {
                        op: BinOpKind::Assign,
                        lhs,
                        rhs,
                        ..
                    } = value
                    {
                        targets.push(lhs);
                        value = rhs;
                    }
                    for target in targets.into_iter().rev() {
                        self.collect_fns_assign(target, value);
                    }
                }
                ControlFlow::Continue(match statement {
                    Stmt::If { .. } | Stmt::For { .. } | Stmt::While { .. } => Descend::Into,
                    _ => Descend::Skip,
                })
            },
        );
        // Hooks run after every file is sourced. Their bindings register the
        // name only: rlang's hooks run only if `.onLoad()` calls
        // `run_on_load()`, so ry does not model their values.
        let promise = Expr::Unknown(Span::default());
        for (target, value) in load_hook_assignments(stmts) {
            self.register_binding(target, value.unwrap_or(&promise));
        }
        self.collect_capture_writes(stmts);
        self.collect_r6_generators(stmts);
        self.collect_r6_name_uses(stmts);
        self.collect_r6_installers(stmts);
        self.collect_s4_classes(stmts);
        self.collect_s7_operators(stmts);
        let mut registered = FxSet::default();
        s3_registrations(stmts, &mut registered);
        if !registered.is_empty() {
            Arc::make_mut(&mut self.fn_table)
                .registered_s3_methods
                .extend(registered);
        }
        let opaque_spans: Vec<(usize, usize)> = stmts
            .iter()
            .filter(|stmt| function_outward_writes(&[], std::slice::from_ref(stmt)).opaque)
            .map(|stmt| {
                let span = crate::infer::vacuous::stmt_span(stmt);
                (span.start, span.end)
            })
            .collect();
        if !opaque_spans.is_empty() {
            let table = Arc::make_mut(&mut self.fn_table);
            table.unproven_top_level = true;
            table
                .opaque_top_level_spans
                .entry(self.path.clone())
                .or_default()
                .extend(opaque_spans);
        }
        let superassigned = index::superassignment_writes(&[], stmts).names;
        if !superassigned.is_empty() {
            Arc::make_mut(&mut self.fn_table)
                .superassigned
                .extend(superassigned);
        }
    }

    /// Inventory syntactically visible writes separately from the narrower
    /// function-definition collector. A closure keeps its environment live:
    /// a later write in that environment invalidates a captured literal even
    /// when the write occurs in an expression, condition, or `for` binder.
    /// Each function body gets its own frame; ordinary local writes there do
    /// not affect an enclosing frame. A `<<-` or recognized callable-binding
    /// installation can write outward, so its target conservatively
    /// invalidates same-named captured literals in this file.
    fn collect_capture_writes(&mut self, stmts: &[Stmt]) {
        // Per function frame: the literal each name currently holds.
        let mut frames = vec![FxMap::<String, Span>::default()];
        let mut rebound = FxSet::<Span>::default();
        let mut literal_names = FxMap::<String, Vec<Span>>::default();
        let mut global_literals = FxSet::<Span>::default();
        let mut global_writes = WriteSet::default();
        let mut global_values = FxSet::<String>::default();
        let mut outward = WriteSet::default();
        let _ = walk_stmts(stmts, CAPTURE_WALK, |node, function_depth| {
            // `walk_stmts` is preorder and increments the depth only
            // inside a function body. Pop a completed sibling frame
            // before visiting its next statement or expression.
            frames.truncate(function_depth + 1);
            if let Some((name, value)) = frame_binding(node) {
                let literal = match value {
                    Some(Expr::Function { span, .. }) => Some(*span),
                    _ => None,
                };
                if function_depth == 0 {
                    global_writes.insert_name(name);
                    global_literals.extend(literal);
                    if let (Some(name), None) = (name, literal) {
                        global_values.insert(name.to_string());
                    }
                }
                if let Some(name) = name {
                    let frame = frames.last_mut().expect("top-level frame");
                    if let Some(previous) = frame.remove(name) {
                        rebound.insert(previous);
                    }
                    if let Some(span) = literal {
                        frame.insert(name.to_string(), span);
                        literal_names
                            .entry(name.to_string())
                            .or_default()
                            .push(span);
                    }
                }
            }
            note_outward_write(node, &mut outward);
            if let AstNode::Stmt(Stmt::FunctionDef { .. }) | AstNode::Expr(Expr::Function { .. }) =
                node
            {
                frames.push(FxMap::default());
            }
            ControlFlow::<(), Descend>::Continue(Descend::Into)
        });
        for (name, spans) in &literal_names {
            if outward.may_write(name) || global_writes.opaque {
                rebound.extend(spans.iter().copied());
            }
        }
        let table = Arc::make_mut(&mut self.fn_table);
        for (name, spans) in literal_names {
            for span in spans {
                let key = (self.path.clone(), span.start, span.end);
                if !global_literals.contains(&span) {
                    continue;
                }
                if table
                    .functions
                    .get(&FunctionId::new(&self.path, span))
                    .is_some()
                {
                    table
                        .capture_literal_bindings
                        .entry(name.clone())
                        .or_default()
                        .insert(key);
                } else {
                    table.unrecorded_global_literals.insert(name.clone());
                }
            }
        }
        table.rebound_after_capture.extend(
            rebound
                .into_iter()
                .map(|span| (self.path.clone(), span.start, span.end)),
        );
        for name in global_values
            .into_iter()
            .chain(outward.names.iter().cloned())
        {
            table.functions.mark_unstable(name);
        }
        table.capture_writes.extend(global_writes);
        table.capture_writes.extend(outward);
    }

    // Records the name an identifier-bound assignment binds: `known_vars`,
    // and `callable_vars` for constructor calls.
    fn register_binding(&mut self, target: &Expr, value: &Expr) {
        // Record every identifier-bound top-level assignment in
        // `known_vars`. This is independent of whether the RHS
        // is a function literal: regular variable assignments
        // (`my_const <- 42`, `GeomRect <- ggproto(...)`) need
        // to be resolvable from other files (and from later in
        // this same file) without triggering RY010.
        if let Some(name) = binding_name(target) {
            let table = Arc::make_mut(&mut self.fn_table);
            table.note_bound_name(name);
            table.known_vars.insert(name.to_string());
            // Keep raw names for type/provenance lookup, but recognize an
            // ordinary read of a backtick-bound symbol as an existing value.
            // String assignment targets name their literal contents instead;
            // escaped identifiers require an R decoder before aliasing.
            if matches!(target, Expr::Ident { .. })
                && !name.contains('\\')
                && let Some(unquoted) = name.strip_circumfix('`', '`')
            {
                table.known_vars.insert(unquoted.to_string());
            }
            if is_callable_object_constructor(value) {
                table.callable_vars.insert(name.to_string());
            } else {
                table.callable_vars.remove(name);
            }
        }
    }

    // Records one identifier-bound assignment from the collection
    // traversal: its name, and, when the value is a function literal, the
    // function itself.
    fn collect_fns_assign(&mut self, target: &Expr, value: &Expr) {
        self.register_binding(target, value);
        // Top-level `x <<- v` / `v ->> x` wraps `v` in a `SuperAssign` binop;
        // unwrap it when inspecting an S3 operator or group method literal.
        let unwrapped_value = match value {
            Expr::BinOp {
                op: BinOpKind::SuperAssign,
                rhs,
                ..
            } => rhs.as_ref(),
            other => other,
        };
        let Some(name) = binding_name(target) else {
            return;
        };
        let semantic_name = semantic_argument_name(name);
        let fn_value = match (value, unwrapped_value) {
            (Expr::Function { .. }, _) => value,
            (_, Expr::Function { .. })
                if split_s3_operator_method_name(semantic_name).is_some()
                    || split_s3_method_name(semantic_name, &self.typeshed.globals).is_some_and(
                        |(generic, _)| crate::semantic_lists::is_group_generic(&generic),
                    ) =>
            {
                unwrapped_value
            }
            _ => return,
        };
        if let Expr::Function { params, body, span } = fn_value {
            // An S3 method named like `print.foo` is recorded both
            // as a regular function (so the name resolves to its
            // return type if called directly) and as an S3 method
            // (so dispatch from `print(x)` on a classed value
            // finds it). We record the body once and share the
            // return slot between both entries.
            //
            // Group and operator generics are unambiguous, regardless of
            // formal names (including `...` alone for Summary methods).
            // Other dotted names retain the first-parameter heuristic
            // so ordinary helpers are not misregistered as methods.
            let looks_like_s3 = split_s3_method_name(semantic_name, &self.typeshed.globals)
                .or_else(|| {
                    split_s3_operator_method_name(semantic_name)
                        .map(|(generic, class)| (generic.to_string(), class))
                })
                .filter(|(generic, _)| {
                    crate::semantic_lists::is_group_generic(generic)
                        || is_operator_generic(generic)
                        || params.first().is_some_and(|p| p.name == "x")
                });
            if let Some((generic, class)) = looks_like_s3 {
                let slot = self.record_fn(name.to_string(), params, body.clone(), *span);
                Arc::make_mut(&mut self.fn_table)
                    .s3_methods
                    .insert((generic.to_string(), class), slot);
            } else {
                let _ = self.record_fn(name.to_string(), params, body.clone(), *span);
            }
            self.collect_forwarded_calls(name, params, body);
            self.collect_nested_fns_in_body(name, body);
        }
    }

    // Full-subtree scan, run once per statement the collection traversal
    // reaches, for table entries that live outside lexical scope:
    // syntactic call sites, `globalVariables()` declarations,
    // namespace-targeted `assign()`, and S4 registration calls. R
    // evaluates every position this walk enters — control tests, `$`
    // subscript arguments, nested function bodies — so the policy is
    // `Walk::ALL` with no skip rules at all.
    fn collect_declared_globals_stmt(&mut self, s: &Stmt) {
        if masks_s4_registration(s) {
            Arc::make_mut(&mut self.fn_table)
                .functions
                .s4_mut()
                .mark_all_incomplete();
        }
        let _ = walk_stmt(
            s,
            Walk::ALL,
            |node: AstNode<'_>, fn_depth: usize| -> ControlFlow<(), Descend> {
                if node_installs_bindings(node) && !self.fn_table.may_install_bindings {
                    Arc::make_mut(&mut self.fn_table).may_install_bindings = true;
                }
                if let AstNode::Expr(Expr::Call { func, args, .. }) = node
                    && let Expr::Ident { name, .. } = func.as_ref()
                {
                    let bare = bare_name(name);
                    let package = match Callee::parse(name) {
                        Callee::Qualified { package, .. } => Some(package.to_string()),
                        Callee::Bare(_) => None,
                    };
                    Arc::make_mut(&mut self.fn_table)
                        .call_sites
                        .entry(bare.to_string())
                        .or_default()
                        .push(CallSite {
                            package,
                            arguments: args.iter().map(|argument| argument.name.clone()).collect(),
                        });
                    if bare == "globalVariables" {
                        if let Some(first) = args.first() {
                            for declared in string_literals(&first.value) {
                                let table = Arc::make_mut(&mut self.fn_table);
                                table.note_bound_name(&declared);
                                table.known_vars.insert(declared);
                            }
                        }
                    }
                    if matches!(name.as_str(), "loadModule" | "Rcpp::loadModule") {
                        let modules = &self.package_facts.rcpp_modules;
                        let table = Arc::make_mut(&mut self.fn_table);
                        match rcpp_module_bindings(args, fn_depth == 0, modules) {
                            Some(names) => {
                                for bound in names {
                                    table.note_bound_name(&bound);
                                    table.known_vars.insert(bound);
                                }
                            }
                            None => {
                                table
                                    .known_vars
                                    .insert(ry_core::SERIALIZED_BINDINGS_UNENUMERABLE.to_string());
                            }
                        }
                    }
                    if bare == "assign"
                        && args.iter().any(|arg| {
                            arg.name.as_deref() == Some("envir")
                                && matches!(
                                    &arg.value,
                                    Expr::Call { func, .. }
                                        if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "asNamespace")
                                )
                        })
                        && let Some(first) = args.first()
                        && let Some(binding) = string_literal(&first.value)
                    {
                        let table = Arc::make_mut(&mut self.fn_table);
                        table.note_bound_name(binding);
                        table.known_vars.insert(binding.to_string());
                    }
                    self.collect_s4_call(bare, args);
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
    }

    fn collect_s4_call(&mut self, name: &str, args: &[Arg]) {
        let formals: &[&str] = match name {
            "setGeneric" => &[
                "name",
                "def",
                "group",
                "valueClass",
                "where",
                "package",
                "signature",
                "useAsDefault",
                "genericFunction",
                "simpleInheritanceOnly",
            ],
            "setMethod" => &[
                "f",
                "signature",
                "definition",
                "where",
                "valueClass",
                "sealed",
            ],
            _ => return,
        };
        let matched = match_arguments(formals, args);
        let formal = |name: &str| {
            let index = formals.iter().position(|formal| *formal == name)?;
            matched
                .arg_for_param(index)
                .map(|actual| &args[actual].value)
        };
        let table = Arc::make_mut(&mut self.fn_table);
        let Some(generic) = formal(formals[0]).and_then(string_literal) else {
            table.functions.s4_mut().mark_computed_name();
            return;
        };
        if name == "setGeneric" {
            table.note_bound_name(generic);
            table.known_vars.insert(generic.to_string());
            let decl = match formal("def") {
                None if ["group", "signature", "genericFunction"]
                    .iter()
                    .all(|name| formal(name).is_none()) =>
                {
                    GenericDecl::Absent
                }
                Some(def) if formal("group").is_none() && formal("genericFunction").is_none() => {
                    literal_generic(generic, def, formal("signature"))
                }
                _ => GenericDecl::Opaque,
            };
            table.functions.s4_mut().declare_generic(generic, decl);
            return;
        }
        let entries = formal("signature").and_then(s4_signature_entries);
        let function = match (formal("definition"), &entries) {
            (Some(Expr::Function { params, body, span }), Some(entries)) => {
                let spelled: Vec<String> = entries
                    .iter()
                    .map(|(formal, class)| match formal {
                        Some(formal) => format!("{formal}={class}"),
                        None => class.clone(),
                    })
                    .collect();
                let method_name = format!("__s4__{generic}__{}", spelled.join(","));
                self.record_fn(method_name.clone(), params, body.clone(), *span);
                Some(method_name)
            }
            _ => None,
        };
        Arc::make_mut(&mut self.fn_table)
            .functions
            .s4_mut()
            .register_method(generic, entries, function);
    }

    fn collect_forwarded_calls(&mut self, caller: &str, params: &[Param], body: &[Stmt]) {
        let mut calls = Vec::new();
        collect_forwarded_calls_in_stmts(caller, params, body, &mut calls);
        Arc::make_mut(&mut self.fn_table)
            .forwarded_calls
            .extend(calls);
    }

    // Walk a function body looking for `inner <- function(...) ...`
    // definitions and record them with the mangled name
    // `<outer>$<inner>`. The mangled name is internal: it exists so
    // the fixpoint can refine the inner function's return type, which
    // `refine_fn_return` reads back when building the outer function's
    // `fn_sig`. Callers that close over the inner function via a
    // captured `Function`-typed value go through that `fn_sig`, not
    // through the table entry. Users never see the mangled name.
    //
    // Recursion is bounded by the AST's literal nesting (small in
    // practice). The inference depth is separately bounded by
    // `MAX_CLOSURE_DEPTH` in `build_function_signature`.
    //
    // Like `collect_fns`, this is a statement-level walk on the shared
    // core: nested definitions are recorded wherever a binding statement
    // can appear — `if` branches and `for`/`while` bodies — never in
    // control tests or expression interiors.
    fn collect_nested_fns_in_body(&mut self, outer: &str, body: &[Stmt]) {
        let _ = walk_stmts(
            body,
            Walk {
                control_tests: false,
                ..Walk::ALL
            },
            |node: AstNode<'_>, _: usize| -> ControlFlow<(), Descend> {
                let AstNode::Stmt(statement) = node else {
                    return ControlFlow::Continue(Descend::Skip);
                };
                if let Stmt::Assign { target, value, .. } = statement
                    && let (
                        Expr::Ident { name: inner, .. },
                        Expr::Function {
                            params,
                            body: inner_body,
                            span,
                        },
                    ) = (target, value)
                {
                    let mangled = format!("{}${}", outer, inner);
                    let next_outer = mangled.clone();
                    let _ = self.record_fn(mangled, params, inner_body.clone(), *span);
                    // Recurse one more level so doubly-nested factories
                    // are also collected.
                    self.collect_nested_fns_in_body(&next_outer, inner_body);
                }
                ControlFlow::Continue(match statement {
                    Stmt::If { .. } | Stmt::For { .. } | Stmt::While { .. } => Descend::Into,
                    _ => Descend::Skip,
                })
            },
        );
    }

    // Record a user-defined function. Returns the index of the
    // allocated return slot so callers can wire up S3 dispatch entries
    // that share the same slot.
    pub(crate) fn record_fn(
        &mut self,
        name: String,
        params: &[Param],
        body: Vec<Stmt>,
        span: Span,
    ) -> usize {
        let outward_writes = Arc::new(OnceLock::new());
        let source_params = Arc::from(params.to_vec());
        // A forced default may assign a sibling formal, which a later read
        // then sees instead of the missing argument.
        let default_writes = default_local_writes(params);
        let bound_names_val = BodyBoundNames::compute(params, &body);
        let local_return_masked = bound_names_val.binds("return")
            || default_writes.may_write("return")
            || self.namespace_may_mask_return()
            || self.file_box_masks_return;
        let bound_names = Arc::new(OnceLock::from(bound_names_val));
        let contract = CallContract::derive(params, &body, span, &self.source);
        let param_scan = BodyParamScan::scan(&body, params, &self.user_stubs);
        // We infer param types from defaults alone; params without a
        // default start as UNKNOWN (callers can refine them later).
        let params: Vec<UserParam> = params
            .iter()
            .map(|p| {
                let t = match &p.default {
                    // Defer inference to first fixpoint iteration by
                    // starting as UNKNOWN; if a literal default is present
                    // we can compute it now without a scope.
                    Some(e) => infer_literal_default(e),
                    None => RType::unknown(),
                };
                let required = param_scan.has_frame_ident(&p.name)
                    && formal_required(p, &default_writes, &body, local_return_masked);
                let required_without_return = if required && !local_return_masked {
                    formal_required(p, &default_writes, &body, true)
                } else {
                    required
                };
                let defused =
                    parameter_is_defused_with_scan(&body, &p.name, &self.user_stubs, &param_scan)
                        || parameter_only_captured_by_defaults(
                            &body,
                            params,
                            &p.name,
                            &self.user_stubs,
                            &param_scan,
                        );
                UserParam {
                    name: p.name.clone(),
                    type_: t,
                    required,
                    required_without_return,
                    defaulted: p.default.is_some(),
                    defused,
                    forcing_defaults: if defused {
                        self.defaults_forcing_parameter(&body, params, &p.name, &default_writes)
                    } else {
                        Vec::new()
                    },
                    quoting: parameter_is_quoted(
                        &body,
                        params,
                        &p.name,
                        &self.user_stubs,
                        &param_scan,
                    ),
                    unforced: parameter_is_unforced(&p.name, &param_scan),
                    missing_only: parameter_only_probed(
                        &body,
                        params,
                        &p.name,
                        &self.user_stubs,
                        &param_scan,
                    ),
                    injection: None,
                }
            })
            .collect();
        let slot = self.return_slots.0.len();
        Arc::make_mut(&mut self.return_slots).set(slot, RType::unknown());
        // Wrap the body in an Arc so the per-fixpoint clone in
        // refine_fn_return is a refcount bump, not a deep copy.
        let body: Arc<[Stmt]> = Arc::from(body);
        let fn_table = Arc::make_mut(&mut self.fn_table);
        fn_table.note_bound_name(&name);
        let function = UserFn {
            params,
            source_params,
            source_path: self.path.clone(),
            source_package: self.package_facts.source_package.clone(),
            source_native_path: self.native_path.clone(),
            definition_span: span,
            body,
            outward_writes,
            bound_names,
            contract,
            local_return_masked,
            return_slot: slot,
        };
        if let Some(prev_slot) = fn_table.functions.bind(name.clone(), function) {
            fn_table.forwarded_calls.retain(|call| call.caller != name);
            tracing::debug!(fn_name = %name, prev_slot, "shadowed earlier def");
        }
        slot
    }
}

/// Whether a call that omits `param` errors: it has no default, no forced
/// sibling default can assign it, and every path through `body` forces it.
fn formal_required(
    param: &Param,
    default_writes: &WriteSet,
    body: &[Stmt],
    return_masked: bool,
) -> bool {
    param.name != "..."
        && param.default.is_none()
        && !default_writes.may_write(semantic_argument_name(&param.name))
        && block_force_flow(body, &param.name, true, return_masked).0
}

impl Checker {
    // Pass 2: refine one function's inferred return type by walking its
    // body once. Returns are collected from `return(...)` calls and from
    // the trailing expression of the body, then joined. `None` means no
    // path produced a value.
    pub(crate) fn refine_fn_return(&mut self, name: &str) -> Option<RType> {
        let function = self.fn_table.functions.live_named(name)?.clone();
        self.infer_definition_return(name, &function)
    }

    /// Infer one exact definition independently of its adopted contract.
    /// The ordinary fixpoint calls this for the name-indexed live function;
    /// declaration checking can also call it for an earlier same-name literal
    /// whose return slot the ordinary last-definition table never refines.
    /// `None` when the function is already being inferred or no path
    /// through the body returns a value.
    pub(crate) fn infer_definition_return(
        &mut self,
        name: &str,
        function: &UserFn,
    ) -> Option<RType> {
        // Cycle detection: if this function is already on the inference
        // stack, leave its return unchanged. The fixpoint revisits it.
        if self.inferring.iter().any(|n| n == name) {
            return None;
        }
        self.inferring.push(name.to_string());
        let body_clone = &function.body;
        let params = &function.params;
        // Relative imports in the body resolve against the definition's file.
        let previous_path = std::mem::replace(&mut self.path, function.source_path.clone());
        let previous_native_path =
            std::mem::replace(&mut self.native_path, function.source_native_path.clone());
        let previous_namespace =
            std::mem::replace(&mut self.namespace, function.source_package.clone());
        let previous_executed_attachments = std::mem::take(&mut self.executed_attachments);
        let previous_selective_bindings = std::mem::take(&mut self.selective_attached_bindings);
        let previous_search_path = self
            .file_search_paths
            .get(&function.source_path)
            .cloned()
            .map(|search_path| {
                let prev = (
                    std::mem::replace(&mut self.bare_loaded, search_path.bare_loaded),
                    std::mem::replace(&mut self.bare_selections, search_path.bare_selections),
                    std::mem::replace(&mut self.attach_order, search_path.attach_order),
                    std::mem::replace(&mut self.eager_attachments, search_path.eager_attachments),
                    std::mem::replace(
                        &mut self.package_facts.namespace_imports,
                        search_path.namespace_imports,
                    ),
                    std::mem::replace(
                        &mut self.package_facts.pre_attached,
                        search_path.pre_attached,
                    ),
                    std::mem::replace(
                        &mut self.package_facts.pre_attached_selections,
                        search_path.pre_attached_selections,
                    ),
                    std::mem::replace(&mut self.imported_from, search_path.imported_from),
                    std::mem::take(&mut self.bare_search_path),
                );
                self.refresh_search_paths();
                prev
            });
        // Spans are per file and this pass walks functions across files, so
        // a span-keyed pipe-chain verdict cannot survive the switch.
        self.leading_dot_chains.clear();

        let mut scope = Scope::default();
        // Deferred execution can observe later syntax and constructor changes.
        scope.invalidate_ops_environment();
        for parameter in params {
            scope.insert_parameter(parameter.name.clone(), parameter.type_.clone());
        }
        // The function's own name stays unbound here, so recursive calls
        // resolve through the function table and read its return slot.
        if self.runs_as_s3_method(name, &function.source_path, function.definition_span) {
            insert_s3_dispatch_context(&mut scope);
        }

        // Keep deferred expressions (notably `on.exit(expr)`) in the same
        // exit-time lexical context during fixpoint inference as during the
        // final diagnostic walk.
        self.deferred_captures
            .push(assigned_names_in_body(body_clone));

        let mut returns: Vec<RType> = Vec::new();
        // Track own-frame binding-installer taint so `r6_instance` during
        // pass-2 return inference agrees with the pass-3 diagnostic walk.
        let frame_tainted = self.frame_has_installer_write(&function.source_params, body_clone);
        if frame_tainted {
            self.installer_tainted_frames += 1;
        }
        // Walk the body via the unified walker in discarding mode, with
        // return collection enabled. The discarding flag is set by the
        // caller (refine_fn_return runs inside the fixpoint which sets
        // discarding=true at the run_fixpoint entry).
        self.walk_body_returns(body_clone, &mut scope, &mut returns, 0);
        if frame_tainted {
            self.installer_tainted_frames -= 1;
        }

        // Fold the collected return types without an UNKNOWN identity:
        // join() treats Opaque as absorbing.
        let joined = returns.into_iter().reduce(RType::join);
        self.deferred_captures.pop();
        self.inferring.pop();
        self.path = previous_path;
        self.native_path = previous_native_path;
        self.namespace = previous_namespace;
        self.executed_attachments = previous_executed_attachments;
        self.selective_attached_bindings = previous_selective_bindings;
        if let Some((
            bare_loaded,
            bare_selections,
            attach_order,
            eager_attachments,
            namespace_imports,
            pre_attached,
            pre_attached_selections,
            imported_from,
            bare_search_path,
        )) = previous_search_path
        {
            self.bare_loaded = bare_loaded;
            self.bare_selections = bare_selections;
            self.attach_order = attach_order;
            self.eager_attachments = eager_attachments;
            self.package_facts.namespace_imports = namespace_imports;
            self.package_facts.pre_attached = pre_attached;
            self.package_facts.pre_attached_selections = pre_attached_selections;
            self.imported_from = imported_from;
            self.bare_search_path = bare_search_path;
            self.bare_has_format_template_package = self
                .bare_loaded
                .iter()
                .any(|pkg| ry_typeshed::package_has_format_template(pkg));
            self.refresh_loaded_search_path();
        }
        joined
    }
}

/// Whether `expression` is a call to an S7 object constructor
/// (`S7::new_class()` and friends), whose result is a callable S7 class
/// or generic object rather than a plain value.
fn is_callable_object_constructor(expression: &Expr) -> bool {
    let Expr::Call { func, .. } = expression else {
        return false;
    };
    matches!(
        func.as_ref(),
        Expr::Ident { name, .. }
            if crate::semantic_lists::S7_OBJECT_CONSTRUCTORS.contains(&name.as_str())
    )
}

fn string_literal(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::String(value, _) => Some(value),
        _ => None,
    }
}
