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
use r6::R6NameUsesCollector;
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
        let _ = self.collect_fns_with_attachments(stmts);
    }

    pub(crate) fn collect_fns_with_attachments(
        &mut self,
        stmts: &[Stmt],
    ) -> (Vec<String>, Vec<String>) {
        // Collection adds methods and functions; clear fn-table-derived caches.
        self.method_screens = std::sync::OnceLock::new();
        self.clear_fn_table_caches();

        #[derive(Clone, Copy)]
        struct Pass1Ctx {
            fn_depth: usize,
            in_assign_target: bool,
            in_assign_operand: bool,
            in_dollar_arg: bool,
            in_top_stmt_chain: bool,
        }

        struct Pass1Walker<'a, 'c> {
            user_stubs: &'c std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
            rcpp_modules: &'c BTreeMap<String, BTreeSet<String>>,
            file_box_masks_return: bool,
            has_escaped_op: bool,
            has_escaped_slot: bool,
            may_install_bindings: bool,
            top_assigns: Vec<(&'a Expr, &'a Expr)>,
            call_sites: FxMap<String, Vec<CallSite>>,
            call_site_seen: FxMap<String, FxSet<CallSite>>,
            declared_known_vars: Vec<String>,
            s4_calls: Vec<(&'a str, &'a [Arg])>,
            stmt_may_mask_s4: bool,
            s4_mask_stmts: Vec<&'a Stmt>,
            // Capture-write state (exact `CAPTURE_WALK`: `!in_dollar_arg`).
            capture_frames: Vec<FxMap<String, Span>>,
            rebound: FxSet<Span>,
            literal_names: FxMap<String, Vec<Span>>,
            global_literals: FxSet<Span>,
            global_writes: WriteSet,
            global_values: FxSet<String>,
            outward: WriteSet,
            // R6 name-use state (`!in_assign_target && !in_dollar_arg` + Stmt::Assign/For).
            r6_uses: R6NameUsesCollector,
            // S4 class-definer scan (`Walk::ALL`).
            s4_defined: Vec<Option<String>>,
            s4_heads: usize,
            s4_mentions: usize,
            // Package attachments for S7 & Pass-1 attachment harvesting (`Walk::ALL`).
            every_attached: Vec<String>,
            eager_attached: Vec<String>,
            // Fast-path flags so post-walk passes skip files with no matching calls.
            saw_r6_class: bool,
            saw_s3_reg: bool,
            saw_on_load: bool,
            // Top-level statement opacity (`fn_depth == 0 && !in_assign_target && !in_assign_operand && !in_dollar_arg`).
            stmt_opaque: bool,
            opaque_top_level_spans: Vec<(usize, usize)>,
            // Superassignment writes (`Walk::ALL`).
            superassign_formals: index::InterveningFormals,
            superassign_writes: index::SuperassignmentWrites,
        }

        impl<'a> Pass1Walker<'a, '_> {
            #[inline]
            fn check_escaped_name(&mut self, name: &str) {
                if (!self.has_escaped_op || !self.has_escaped_slot) && name.contains('\\') {
                    if !self.has_escaped_op && custom_operator::escaped_name_may_mask_operator(name)
                    {
                        self.has_escaped_op = true;
                    }
                    if !self.has_escaped_slot && custom_operator::escaped_name_may_mask_slot(name) {
                        self.has_escaped_slot = true;
                    }
                }
            }

            #[inline]
            fn record_call_site(&mut self, bare: &str, package: Option<&str>, args: &[Arg]) {
                const LINEAR_DEDUP_LIMIT: usize = 8;
                let sites = if let Some(sites) = self.call_sites.get_mut(bare) {
                    sites
                } else {
                    self.call_sites.insert(bare.to_owned(), Vec::new());
                    self.call_sites.get_mut(bare).expect("just inserted")
                };
                if sites.len() < LINEAR_DEDUP_LIMIT {
                    let already_seen = sites.iter().any(|site| {
                        site.package.as_deref() == package
                            && site.arguments.len() == args.len()
                            && site
                                .arguments
                                .iter()
                                .zip(args)
                                .all(|(a, b)| a.as_deref() == b.name.as_deref())
                    });
                    if !already_seen {
                        sites.push(CallSite {
                            package: package.map(str::to_owned),
                            arguments: args.iter().map(|argument| argument.name.clone()).collect(),
                        });
                    }
                    return;
                }
                let seen = if let Some(seen) = self.call_site_seen.get_mut(bare) {
                    seen
                } else {
                    let mut set = FxSet::default();
                    set.reserve(sites.len() + 1);
                    set.extend(sites.iter().cloned());
                    self.call_site_seen.insert(bare.to_owned(), set);
                    self.call_site_seen.get_mut(bare).expect("just inserted")
                };
                let candidate = CallSite {
                    package: package.map(str::to_owned),
                    arguments: args.iter().map(|argument| argument.name.clone()).collect(),
                };
                if seen.insert(candidate.clone()) {
                    sites.push(candidate);
                }
            }

            #[inline]
            fn visit_capture_node(&mut self, node: AstNode<'a>, fn_depth: usize) {
                self.capture_frames.truncate(fn_depth + 1);
                if let Some((name, value)) = frame_binding(node) {
                    let literal = match value {
                        Some(Expr::Function { span, .. }) => Some(*span),
                        _ => None,
                    };
                    if fn_depth == 0 {
                        self.global_writes.insert_name(name);
                        self.global_literals.extend(literal);
                        if let (Some(name), None) = (name, literal)
                            && !self.global_values.contains(name)
                        {
                            self.global_values.insert(name.to_string());
                        }
                    }
                    if let Some(name) = name {
                        let frame = self.capture_frames.last_mut().expect("top-level frame");
                        if !frame.is_empty()
                            && let Some(previous) = frame.remove(name)
                        {
                            self.rebound.insert(previous);
                        }
                        if let Some(span) = literal {
                            frame.insert(name.to_string(), span);
                            self.literal_names
                                .entry(name.to_string())
                                .or_default()
                                .push(span);
                        }
                    }
                }
                note_outward_write(node, &mut self.outward);
                if let AstNode::Stmt(Stmt::FunctionDef { .. })
                | AstNode::Expr(Expr::Function { .. }) = node
                {
                    self.capture_frames.push(FxMap::default());
                }
            }

            fn walk_stmts(&mut self, stmts: &'a [Stmt], ctx: Pass1Ctx, depth: usize) {
                for stmt in stmts {
                    self.walk_stmt(stmt, ctx, depth);
                }
            }

            fn walk_stmt(&mut self, stmt: &'a Stmt, ctx: Pass1Ctx, depth: usize) {
                ry_core::stack::grow_depth(depth, || self.walk_stmt_inner(stmt, ctx, depth + 1));
            }

            fn walk_stmt_inner(&mut self, stmt: &'a Stmt, ctx: Pass1Ctx, depth: usize) {
                let node = AstNode::Stmt(stmt);
                if !self.stmt_may_mask_s4 && binds_s4_helper(node, true) {
                    self.stmt_may_mask_s4 = true;
                }
                if !ctx.in_dollar_arg {
                    self.visit_capture_node(node, ctx.fn_depth);
                    if !ctx.in_assign_target {
                        self.r6_uses.visit_stmt(stmt);
                    }
                }
                let _ = self.superassign_formals.visit(
                    node,
                    ctx.fn_depth,
                    &mut self.superassign_writes,
                );

                match stmt {
                    Stmt::Assign { target, value, .. } => {
                        if ctx.in_top_stmt_chain {
                            self.top_assigns.push((target, value));
                        }
                        if !self.stmt_opaque
                            && ctx.fn_depth == 0
                            && !ctx.in_assign_target
                            && !ctx.in_assign_operand
                            && !ctx.in_dollar_arg
                            && binding_name(target).is_none()
                        {
                            self.stmt_opaque = true;
                        }
                        self.walk_expr(
                            target,
                            Pass1Ctx {
                                in_assign_target: true,
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        self.walk_expr(
                            value,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Stmt::Expr(expression) => {
                        self.walk_expr(
                            expression,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Stmt::If {
                        cond, then, else_, ..
                    } => {
                        self.walk_expr(
                            cond,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        self.walk_stmts(then, ctx, depth);
                        if let Some(else_) = else_ {
                            self.walk_stmts(else_, ctx, depth);
                        }
                    }
                    Stmt::For {
                        name, iter, body, ..
                    } => {
                        self.check_escaped_name(name);
                        self.walk_expr(
                            iter,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        self.walk_stmts(body, ctx, depth);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.walk_expr(
                            cond,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        self.walk_stmts(body, ctx, depth);
                    }
                    Stmt::FunctionDef { params, body, .. } => {
                        for param in params {
                            self.check_escaped_name(&param.name);
                        }
                        self.walk_stmts(
                            body,
                            Pass1Ctx {
                                fn_depth: ctx.fn_depth + 1,
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Stmt::Return { value, .. } => {
                        if let Some(value) = value {
                            self.walk_expr(
                                value,
                                Pass1Ctx {
                                    in_top_stmt_chain: false,
                                    ..ctx
                                },
                                depth,
                            );
                        }
                    }
                }
            }

            fn walk_expr(&mut self, expr: &'a Expr, ctx: Pass1Ctx, depth: usize) {
                let node = AstNode::Expr(expr);
                if !self.may_install_bindings && node_installs_bindings(node) {
                    self.may_install_bindings = true;
                }
                if !self.stmt_may_mask_s4 && binds_s4_helper(node, true) {
                    self.stmt_may_mask_s4 = true;
                }
                if !ctx.in_dollar_arg {
                    self.visit_capture_node(node, ctx.fn_depth);
                    if !ctx.in_assign_target {
                        self.r6_uses.visit_expr(expr);
                    }
                }
                let _ = self.superassign_formals.visit(
                    node,
                    ctx.fn_depth,
                    &mut self.superassign_writes,
                );

                let track_opaque = !self.stmt_opaque
                    && ctx.fn_depth == 0
                    && !ctx.in_assign_target
                    && !ctx.in_assign_operand
                    && !ctx.in_dollar_arg;

                match expr {
                    Expr::Logical(_, _)
                    | Expr::Integer(_, _)
                    | Expr::Double(_, _)
                    | Expr::Null(_)
                    | Expr::Na(_, _)
                    | Expr::Missing(_) => {}
                    Expr::Unknown(_) => {
                        if track_opaque {
                            self.stmt_opaque = true;
                        }
                    }
                    Expr::String(name, _) => {
                        if s4::definer_formal(name).is_some() {
                            self.s4_mentions += 1;
                        }
                    }
                    Expr::Ident { name, .. } => {
                        self.check_escaped_name(name);
                        if s4::definer_formal(name).is_some() {
                            self.s4_mentions += 1;
                        }
                        if track_opaque {
                            self.stmt_opaque = true;
                        }
                    }
                    _ => ry_core::stack::grow_depth(depth, || {
                        self.walk_expr_compound(expr, ctx, track_opaque, depth + 1);
                    }),
                }
            }

            fn walk_expr_compound(
                &mut self,
                expr: &'a Expr,
                ctx: Pass1Ctx,
                track_opaque: bool,
                depth: usize,
            ) {
                match expr {
                    Expr::Call { func, args, .. } => {
                        if track_opaque {
                            self.stmt_opaque = true;
                        }
                        if !self.file_box_masks_return
                            && ctx.fn_depth == 0
                            && ident_name(func) == Some("box::use")
                            && crate::box_imports::call_args_may_attach_name(args, "return")
                        {
                            self.file_box_masks_return = true;
                        }
                        if let Some(call_name) = binding_name(func)
                            && let Some(parsed) =
                                ry_workspace::parse_attach_call(call_name, args, |_| true)
                        {
                            for (package, _) in parsed.attached_entries(self.user_stubs) {
                                if !self.every_attached.iter().any(|seen| seen == package) {
                                    self.every_attached.push(package.to_owned());
                                }
                                if ctx.fn_depth == 0
                                    && !self.eager_attached.iter().any(|seen| seen == package)
                                {
                                    self.eager_attached.push(package.to_owned());
                                }
                            }
                        }
                        if let Expr::Ident { name, .. } = func.as_ref() {
                            let bare = bare_name(name);
                            if bare == "R6Class" {
                                self.saw_r6_class = true;
                            } else if matches!(bare, "registerS3method" | ".S3method") {
                                self.saw_s3_reg = true;
                            } else if ctx.fn_depth == 0 && bare == "on_load" {
                                self.saw_on_load = true;
                            }
                            let package = match Callee::parse(name) {
                                Callee::Qualified { package, .. } => Some(package),
                                Callee::Bare(_) => None,
                            };
                            self.record_call_site(bare, package, args);
                            if let Some(formal) = s4::definer_formal(name) {
                                self.s4_heads += 1;
                                match s4::defined_classes(args, formal) {
                                    Some(names) => {
                                        self.s4_defined.extend(names.into_iter().map(Some));
                                    }
                                    None => self.s4_defined.push(None),
                                }
                            }
                            if bare == "globalVariables"
                                && let Some(first) = args.first()
                            {
                                self.declared_known_vars
                                    .extend(string_literals(&first.value));
                            }
                            if matches!(name.as_str(), "loadModule" | "Rcpp::loadModule") {
                                match rcpp_module_bindings(
                                    args,
                                    ctx.fn_depth == 0,
                                    self.rcpp_modules,
                                ) {
                                    Some(names) => self.declared_known_vars.extend(names),
                                    None => self.declared_known_vars.push(
                                        ry_core::SERIALIZED_BINDINGS_UNENUMERABLE.to_string(),
                                    ),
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
                                self.declared_known_vars.push(binding.to_string());
                            }
                            if matches!(bare, "setGeneric" | "setMethod") {
                                self.s4_calls.push((bare, args));
                            }
                        }
                        self.walk_expr(func, ctx, depth);
                        for arg in args {
                            self.walk_expr(&arg.value, ctx, depth);
                        }
                    }
                    Expr::BinOp { op, lhs, rhs, .. } => {
                        let is_assign = matches!(op, BinOpKind::Assign | BinOpKind::SuperAssign);
                        if track_opaque {
                            if is_assign {
                                if binding_name(lhs).is_none()
                                    || (*op == BinOpKind::SuperAssign && target_name(lhs).is_none())
                                {
                                    self.stmt_opaque = true;
                                }
                            } else {
                                self.stmt_opaque = true;
                            }
                        }
                        let lhs_ctx = if is_assign {
                            Pass1Ctx {
                                in_assign_operand: true,
                                ..ctx
                            }
                        } else {
                            ctx
                        };
                        self.walk_expr(lhs, lhs_ctx, depth);
                        self.walk_expr(rhs, ctx, depth);
                    }
                    Expr::UnaryOp { expr, .. } => {
                        if track_opaque {
                            self.stmt_opaque = true;
                        }
                        self.walk_expr(expr, ctx, depth);
                    }
                    Expr::Index {
                        base, kind, args, ..
                    } => {
                        if track_opaque {
                            self.stmt_opaque = true;
                        }
                        self.walk_expr(base, ctx, depth);
                        let is_dollar = matches!(kind, IndexKind::Dollar | IndexKind::Slot);
                        let arg_ctx = Pass1Ctx {
                            in_dollar_arg: ctx.in_dollar_arg || is_dollar,
                            ..ctx
                        };
                        for arg in args {
                            self.walk_expr(&arg.value, arg_ctx, depth);
                        }
                    }
                    Expr::Function { params, body, .. } => {
                        for param in params {
                            self.check_escaped_name(&param.name);
                        }
                        self.walk_stmts(
                            body,
                            Pass1Ctx {
                                fn_depth: ctx.fn_depth + 1,
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Expr::Block { body, .. } => {
                        self.walk_stmts(
                            body,
                            Pass1Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Expr::If {
                        cond, then, else_, ..
                    } => {
                        self.walk_expr(cond, ctx, depth);
                        self.walk_expr(then, ctx, depth);
                        if let Some(else_) = else_ {
                            self.walk_expr(else_, ctx, depth);
                        }
                    }
                    _ => {}
                }
            }
        }

        let mut walker = Pass1Walker {
            user_stubs: &self.user_stubs,
            rcpp_modules: &self.package_facts.rcpp_modules,
            file_box_masks_return: false,
            has_escaped_op: false,
            has_escaped_slot: false,
            may_install_bindings: self.fn_table.may_install_bindings,
            top_assigns: Vec::new(),
            call_sites: FxMap::default(),
            call_site_seen: FxMap::default(),
            declared_known_vars: Vec::new(),
            s4_calls: Vec::new(),
            stmt_may_mask_s4: false,
            s4_mask_stmts: Vec::new(),
            capture_frames: vec![FxMap::default()],
            rebound: FxSet::default(),
            literal_names: FxMap::default(),
            global_literals: FxSet::default(),
            global_writes: WriteSet::default(),
            global_values: FxSet::default(),
            outward: WriteSet::default(),
            r6_uses: R6NameUsesCollector::default(),
            s4_defined: Vec::new(),
            s4_heads: 0,
            s4_mentions: 0,
            every_attached: Vec::new(),
            eager_attached: Vec::new(),
            saw_r6_class: false,
            saw_s3_reg: false,
            saw_on_load: false,
            stmt_opaque: false,
            opaque_top_level_spans: Vec::new(),
            superassign_formals: index::InterveningFormals::default(),
            superassign_writes: index::SuperassignmentWrites::default(),
        };

        let root_ctx = Pass1Ctx {
            fn_depth: 0,
            in_assign_target: false,
            in_assign_operand: false,
            in_dollar_arg: false,
            in_top_stmt_chain: true,
        };
        ry_core::stack::grow(|| {
            for stmt in stmts {
                walker.stmt_opaque = false;
                walker.stmt_may_mask_s4 = false;
                walker.walk_stmt(stmt, root_ctx, 1);
                if walker.stmt_opaque {
                    let span = crate::infer::vacuous::stmt_span(stmt);
                    walker.opaque_top_level_spans.push((span.start, span.end));
                }
                if walker.stmt_may_mask_s4 {
                    walker.s4_mask_stmts.push(stmt);
                }
            }
        });

        let Pass1Walker {
            file_box_masks_return,
            has_escaped_op,
            has_escaped_slot,
            may_install_bindings,
            top_assigns,
            call_sites,
            declared_known_vars,
            s4_calls,
            s4_mask_stmts,
            mut rebound,
            literal_names,
            global_literals,
            global_writes,
            global_values,
            outward,
            r6_uses,
            s4_defined,
            s4_heads,
            s4_mentions,
            every_attached,
            eager_attached,
            saw_r6_class,
            saw_s3_reg,
            saw_on_load,
            opaque_top_level_spans,
            superassign_writes,
            ..
        } = walker;

        self.file_box_masks_return = file_box_masks_return;
        {
            let table = Arc::make_mut(&mut self.fn_table);
            if has_escaped_op {
                table.has_escaped_operator_names = true;
            }
            if has_escaped_slot {
                table.has_escaped_slot_names = true;
            }
            if may_install_bindings {
                table.may_install_bindings = true;
            }
            if table.call_sites.is_empty() {
                table.call_sites = call_sites;
            } else {
                for (name, sites) in call_sites {
                    table.call_sites.entry(name).or_default().extend(sites);
                }
            }
            for declared in declared_known_vars {
                table.note_bound_name(&declared);
                table.known_vars.insert(declared);
            }
            if s4_mask_stmts.into_iter().any(masks_s4_registration) {
                table.functions.s4_mut().mark_all_incomplete();
            }
            if !opaque_top_level_spans.is_empty() {
                table.unproven_top_level = true;
                table
                    .opaque_top_level_spans
                    .entry(self.path.clone())
                    .or_default()
                    .extend(opaque_top_level_spans);
            }
            if !superassign_writes.names.is_empty() {
                table.superassigned.extend(superassign_writes.names);
            }
        }
        for (bare, args) in s4_calls {
            self.collect_s4_call(bare, args);
        }

        // `a <- b <- value` (also `=`, and `->` once lowered) binds every
        // target to the innermost value. R binds `b` first; record the outer
        // target last so it names a literal bound twice, as before.
        for (target, value) in top_assigns {
            if let Expr::BinOp {
                op: BinOpKind::Assign,
                ..
            } = value
            {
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
            } else {
                self.collect_fns_assign(target, value);
            }
        }

        // Hooks run after every file is sourced. Their bindings register the
        // name only: rlang's hooks run only if `.onLoad()` calls
        // `run_on_load()`, so ry does not model their values.
        if saw_on_load {
            let promise = Expr::Unknown(Span::default());
            for (target, value) in load_hook_assignments(stmts) {
                self.register_binding(target, value.unwrap_or(&promise));
            }
        }

        // Finalize capture-write inventory now that `table.functions` has every
        // function recorded from `top_assigns`.
        for (name, spans) in &literal_names {
            if outward.may_write(name) || global_writes.opaque {
                rebound.extend(spans.iter().copied());
            }
        }
        {
            let table = Arc::make_mut(&mut self.fn_table);
            for (name, spans) in literal_names {
                for span in spans {
                    if !global_literals.contains(&span) {
                        continue;
                    }
                    let key = (self.path.clone(), span.start, span.end);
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

        if saw_r6_class {
            self.collect_r6_generators(stmts);
        }
        self.finish_r6_name_uses(r6_uses);
        self.collect_r6_installers(stmts);
        self.finish_s4_classes(stmts, &s4_defined, s4_heads, s4_mentions);
        self.collect_s7_operators_with_attachments(stmts, every_attached.clone());
        if saw_s3_reg {
            let mut registered = FxSet::default();
            s3_registrations(stmts, &mut registered);
            if !registered.is_empty() {
                Arc::make_mut(&mut self.fn_table)
                    .registered_s3_methods
                    .extend(registered);
            }
        }
        (every_attached, eager_attached)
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
                    || self
                        .typeshed
                        .split_s3_method_name(semantic_name)
                        .is_some_and(|(generic, _)| {
                            crate::semantic_lists::is_group_generic(&generic)
                        }) =>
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
            let looks_like_s3 = self
                .typeshed
                .split_s3_method_name(semantic_name)
                .or_else(|| {
                    split_s3_operator_method_name(semantic_name)
                        .map(|(generic, class)| (generic.to_string(), class))
                })
                .filter(|(generic, _)| {
                    crate::semantic_lists::is_group_generic(generic)
                        || crate::semantic_lists::OPERATORS.contains(&generic.as_str())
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
        let previous_path_arc =
            std::mem::replace(&mut self.path_arc, Arc::from(function.source_path.as_str()));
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
                let prev_non_ident = self.non_ident_start_external_or_import;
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
                    prev_non_ident,
                );
                self.non_ident_start_external_or_import = self
                    .external_bindings
                    .iter()
                    .chain(self.imported_from.keys())
                    .any(|name| starts_with_non_ident_byte(name));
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
        self.path_arc = previous_path_arc;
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
            prev_non_ident,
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
            self.non_ident_start_external_or_import = prev_non_ident;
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

/// Pins the traversal policies of the collection walkers at the
/// behavior level: which subtrees each analysis enters, and which leaf
/// positions their enclosing construct classifies. The
/// `first_parameter_use` family stays hand-rolled; its pins document the
/// evaluation-order and branch semantics that keep it off the shared
/// walker.
#[cfg(test)]
mod collect_walker_tests {
    use super::*;

    fn parse_stmts(src: &str) -> Vec<Stmt> {
        crate::tests::parse_file("collect_walker_test.R", src).stmts
    }

    fn parameter_uses(src: &str, parameter: &str) -> ParameterUses {
        let mut uses = ParameterUses::default();
        for statement in &parse_stmts(src) {
            collect_parameter_uses_in_stmt(
                statement,
                parameter,
                &BTreeMap::new(),
                &mut uses,
                false,
            );
        }
        uses
    }

    fn first_use(src: &str, parameter: &str) -> Option<FirstParameterUse> {
        parse_stmts(src).iter().find_map(|statement| {
            first_parameter_use_in_stmt(statement, parameter, None, &[], &BTreeMap::new())
        })
    }

    fn collect(src: &str) -> Checker {
        let file = crate::tests::parse_file("collect_walker_test.R", src);
        let mut checker = Checker::new("collect_walker_test.R");
        checker.collect_file_fns(&file);
        checker
    }

    #[test]
    fn identity_lookup_shares_live_entries_and_keeps_replaced_literals() {
        let src = "setMethod(\"show\", \"Person\", function(object) object)\n\
                   f <- function(x) 1L\n\
                   f <- function(y) 2L\n";
        let checker = collect(src);
        let functions = &checker.fn_table.functions;
        let method = &functions["__s4__show__Person"];
        assert_eq!(functions.get(&method.id()).unwrap().params, method.params);
        let Stmt::Assign {
            value: Expr::Function { span, .. },
            ..
        } = &parse_stmts(src)[1]
        else {
            panic!("expected a function assignment");
        };
        let replaced = FunctionId::new("collect_walker_test.R", *span);
        assert!(!functions.is_live(&replaced));
        assert_eq!(functions.get(&replaced).unwrap().params[0].name, "x");
        assert_eq!(functions["f"].params[0].name, "y");
    }

    #[test]
    fn unannotated_collection_does_not_build_helper_effect_summaries() {
        let statements = parse_stmts("f <- function() { g <<- 1L }");
        let mut checker = Checker::new("lazy-effect.R");
        checker.collect_fns(&statements);
        let function = &checker.fn_table.functions["f"];
        assert!(function.outward_writes.get().is_none());
        assert!(function.outward_writes().names.contains("g"));
        assert!(function.outward_writes.get().is_some());
    }

    #[test]
    fn capture_actuals_follow_specific_formals() {
        for call in [
            "delayedAssign('held', p)",
            "base::delayedAssign(value=p, x='held')",
            "base:::delayedAssign(val=p, x='held')",
            "base::substitute(env=list(), expr=p)",
            "substitute(en=list(), ex=p)",
            "rlang::enquos(p, .named=FALSE)",
            "rlang::enquos(tag=p, .named=FALSE)",
            "rlang::enquo(p, ...)",
            "rlang::enquo(..., p)",
            "rlang::enquo(ar=p, ...)",
            "rlang::enquo(arg=p, ...)",
            r"rlang::enquo(`\x61rg`=p)",
            "delayedAssign(x='held', value=p, ...)",
        ] {
            let checker = collect(&format!("f <- function(p) {call}"));
            let param = &checker.fn_table.functions["f"].params[0];
            assert!(param.quoting && param.defused, "{call}: {param:?}");
            assert_eq!(
                parameter_uses(call, "p"),
                ParameterUses {
                    defused: true,
                    normal: false
                },
                "{call}"
            );
            assert_eq!(
                first_use(call, "p"),
                Some(FirstParameterUse::Defused),
                "{call}"
            );
        }
        for call in [
            "delayedAssign(p, 1L)",
            "delayedAssign('held', p, ...)",
            "delayedAssign('held', val=p, ...)",
            "base::delayedAssign('held', 1L, eval.env=p)",
            r"base::delayedAssign('held', 1L, `\x65val.env`=p)",
            "base::delayedAssign('held', 1L, assign.env=p)",
            "base::delayedAssign('held', 1L, p)",
            "substitute(expr=foo, env=p)",
            "base::substitute(en=p, ex=foo)",
            "substitute(e=p)",
            "substitute(expr=p, expr=p)",
            "rlang::enquos(.named=p)",
            "rlang::enquos(.ignore_empty=p)",
            "base::substitute(expr=p, env=p)",
            "base::substitute(env=p, expr=p)",
        ] {
            let checker = collect(&format!("f <- function(p) {call}"));
            let param = &checker.fn_table.functions["f"].params[0];
            assert!(!param.quoting && !param.defused, "{call}: {param:?}");
            assert!(parameter_uses(call, "p").normal, "{call}");
            assert_eq!(
                first_use(call, "p"),
                Some(FirstParameterUse::Normal),
                "{call}"
            );
        }
    }

    /// A closure has its own formals: a same-named formal shadows the
    /// parameter, so uses in that body belong to the inner scope and
    /// count for neither flag. A nested function that does NOT re-declare
    /// the name still reads the enclosing formal.
    #[test]
    fn parameter_uses_skip_shadowing_closures_only() {
        assert_eq!(
            parameter_uses("function(p) p", "p"),
            ParameterUses {
                defused: false,
                normal: false
            }
        );
        assert_eq!(
            parameter_uses("function(q) p", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
        assert_eq!(
            parameter_uses("function(q) { function(p) p; 0 }", "p"),
            ParameterUses {
                defused: false,
                normal: false
            }
        );
        assert_eq!(
            parameter_uses("function(q) { function(r) p; 0 }", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
    }

    /// R never evaluates the left-hand side of a plain `name <- value`
    /// binding, so re-binding the parameter is not a use. A complex
    /// target's substructure IS evaluated (`arr[p] <- v` computes `arr`
    /// and `p`), so the subscript counts.
    #[test]
    fn parameter_uses_rebinding_is_not_a_use_complex_targets_are() {
        assert_eq!(
            parameter_uses("p <- 1", "p"),
            ParameterUses {
                defused: false,
                normal: false
            }
        );
        assert_eq!(
            parameter_uses("arr[p] <- 1", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
    }

    /// A `for` loop that re-binds the parameter name counts as an
    /// ordinary use, and so does reading it in the iterator; both keep
    /// the parameter out of defused-only treatment.
    #[test]
    fn parameter_uses_for_loop_binding_and_iterator_are_normal() {
        assert_eq!(
            parameter_uses("for (p in xs) 0", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
        assert_eq!(
            parameter_uses("for (i in p) 0", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
    }

    /// Direct symbol arguments are classified by their call: a defusing
    /// call records a defused use (and not a normal one), `missing(p)`
    /// records neither because it only inspects whether a promise was
    /// supplied, an ordinary call records a normal use, and a non-symbol
    /// argument (`substitute(p + 1)`) is walked normally.
    #[test]
    fn parameter_uses_defusing_and_missing_classify_direct_arguments() {
        assert_eq!(
            parameter_uses("substitute(p)", "p"),
            ParameterUses {
                defused: true,
                normal: false
            }
        );
        assert_eq!(
            parameter_uses("missing(p)", "p"),
            ParameterUses {
                defused: false,
                normal: false
            }
        );
        assert_eq!(
            parameter_uses("print(p)", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
        assert_eq!(
            parameter_uses("substitute(p + 1)", "p"),
            ParameterUses {
                defused: false,
                normal: true
            }
        );
    }

    #[test]
    fn first_parameter_use_skips_missing_probes() {
        assert_eq!(first_use("missing(p)", "p"), None);
        assert_eq!(
            first_use("if (missing(p)) stop(); substitute(p)", "p"),
            Some(FirstParameterUse::Defused)
        );
        assert_eq!(
            first_use("if (missing(p)) stop(); print(p)", "p"),
            Some(FirstParameterUse::Normal)
        );
        assert_eq!(
            first_use("missing(p + 1)", "p"),
            Some(FirstParameterUse::Normal)
        );
    }

    /// `$` field subscripts and control-flow tests stay in the walk: the
    /// field is a synthesized identifier node in the visited tree, and
    /// an `if`/`while` condition reads the promise like any other
    /// expression position.
    #[test]
    fn parameter_uses_walk_dollar_fields_and_control_tests() {
        assert!(parameter_uses("x$p", "p").normal);
        assert!(parameter_uses("if (p) 1", "p").normal);
        assert!(parameter_uses("while (p) 1", "p").normal);
    }

    /// R evaluates the right-hand side before the target substructure of
    /// a complex assignment (R-lang, "Complex assignments"), so
    /// `arr[p] <- substitute(p)` reports the value side's Defused even
    /// though the target appears first in the source. A walker that
    /// descends target-first would answer Normal here.
    #[test]
    fn first_use_prefers_the_value_side_of_complex_assignments() {
        assert_eq!(
            first_use("arr[p] <- substitute(p)", "p"),
            Some(FirstParameterUse::Defused)
        );
    }

    /// `conservative_branch_use` walks both branches past their first
    /// hits: a Normal use in either branch dominates a Defused use in
    /// the other, because the analysis cannot know which branch runs. An
    /// early-exit walker would stop at the then-branch's Defused.
    #[test]
    fn first_use_normal_dominates_across_branches() {
        assert_eq!(
            first_use("if (c) substitute(p) else print(p)", "p"),
            Some(FirstParameterUse::Normal)
        );
        assert_eq!(
            first_use("if (c) substitute(p) else bquote(p)", "p"),
            Some(FirstParameterUse::Defused)
        );
        // A missing else branch contributes nothing, so a Defused
        // then-branch stands.
        assert_eq!(
            first_use("if (c) substitute(p)", "p"),
            Some(FirstParameterUse::Defused)
        );
    }

    /// A `for` loop's variable re-binding is checked strictly between
    /// the iterator walk and the body walk: the iterator's use wins over
    /// the re-binding, and the re-binding (a Normal use) wins over a
    /// defusing use inside the body.
    #[test]
    fn first_use_orders_iterator_rebinding_body() {
        assert_eq!(
            first_use("for (i in p) substitute(p)", "p"),
            Some(FirstParameterUse::Normal)
        );
        assert_eq!(
            first_use("for (p in i) substitute(p)", "p"),
            Some(FirstParameterUse::Normal)
        );
    }

    /// A bare `{{ p }}` embrace (rlang-style pronoun forwarding, as in
    /// `mean({{ var }})`) is the first use and is defused.
    /// Function-definition statements never contribute a use at all,
    /// shadowing or not — unlike the `collect_parameter_uses` policy,
    /// which enters a non-shadowing body.
    #[test]
    fn first_use_embraced_symbol_is_defused_function_defs_never_count() {
        assert_eq!(
            first_use("mean({ { p } })", "p"),
            Some(FirstParameterUse::Defused)
        );
        assert_eq!(first_use("function(q) p", "p"), None);
    }

    /// The declared-globals scan covers every position R evaluates:
    /// `if` conditions, `for` iterators, and nested function bodies all
    /// contribute call sites, so the per-file call-site index sees calls
    /// that the statement-level definition traversal skips.
    #[test]
    fn declared_globals_records_calls_in_tests_and_fn_bodies() {
        let checker = collect("if (cond_fn()) branch_fn()");
        assert!(checker.fn_table.call_sites.contains_key("cond_fn"));
        assert!(checker.fn_table.call_sites.contains_key("branch_fn"));
        let checker = collect("for (i in iter_fn()) body_fn()");
        assert!(checker.fn_table.call_sites.contains_key("iter_fn"));
        assert!(checker.fn_table.call_sites.contains_key("body_fn"));
        let checker = collect("h <- function() inner_fn()");
        assert!(checker.fn_table.call_sites.contains_key("inner_fn"));
    }

    /// `globalVariables(...)` strings and namespace-targeted
    /// `assign(..., envir = asNamespace(...))` declare known variables;
    /// an `assign` into any other environment does not.
    #[test]
    fn declared_globals_declare_only_namespace_targets() {
        let checker = collect("globalVariables(c(\"gv_one\", \"gv_two\"))");
        assert!(checker.fn_table.known_vars.contains("gv_one"));
        assert!(checker.fn_table.known_vars.contains("gv_two"));
        let checker = collect("assign(\"ns_var\", 1, envir = asNamespace(\"pkg\"))");
        assert!(checker.fn_table.known_vars.contains("ns_var"));
        let checker = collect("assign(\"global_var\", 1, envir = globalenv())");
        assert!(!checker.fn_table.known_vars.contains("global_var"));
    }

    /// Function definitions are collected wherever a binding statement
    /// can appear — `if` branches (taken or not, and `else` branches)
    /// and `for`/`while` bodies — while a definition in expression
    /// position has no binding statement and records nothing: neither a
    /// bare definition statement nor a function literal passed as an
    /// argument.
    #[test]
    fn fn_definitions_collected_from_branch_and_loop_bodies() {
        let checker = collect("if (c) { taken <- function() 1 } else { skipped <- function() 2 }");
        assert!(checker.fn_table.functions.binds("taken"));
        assert!(checker.fn_table.functions.binds("skipped"));
        let checker = collect("for (i in xs) { loop_fn <- function() 1 }");
        assert!(checker.fn_table.functions.binds("loop_fn"));
        let checker = collect("while (c) { while_fn <- function() 1 }");
        assert!(checker.fn_table.functions.binds("while_fn"));
        let checker = collect("function() 1");
        assert!(checker.fn_table.functions.names().next().is_none());
        let checker = collect("out <- lapply(xs, function() 1)");
        assert!(!checker.fn_table.functions.binds("out"));
        // The callback skips Expr nodes, so a block-valued condition's
        // statements are never visited and contribute no definitions.
        // (`control_tests: false` only spares the walker those visits;
        // the callback's skip is the load-bearing rule, and this pin
        // fails if it is relaxed.)
        let checker = collect("if ({ fn_in_cond <- function() 1 }) 1");
        assert!(!checker.fn_table.functions.binds("fn_in_cond"));
    }

    /// Nested definitions record under the mangled `<outer>$<inner>`
    /// name at every nesting level, including inside `if` within a
    /// function body; a literal in expression position (an `lapply`
    /// argument) has no binding and records no mangled entry.
    #[test]
    fn nested_definitions_are_mangled_per_level() {
        let checker = collect(
            "outer <- function() {
  inner <- function() { deepest <- function() 1; 2 }
  3
}",
        );
        assert!(checker.fn_table.functions.binds("outer"));
        assert!(checker.fn_table.functions.binds("outer$inner"));
        assert!(checker.fn_table.functions.binds("outer$inner$deepest"));
        let checker = collect("f <- function() { if (c) { branched <- function() 1 } }");
        assert!(checker.fn_table.functions.binds("f$branched"));
        let checker = collect("f <- function() lapply(xs, function(q) q)");
        assert_eq!(checker.fn_table.functions.len(), 1);
        assert!(checker.fn_table.functions.binds("f"));
    }
}
