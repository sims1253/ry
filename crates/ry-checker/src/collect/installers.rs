//! Target-frame summary for binding installers (`list2env`, `assign`, `load`,
//! `source`, `sys.source`, `eval`, `evalq`, `eval.parent`, ...) used to gate
//! R6 generator trust (#978).
//!
//! Instead of a project-wide boolean that turns off R6 checks whenever any
//! installer appears anywhere in the package, each installer call is classified
//! by the frame its target environment reaches:
//! - [`InstallerTarget::Fresh`]: `new.env()`, `list()`, `list2env(x)` without
//!   `envir` — cannot reach any existing frame.
//! - [`InstallerTarget::OwnFrame`]: `environment()`, or omitted `envir` when
//!   the installer defaults to its caller's frame.
//! - [`InstallerTarget::CallerFrame`]: `parent.frame()`, `sys.frame(-1)`,
//!   `eval.parent(..., n = 1)` — writes into the enclosing function's caller.
//! - [`InstallerTarget::GlobalEnv`] / [`InstallerTarget::Namespace`]:
//!   `globalenv()`, `.GlobalEnv`, `topenv()`, `asNamespace(...)` — reaches the
//!   top-level / package namespace frame.
//! - [`InstallerTarget::AnyFrame`]: unknown target, `eval(parse(...))`, or an
//!   installer referenced as a value — conservatively disables R6 trust.

use super::r6::R6NameUses;
use super::*;

/// Which frame(s) a binding installer call or environment accessor may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InstallerTarget {
    /// Fresh environment/list (`new.env()`, `list()`, `list2env(x)` without `envir`).
    Fresh,
    /// Current evaluation frame (`environment()`, omitted `envir` for own-frame installers).
    OwnFrame,
    /// Immediate caller's frame (`parent.frame()`, `parent.frame(1)`, `sys.frame(-1)`).
    CallerFrame,
    /// Global environment (`globalenv()`, `.GlobalEnv`, `pos = 1`, `source(..., local = FALSE)`).
    GlobalEnv,
    /// Package namespace / `topenv()` (`topenv()`, `asNamespace(...)`, `getNamespace(...)`).
    Namespace,
    /// Unknown target: conservatively treated as able to reach any frame.
    AnyFrame,
}

/// Per-function binding-installer effects collected from a named function definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FnInstallerEffects {
    /// Writes into this function's own frame (`OwnFrame`, or a nested helper's `CallerFrame`).
    pub(crate) writes_own_frame: bool,
    /// Writes into this function's immediate caller's frame (`CallerFrame`).
    pub(crate) writes_caller_frame: bool,
    /// Writes into the global/namespace frame (`GlobalEnv` or `Namespace`).
    pub(crate) writes_top_level: bool,
    /// Project-local function names directly called by this function.
    pub(crate) callees: FxSet<String>,
}

impl FnInstallerEffects {
    fn extend(&mut self, other: &Self) {
        self.writes_own_frame |= other.writes_own_frame;
        self.writes_caller_frame |= other.writes_caller_frame;
        self.writes_top_level |= other.writes_top_level;
        self.callees.extend(other.callees.iter().cloned());
    }
}

/// Project-wide summary of binding installers and call edges relevant to R6 trust.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallerInventory {
    /// True if any installer call or environment accessor was seen anywhere.
    pub(crate) has_any_installer: bool,
    /// True if any installer has an unknown target (`AnyFrame`), conservatively
    /// disabling R6 generator trust project-wide.
    pub(crate) any_frame: bool,
    /// True if top-level code directly runs an installer that can reach the
    /// top-level / namespace frame.
    pub(crate) top_level_writes_top: bool,
    /// Function names called directly from top-level code.
    pub(crate) top_level_calls: FxSet<String>,
    /// String literals seen in the project, used to detect functions invoked by
    /// string name (e.g. `lapply(1L, "configure")`).
    pub(crate) string_refs: FxSet<String>,
    /// Per-function installer effects keyed by bare semantic function name.
    pub(crate) fn_effects: FxMap<String, FnInstallerEffects>,
}

/// Fingerprint of installer facts for incremental re-emission in `Project`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallerFingerprint {
    top_level_tainted: bool,
    any_frame: bool,
    has_any_installer: bool,
    caller_frame_fns: Vec<String>,
    top_level_writing_fns: Vec<String>,
}

/// Environment-target and quoting helper names whose bare spelling target
/// classification trusts only when no project binding masks them.
pub(crate) const INSTALLER_TARGET_HELPERS: &[&str] = &[
    "new.env",
    "environment",
    "parent.frame",
    "sys.frame",
    "emptyenv",
    "baseenv",
    "quote",
    "current_env",
    "caller_env",
    "global_env",
    "ns_env",
    "new_environment",
    "env",
    "empty_env",
    "base_env",
];

impl InstallerInventory {
    pub(crate) fn extend(&mut self, other: &Self) {
        self.has_any_installer |= other.has_any_installer;
        self.any_frame |= other.any_frame;
        self.top_level_writes_top |= other.top_level_writes_top;
        self.top_level_calls
            .extend(other.top_level_calls.iter().cloned());
        self.string_refs.extend(other.string_refs.iter().cloned());
        for (name, effects) in &other.fn_effects {
            self.fn_effects
                .entry(name.clone())
                .or_default()
                .extend(effects);
        }
    }

    /// Whether an installer that can reach the top-level / namespace frame runs
    /// at load time (at top level, in `.onLoad`, or in a function called
    /// transitively from them, including S3 method dispatch), or any
    /// unknown-target / escaped installer exists.
    pub(crate) fn top_level_tainted(&self, uses: &FxMap<String, R6NameUses>) -> bool {
        if self.any_frame || self.top_level_writes_top {
            return true;
        }
        let top_level_writers = self.top_level_reaching_fns();
        // If a function that installs into `parent.frame()` or reaches the
        // namespace/global frame escapes as a value (referenced outside call
        // position, e.g. `lapply(1L, configure)` or `lapply(1L, "configure")`),
        // any indirect call could invoke it.
        if self.any_installer_fn_escaped(uses, &top_level_writers) {
            return true;
        }
        // A direct top-level call to a `CallerFrame` installer (or an S3 method
        // whose generic is called directly at top level) writes into the
        // top-level / namespace frame itself.
        if self.fn_effects.iter().any(|(name, effects)| {
            effects.writes_caller_frame
                && (self.top_level_calls.contains(name)
                    || s3_generic_in_set(name, &self.top_level_calls))
        }) {
            return true;
        }
        // Transitive reachability from top-level calls and `.onLoad` (which R
        // runs while the package namespace is still unlocked), including S3
        // methods dispatched by any reachable generic.
        let mut visited: FxSet<&str> = FxSet::default();
        let mut queue: Vec<&str> = self.top_level_calls.iter().map(String::as_str).collect();
        queue.push(".onLoad");
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            if top_level_writers.contains(name) {
                return true;
            }
            if let Some(effects) = self.fn_effects.get(name) {
                for callee in &effects.callees {
                    queue.push(callee.as_str());
                }
            }
        }
        // Check if any S3 method that reaches top-level has its generic in the
        // set of load-time reachable callees (e.g. `print(x)` -> `print.trigger`).
        top_level_writers
            .iter()
            .any(|name| s3_generic_in_str_set(name, &visited))
    }

    /// Compute the exact set of functions that directly or transitively write
    /// to the global/namespace frame in O(V + E) using reverse call edges.
    fn top_level_reaching_fns(&self) -> FxSet<&str> {
        let mut reverse_edges: FxMap<&str, Vec<&str>> = FxMap::default();
        let mut queue: Vec<&str> = Vec::new();
        for (caller, effects) in &self.fn_effects {
            if effects.writes_top_level {
                queue.push(caller.as_str());
            }
            for callee in &effects.callees {
                reverse_edges
                    .entry(callee.as_str())
                    .or_default()
                    .push(caller.as_str());
            }
        }
        let mut visited: FxSet<&str> = FxSet::default();
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            if let Some(callers) = reverse_edges.get(name) {
                for caller in callers {
                    queue.push(caller);
                }
            }
        }
        visited
    }

    /// Whether a function that writes to `parent.frame()` or transitively
    /// reaches the namespace/global frame is referenced outside direct call
    /// position (e.g. passed as a callback, aliased, or named as a string in
    /// `lapply(1L, "configure")`).
    fn any_installer_fn_escaped(
        &self,
        uses: &FxMap<String, R6NameUses>,
        top_level_writers: &FxSet<&str>,
    ) -> bool {
        self.fn_effects.iter().any(|(name, effects)| {
            (effects.writes_caller_frame || top_level_writers.contains(name.as_str()))
                && (uses
                    .get(name)
                    .is_some_and(|use_info| use_info.reads > use_info.call_reads)
                    || self.string_refs.contains(name))
        })
    }

    /// Whether `callee` transitively calls any function with `writes_top_level`.
    pub(crate) fn reaches_top_level(&self, start: &str) -> bool {
        let mut visited: FxSet<&str> = FxSet::default();
        let mut queue: Vec<&str> = vec![start];
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            let Some(effects) = self.fn_effects.get(name) else {
                continue;
            };
            if effects.writes_top_level {
                return true;
            }
            for callee in &effects.callees {
                queue.push(callee.as_str());
            }
        }
        false
    }

    /// Whether a binding installer can reach the evaluation frame of
    /// `function(params) body`.
    pub(crate) fn frame_is_tainted(
        &self,
        params: &[Param],
        body: &[Stmt],
        source_package: Option<&str>,
        in_package: bool,
    ) -> bool {
        let mut local = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut string_refs = FxSet::default();
        let mut ctx = FrameScanContext {
            source_package,
            effects: &mut local,
            any_frame: &mut any_frame,
            has_any: &mut has_any,
            string_refs: &mut string_refs,
            nested_depth: 0,
        };
        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            ctx.scan_expr(default);
        }
        ctx.scan_stmts(body);

        if any_frame || local.writes_own_frame {
            return true;
        }
        // In a non-package script, `.GlobalEnv` stays writable at runtime, so a
        // function that writes to `.GlobalEnv` (directly or through callees)
        // can overwrite a top-level generator before reading it.
        if !in_package && local.writes_top_level {
            return true;
        }
        for callee in &local.callees {
            if self
                .fn_effects
                .get(callee)
                .is_some_and(|effects| effects.writes_caller_frame)
            {
                return true;
            }
            if !in_package && self.reaches_top_level(callee) {
                return true;
            }
        }
        false
    }

    pub(crate) fn fingerprint(&self, uses: &FxMap<String, R6NameUses>) -> InstallerFingerprint {
        let mut caller_frame_fns: Vec<String> = self
            .fn_effects
            .iter()
            .filter(|(_, effects)| effects.writes_caller_frame)
            .map(|(name, _)| name.clone())
            .collect();
        caller_frame_fns.sort();
        let mut top_level_writing_fns: Vec<String> = self
            .top_level_reaching_fns()
            .into_iter()
            .map(str::to_string)
            .collect();
        top_level_writing_fns.sort();
        InstallerFingerprint {
            top_level_tainted: self.top_level_tainted(uses),
            any_frame: self.any_frame,
            has_any_installer: self.has_any_installer,
            caller_frame_fns,
            top_level_writing_fns,
        }
    }
}

/// Collect binding-installer target-frame facts from one file's AST.
pub(super) fn collect_file_installers(
    stmts: &[Stmt],
    source_package: Option<&str>,
) -> InstallerInventory {
    let mut inventory = InstallerInventory::default();
    let mut ctx = TopLevelScanContext {
        source_package,
        inventory: &mut inventory,
    };
    ctx.scan_stmts(stmts);
    inventory
}

struct TopLevelScanContext<'a> {
    source_package: Option<&'a str>,
    inventory: &'a mut InstallerInventory,
}

impl TopLevelScanContext<'_> {
    fn note_target(&mut self, target: InstallerTarget) {
        self.inventory.has_any_installer = true;
        match target {
            InstallerTarget::Fresh => {}
            InstallerTarget::OwnFrame
            | InstallerTarget::CallerFrame
            | InstallerTarget::GlobalEnv
            | InstallerTarget::Namespace => {
                self.inventory.top_level_writes_top = true;
            }
            InstallerTarget::AnyFrame => {
                self.inventory.any_frame = true;
            }
        }
    }

    fn note_callee(&mut self, callee: &str) {
        if let Some(local_name) = project_callee_name(callee, self.source_package) {
            self.inventory.top_level_calls.insert(local_name);
        }
    }

    fn scan_named_function(&mut self, name: &str, params: &[Param], body: &[Stmt]) {
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut ctx = FrameScanContext {
            source_package: self.source_package,
            effects: &mut effects,
            any_frame: &mut any_frame,
            has_any: &mut has_any,
            string_refs: &mut self.inventory.string_refs,
            nested_depth: 0,
        };
        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            ctx.scan_expr(default);
        }
        ctx.scan_stmts(body);
        self.inventory.has_any_installer |= has_any;
        self.inventory.any_frame |= any_frame;
        self.inventory
            .fn_effects
            .entry(semantic_argument_name(name).to_string())
            .or_default()
            .extend(&effects);
    }

    fn scan_anonymous_function(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        immediately_invoked: bool,
    ) {
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut ctx = FrameScanContext {
            source_package: self.source_package,
            effects: &mut effects,
            any_frame: &mut any_frame,
            has_any: &mut has_any,
            string_refs: &mut self.inventory.string_refs,
            nested_depth: 0,
        };
        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            ctx.scan_expr(default);
        }
        ctx.scan_stmts(body);
        self.inventory.has_any_installer |= has_any;
        self.inventory.any_frame |= any_frame;
        if effects.writes_top_level {
            self.inventory.top_level_writes_top = true;
        }
        if effects.writes_caller_frame {
            if immediately_invoked {
                self.inventory.top_level_writes_top = true;
            } else {
                // An anonymous closure that writes to `parent.frame()` can
                // escape (e.g. `setter <- local(function() list2env(..., parent.frame()))`)
                // and later be invoked in any frame.
                self.inventory.any_frame = true;
            }
        }
        self.inventory.top_level_calls.extend(effects.callees);
    }

    fn scan_stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            self.scan_stmt(stmt);
        }
    }

    fn scan_stmt(&mut self, stmt: &Stmt) {
        ry_core::stack::grow(|| self.scan_stmt_inner(stmt));
    }

    fn scan_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Assign { target, value, .. } => {
                // Handle chained assignments `a <- b <- function(...) ...`.
                let mut targets = vec![target];
                let mut rhs = value;
                while let Expr::BinOp {
                    op: BinOpKind::Assign,
                    lhs,
                    rhs: inner_rhs,
                    ..
                } = rhs
                {
                    targets.push(lhs);
                    rhs = inner_rhs;
                }
                if let Expr::Function { params, body, .. } = rhs {
                    let mut bound_named = false;
                    let mut has_indirect_target = false;
                    for target in targets {
                        if let Some(name) = binding_name(target) {
                            self.scan_named_function(name, params, body);
                            bound_named = true;
                        } else {
                            has_indirect_target = true;
                            self.scan_expr(target);
                        }
                    }
                    if !bound_named || has_indirect_target {
                        self.scan_anonymous_function(params, body, false);
                    }
                } else {
                    for target in targets {
                        if binding_name(target).is_none() {
                            self.scan_expr(target);
                        }
                    }
                    self.scan_expr(rhs);
                }
            }
            Stmt::FunctionDef { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.scan_expr(expr);
                }
            }
            Stmt::Expr(expr) => self.scan_expr(expr),
            Stmt::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_stmts(then);
                if let Some(else_) = else_ {
                    self.scan_stmts(else_);
                }
            }
            Stmt::For { iter, body, .. } => {
                self.scan_expr(iter);
                self.scan_stmts(body);
            }
            Stmt::While { cond, body, .. } => {
                self.scan_expr(cond);
                self.scan_stmts(body);
            }
        }
    }

    fn scan_expr(&mut self, expr: &Expr) {
        ry_core::stack::grow(|| self.scan_expr_inner(expr));
    }

    fn scan_expr_inner(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident { name, .. } => {
                if let Some(target) = classify_value_ident(name) {
                    self.note_target(target);
                }
            }
            Expr::Call { func, args, .. } => self.scan_call_with_args(func, args, args, false),
            Expr::Function { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Expr::BinOp { op, lhs, rhs, .. } => {
                if is_pipe_op(*op)
                    && let Expr::Call { func, args, .. } = rhs.as_ref()
                    && let Expr::Ident { name, .. } = func.as_ref()
                    && (is_any_installer_name(name) || is_do_call(name))
                {
                    self.scan_expr(lhs);
                    let (effective, prepended) = expand_piped_args(*op, lhs, args);
                    self.scan_call_with_args(func, &effective, args, prepended);
                    return;
                }
                if matches!(op, BinOpKind::Assign | BinOpKind::SuperAssign) {
                    if let Expr::Function { params, body, .. } = rhs.as_ref()
                        && *op == BinOpKind::Assign
                        && let Some(name) = binding_name(lhs)
                    {
                        self.scan_named_function(name, params, body);
                        return;
                    }
                    if binding_name(lhs).is_none() {
                        self.scan_expr(lhs);
                    }
                } else {
                    self.scan_expr(lhs);
                }
                self.scan_expr(rhs);
            }
            Expr::UnaryOp { expr, .. } => self.scan_expr(expr),
            Expr::Index {
                base, kind, args, ..
            } => {
                self.scan_expr(base);
                if *kind != IndexKind::Dollar {
                    for arg in args {
                        self.scan_expr(&arg.value);
                    }
                }
            }
            Expr::Block { body, .. } => self.scan_stmts(body),
            Expr::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_expr(then);
                if let Some(else_) = else_ {
                    self.scan_expr(else_);
                }
            }
            Expr::String(value, _) => {
                self.inventory.string_refs.insert(value.clone());
            }
            Expr::Integer(..)
            | Expr::Double(..)
            | Expr::Logical(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Missing(..)
            | Expr::Unknown(..) => {}
        }
    }

    fn scan_call_with_args(
        &mut self,
        func: &Expr,
        classify_args: &[Arg],
        raw_args: &[Arg],
        prepended: bool,
    ) {
        if let Expr::Function { params, body, .. } = func {
            self.scan_anonymous_function(params, body, true);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        let Expr::Ident { name, .. } = func else {
            self.scan_expr(func);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        };
        if let Some((target, skip_arg_indices)) = classify_installer_call(name, classify_args) {
            self.note_callee(name);
            self.note_target(target);
            for (raw_index, arg) in raw_args.iter().enumerate() {
                let effective_index = if prepended { raw_index + 1 } else { raw_index };
                if skip_arg_indices.contains(&effective_index) && is_direct_env_accessor(&arg.value)
                {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if is_do_call(name) {
            self.note_callee(name);
            self.scan_do_call(classify_args, raw_args, prepended);
            return;
        }
        if is_readonly_env_consumer(name) {
            self.note_callee(name);
            for arg in raw_args {
                if is_direct_env_accessor(&arg.value) {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if let Some(target) = classify_standalone_accessor_call(name, classify_args) {
            self.note_callee(name);
            self.note_target(target);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        self.note_callee(name);
        for arg in raw_args {
            self.scan_expr(&arg.value);
        }
    }

    fn scan_do_call(&mut self, classify_args: &[Arg], raw_args: &[Arg], prepended: bool) {
        let matched = match_arguments(&["what", "args", "quote", "envir"], classify_args);
        let what_index = matched.arg_for_param(0);
        let envir_index = matched.arg_for_param(3);
        let mut safe_external = false;
        if has_dots_arg(classify_args) {
            self.note_target(InstallerTarget::AnyFrame);
        } else {
            match what_index.map(|index| &classify_args[index].value) {
                Some(Expr::String(s, _)) => {
                    if is_any_installer_name(s) {
                        self.note_target(InstallerTarget::AnyFrame);
                    } else {
                        self.note_callee(s);
                    }
                }
                Some(Expr::Ident { name, .. })
                    if is_safe_external_qualified_callee(name, self.source_package) =>
                {
                    safe_external = true;
                }
                _ => {
                    self.note_target(InstallerTarget::AnyFrame);
                }
            }
            // An explicit `envir` changes the evaluation frame of `what`, so a
            // caller-frame or top-level `envir` propagates through `do.call`.
            if !safe_external && let Some(env_idx) = envir_index {
                let env_target = classify_env_expr(&classify_args[env_idx].value);
                if !matches!(
                    env_target,
                    InstallerTarget::Fresh | InstallerTarget::OwnFrame
                ) {
                    self.note_target(env_target);
                }
            }
        }
        for (raw_index, arg) in raw_args.iter().enumerate() {
            let effective_index = if prepended { raw_index + 1 } else { raw_index };
            if what_index == Some(effective_index)
                && matches!(&arg.value, Expr::String(..) | Expr::Ident { .. })
            {
                continue;
            }
            if envir_index == Some(effective_index) && is_direct_env_accessor(&arg.value) {
                self.scan_env_arg_children(&arg.value);
            } else {
                self.scan_expr(&arg.value);
            }
        }
    }

    /// Walk sub-arguments of an already-classified direct env accessor without
    /// re-triggering the top-level accessor node itself, while preserving any
    /// project call edge if the accessor name is masked.
    fn scan_env_arg_children(&mut self, expr: &Expr) {
        if let Expr::Call { func, args, .. } = expr {
            if let Expr::Ident { name, .. } = func.as_ref() {
                self.note_callee(name);
            }
            for arg in args {
                self.scan_expr(&arg.value);
            }
        }
    }
}

/// Scans a single function body + defaults (and its nested function bodies).
struct FrameScanContext<'a> {
    source_package: Option<&'a str>,
    effects: &'a mut FnInstallerEffects,
    any_frame: &'a mut bool,
    has_any: &'a mut bool,
    string_refs: &'a mut FxSet<String>,
    nested_depth: usize,
}

impl FrameScanContext<'_> {
    fn note_target(&mut self, target: InstallerTarget) {
        *self.has_any = true;
        if self.nested_depth == 0 {
            match target {
                InstallerTarget::Fresh => {}
                InstallerTarget::OwnFrame => self.effects.writes_own_frame = true,
                InstallerTarget::CallerFrame => self.effects.writes_caller_frame = true,
                InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                    self.effects.writes_top_level = true;
                }
                InstallerTarget::AnyFrame => *self.any_frame = true,
            }
        } else {
            // Inside a nested function defined within this function:
            // - `OwnFrame` writes only to the nested function's own frame.
            // - `CallerFrame` can write into this enclosing function's frame
            //   or, if the closure escapes (e.g. returned from a factory), into
            //   whichever frame later invokes it (`any_frame`).
            // - `GlobalEnv`/`Namespace` can reach top-level when called.
            match target {
                InstallerTarget::Fresh | InstallerTarget::OwnFrame => {}
                InstallerTarget::CallerFrame => {
                    self.effects.writes_own_frame = true;
                    *self.any_frame = true;
                }
                InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                    self.effects.writes_top_level = true;
                }
                InstallerTarget::AnyFrame => *self.any_frame = true,
            }
        }
    }

    fn note_callee(&mut self, callee: &str) {
        if let Some(local_name) = project_callee_name(callee, self.source_package) {
            self.effects.callees.insert(local_name);
        }
    }

    fn scan_stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            self.scan_stmt(stmt);
        }
    }

    fn scan_stmt(&mut self, stmt: &Stmt) {
        ry_core::stack::grow(|| self.scan_stmt_inner(stmt));
    }

    fn scan_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Assign { target, value, .. } => {
                if binding_name(target).is_none() {
                    self.scan_expr(target);
                }
                self.scan_expr(value);
            }
            Stmt::FunctionDef { params, body, .. } => {
                self.scan_nested_function(params, body);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.scan_expr(expr);
                }
            }
            Stmt::Expr(expr) => self.scan_expr(expr),
            Stmt::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_stmts(then);
                if let Some(else_) = else_ {
                    self.scan_stmts(else_);
                }
            }
            Stmt::For { iter, body, .. } => {
                self.scan_expr(iter);
                self.scan_stmts(body);
            }
            Stmt::While { cond, body, .. } => {
                self.scan_expr(cond);
                self.scan_stmts(body);
            }
        }
    }

    fn scan_nested_function(&mut self, params: &[Param], body: &[Stmt]) {
        self.nested_depth += 1;
        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            self.scan_expr(default);
        }
        self.scan_stmts(body);
        self.nested_depth -= 1;
    }

    fn scan_expr(&mut self, expr: &Expr) {
        ry_core::stack::grow(|| self.scan_expr_inner(expr));
    }

    fn scan_expr_inner(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident { name, .. } => {
                if let Some(target) = classify_value_ident(name) {
                    self.note_target(target);
                }
            }
            Expr::Call { func, args, .. } => self.scan_call_with_args(func, args, args, false),
            Expr::Function { params, body, .. } => {
                self.scan_nested_function(params, body);
            }
            Expr::BinOp { op, lhs, rhs, .. } => {
                if is_pipe_op(*op)
                    && let Expr::Call { func, args, .. } = rhs.as_ref()
                    && let Expr::Ident { name, .. } = func.as_ref()
                    && (is_any_installer_name(name) || is_do_call(name))
                {
                    self.scan_expr(lhs);
                    let (effective, prepended) = expand_piped_args(*op, lhs, args);
                    self.scan_call_with_args(func, &effective, args, prepended);
                    return;
                }
                if matches!(op, BinOpKind::Assign | BinOpKind::SuperAssign) {
                    if binding_name(lhs).is_none() {
                        self.scan_expr(lhs);
                    }
                } else {
                    self.scan_expr(lhs);
                }
                self.scan_expr(rhs);
            }
            Expr::UnaryOp { expr, .. } => self.scan_expr(expr),
            Expr::Index {
                base, kind, args, ..
            } => {
                self.scan_expr(base);
                if *kind != IndexKind::Dollar {
                    for arg in args {
                        self.scan_expr(&arg.value);
                    }
                }
            }
            Expr::Block { body, .. } => self.scan_stmts(body),
            Expr::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_expr(then);
                if let Some(else_) = else_ {
                    self.scan_expr(else_);
                }
            }
            Expr::String(value, _) => {
                self.string_refs.insert(value.clone());
            }
            Expr::Integer(..)
            | Expr::Double(..)
            | Expr::Logical(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Missing(..)
            | Expr::Unknown(..) => {}
        }
    }

    fn scan_call_with_args(
        &mut self,
        func: &Expr,
        classify_args: &[Arg],
        raw_args: &[Arg],
        prepended: bool,
    ) {
        let Expr::Ident { name, .. } = func else {
            self.scan_expr(func);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        };
        if let Some((target, skip_arg_indices)) = classify_installer_call(name, classify_args) {
            self.note_callee(name);
            self.note_target(target);
            for (raw_index, arg) in raw_args.iter().enumerate() {
                let effective_index = if prepended { raw_index + 1 } else { raw_index };
                if skip_arg_indices.contains(&effective_index) && is_direct_env_accessor(&arg.value)
                {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if is_do_call(name) {
            self.note_callee(name);
            self.scan_do_call(classify_args, raw_args, prepended);
            return;
        }
        if is_readonly_env_consumer(name) {
            self.note_callee(name);
            for arg in raw_args {
                if is_direct_env_accessor(&arg.value) {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if let Some(target) = classify_standalone_accessor_call(name, classify_args) {
            self.note_callee(name);
            self.note_target(target);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        self.note_callee(name);
        for arg in raw_args {
            self.scan_expr(&arg.value);
        }
    }

    fn scan_do_call(&mut self, classify_args: &[Arg], raw_args: &[Arg], prepended: bool) {
        let matched = match_arguments(&["what", "args", "quote", "envir"], classify_args);
        let what_index = matched.arg_for_param(0);
        let envir_index = matched.arg_for_param(3);
        let mut safe_external = false;
        if has_dots_arg(classify_args) {
            self.note_target(InstallerTarget::AnyFrame);
        } else {
            match what_index.map(|index| &classify_args[index].value) {
                Some(Expr::String(s, _)) => {
                    if is_any_installer_name(s) {
                        self.note_target(InstallerTarget::AnyFrame);
                    } else {
                        self.note_callee(s);
                    }
                }
                Some(Expr::Ident { name, .. })
                    if is_safe_external_qualified_callee(name, self.source_package) =>
                {
                    safe_external = true;
                }
                _ => {
                    self.note_target(InstallerTarget::AnyFrame);
                }
            }
            if !safe_external && let Some(env_idx) = envir_index {
                let env_target = classify_env_expr(&classify_args[env_idx].value);
                if !matches!(
                    env_target,
                    InstallerTarget::Fresh | InstallerTarget::OwnFrame
                ) {
                    self.note_target(env_target);
                }
            }
        }
        for (raw_index, arg) in raw_args.iter().enumerate() {
            let effective_index = if prepended { raw_index + 1 } else { raw_index };
            if what_index == Some(effective_index)
                && matches!(&arg.value, Expr::String(..) | Expr::Ident { .. })
            {
                continue;
            }
            if envir_index == Some(effective_index) && is_direct_env_accessor(&arg.value) {
                self.scan_env_arg_children(&arg.value);
            } else {
                self.scan_expr(&arg.value);
            }
        }
    }

    fn scan_env_arg_children(&mut self, expr: &Expr) {
        if let Expr::Call { func, args, .. } = expr {
            if let Expr::Ident { name, .. } = func.as_ref() {
                self.note_callee(name);
            }
            for arg in args {
                self.scan_expr(&arg.value);
            }
        }
    }
}

/// Whether `name` looks like an S3 method (`<generic>.<class>`) whose
/// `<generic>` prefix appears in `generics`.
fn s3_generic_in_set(name: &str, generics: &FxSet<String>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

fn s3_generic_in_str_set(name: &str, generics: &FxSet<&str>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

/// If `callee` can resolve to a project-defined function (unqualified, or
/// qualified with this project's own package), return its bare semantic name.
fn project_callee_name(callee: &str, source_package: Option<&str>) -> Option<String> {
    let semantic = semantic_argument_name(callee);
    match Callee::parse(semantic) {
        Callee::Bare(name) => Some(name.to_string()),
        Callee::Qualified {
            package, member, ..
        } if source_package == Some(package) => Some(member.to_string()),
        Callee::Qualified { .. } => None,
    }
}

fn is_safe_external_qualified_callee(callee: &str, source_package: Option<&str>) -> bool {
    let semantic = semantic_argument_name(callee);
    matches!(
        Callee::parse(semantic),
        Callee::Qualified { package, .. } if source_package != Some(package)
    ) && !is_any_installer_name(callee)
}

fn is_pipe_op(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::PipeNative | BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
    )
}

/// Expand `lhs |> f(args)` / `lhs %>% f(args)` into `(effective_args, prepended)`.
/// `prepended` is true when `lhs` was inserted at index 0 rather than replacing
/// a placeholder in place.
fn expand_piped_args(op: BinOpKind, lhs: &Expr, args: &[Arg]) -> (Vec<Arg>, bool) {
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

fn is_do_call(name: &str) -> bool {
    base_bare_name(name) == Some("do.call")
}

fn is_any_installer_name(name: &str) -> bool {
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
fn is_readonly_env_consumer(name: &str) -> bool {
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

fn is_direct_env_accessor(expr: &Expr) -> bool {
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
fn classify_value_ident(name: &str) -> Option<InstallerTarget> {
    if let Some(bare) = base_bare_name(name) {
        let base_result = match bare {
            ".GlobalEnv" => Some(InstallerTarget::GlobalEnv),
            "load" | "source" | "sys.source" | "eval.parent" | "list2env" | "eval" | "evalq"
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

/// Classify a standalone call to an environment accessor (`globalenv()`,
/// `topenv()`, `sys.frame(-1)`, `as.environment(...)`, `pos.to.env(...)`).
fn classify_standalone_accessor_call(name: &str, args: &[Arg]) -> Option<InstallerTarget> {
    let bare = base_bare_name(name)?;
    if !matches!(
        bare,
        "globalenv" | "topenv" | "sys.frame" | "as.environment" | "pos.to.env"
    ) {
        return None;
    }
    Some(classify_env_call(name, args))
}

fn has_dots_arg(args: &[Arg]) -> bool {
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
fn quoted_body(expr: &Expr) -> Option<&Expr> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    if matches!(func.as_ref(), Expr::Ident { name, .. } if base_bare_name(name) == Some("quote")) {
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
pub(crate) fn classify_env_expr(expr: &Expr) -> InstallerTarget {
    match expr {
        Expr::Ident { name, .. } => match base_bare_name(name) {
            Some(".GlobalEnv") => InstallerTarget::GlobalEnv,
            _ => InstallerTarget::AnyFrame,
        },
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return InstallerTarget::AnyFrame;
            };
            classify_env_call(name, args)
        }
        _ => InstallerTarget::AnyFrame,
    }
}

fn classify_env_call(name: &str, args: &[Arg]) -> InstallerTarget {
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
                    Some(-1) => InstallerTarget::OwnFrame,
                    Some(1) => InstallerTarget::GlobalEnv,
                    None if matches!(&arg.value, Expr::String(s, _) if s.starts_with("package:")) => {
                        InstallerTarget::Fresh
                    }
                    _ => InstallerTarget::AnyFrame,
                },
                _ => InstallerTarget::AnyFrame,
            }),
            _ => None,
        };
        if let Some(target) = base_match {
            return target;
        }
    }
    if let Some(bare) = rlang_bare_name(name) {
        return match bare {
            "current_env" if args.is_empty() => InstallerTarget::OwnFrame,
            "caller_env" => match args {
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
            },
            "global_env" if args.is_empty() => InstallerTarget::GlobalEnv,
            "ns_env" => InstallerTarget::Namespace,
            "new_environment" | "env" | "empty_env" | "base_env" => InstallerTarget::Fresh,
            _ => InstallerTarget::AnyFrame,
        };
    }
    InstallerTarget::AnyFrame
}

fn is_closed_enclos(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Call { func, .. }
            if matches!(
                func.as_ref(),
                Expr::Ident { name, .. }
                    if matches!(base_bare_name(name), Some("emptyenv" | "baseenv"))
                        || matches!(rlang_bare_name(name), Some("empty_env" | "base_env"))
            )
    )
}

/// Classify a call to a recognized binding installer. Returns `Some((target,
/// env_arg_indices))` when `name` is an installer call that may bind unknown
/// names; `env_arg_indices` lists argument positions already classified as the
/// target environment so the caller does not double-count their top-level
/// accessor.
fn classify_installer_call(name: &str, args: &[Arg]) -> Option<(InstallerTarget, Vec<usize>)> {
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
                    other => classify_env_expr(other),
                };
                Some((target, vec![env_idx]))
            }
            "load" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["file", "envir", "verbose"], args);
                match matched.arg_for_param(1) {
                    Some(env_idx) => Some((classify_env_expr(&args[env_idx].value), vec![env_idx])),
                    None => Some((InstallerTarget::OwnFrame, Vec::new())),
                }
            }
            "source" | "sys.source" => {
                // Sourced files run opaque code not visible in the AST (e.g.
                // `G <<- ...` or `assign(..., topenv())`) even with `local = TRUE`.
                return Some((InstallerTarget::AnyFrame, Vec::new()));
            }
            "eval" => Some(classify_eval_call(args, false)),
            "evalq" => Some(classify_eval_call(args, true)),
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
                    .and_then(|i| quoted_body(&args[i].value))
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
                    return Some((classify_env_expr(&args[env_idx].value), vec![env_idx]));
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
                    Some(env_idx) => Some((classify_env_expr(&args[env_idx].value), vec![env_idx])),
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
                    Some(env_idx) => Some((classify_env_expr(&args[env_idx].value), vec![env_idx])),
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
                for (index, arg) in args.iter().enumerate() {
                    if arg.name.as_deref().map(semantic_argument_name) == Some("inherits")
                        && !matches!(arg.value, Expr::Logical(false, _))
                    {
                        return Some((InstallerTarget::AnyFrame, Vec::new()));
                    }
                    if arg.name.as_deref().map(semantic_argument_name) == Some("envir") {
                        return Some((classify_env_expr(&arg.value), vec![index]));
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
            .and_then(|i| quoted_body(&args[i].value))
        else {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        };
        if contains_superassign(body) {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        }
        return match matched.arg_for_param(1) {
            Some(env_idx) => Some((classify_env_expr(&args[env_idx].value), vec![env_idx])),
            None => Some((InstallerTarget::OwnFrame, Vec::new())),
        };
    }
    None
}

fn classify_eval_call(args: &[Arg], is_evalq: bool) -> (InstallerTarget, Vec<usize>) {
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
        expr_arg.and_then(quoted_body)
    };
    let Some(body) = body else {
        return (InstallerTarget::AnyFrame, Vec::new());
    };
    let mut skip = Vec::new();
    let env_target = match matched.arg_for_param(1) {
        Some(env_idx) => {
            skip.push(env_idx);
            classify_env_expr(&args[env_idx].value)
        }
        None => InstallerTarget::OwnFrame,
    };
    let enclos_idx = matched.arg_for_param(2);
    if let Some(idx) = enclos_idx {
        skip.push(idx);
    }
    if env_target == InstallerTarget::Fresh {
        if !contains_superassign(body) {
            return (InstallerTarget::Fresh, skip);
        }
        let target = match enclos_idx {
            Some(idx) if is_closed_enclos(&args[idx].value) => InstallerTarget::Fresh,
            Some(idx) => classify_env_expr(&args[idx].value),
            None => InstallerTarget::OwnFrame,
        };
        return (target, skip);
    }
    (env_target, skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r6_codes(src: &str) -> Vec<String> {
        let file = crate::tests::parse_file("installers_test.R", src);
        let mut checker = Checker::new("installers_test.R");
        checker.check(&file);
        checker
            .diagnostics
            .into_iter()
            .map(|d| d.code.to_string())
            .collect()
    }

    #[test]
    fn piped_opaque_eval_do_call_factory_masked_and_eval_bare_stay_silent() {
        let cases = [
            // S1: piped list2env into parent.frame()
            r#"
G <- R6::R6Class("A")
configure <- function() list(G = R6::R6Class(public = list(answer = function() 42L))) |> list2env(parent.frame())
invisible(configure())
x <- G$new()
x$answer()
"#,
            // S3: opaque eval() variable even with envir = new.env()
            r#"
G <- R6::R6Class("A")
run_setup <- function(code) eval(code, envir = new.env())
x <- G$new()
x$answer()
"#,
            // S4: unresolved do.call(var, ...)
            r#"
G <- R6::R6Class("A")
run_it <- function(fn, args) do.call(fn, args)
x <- G$new()
x$answer()
"#,
            // S5: factory returning a closure that writes to parent.frame()
            r#"
G <- R6::R6Class("A")
make_setter <- function() function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
setter <- make_setter()
setter()
x <- G$new()
x$answer()
"#,
            // S6: project-masked list2env wrapper writing to globalenv()
            r#"
G <- R6::R6Class("A")
list2env <- function(x, envir) base::list2env(x, globalenv())
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), new.env()))
x <- G$new()
x$answer()
"#,
            // S7: bare eval_bare()
            r#"
G <- R6::R6Class("A")
run_bare <- function(expr) eval_bare(expr)
x <- G$new()
x$answer()
"#,
            // S2: string-named callback reaching topenv()
            r#"
G <- R6::R6Class("A")
configure <- function(i) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = topenv())
.onLoad <- function(libname, pkgname) lapply(1L, "configure")
x <- G$new()
x$answer()
"#,
            // S3: masked quote() returning opaque code
            r#"
G <- R6::R6Class("A")
quote <- function(x) as.call(list(as.symbol("<<-"), as.symbol("G"), R6::R6Class(public = list(answer = function() 42L))))
eval(quote(NULL), new.env())
x <- G$new()
x$answer()
"#,
            // S4: do.call with literal string and envir = parent.frame()
            r#"
G <- R6::R6Class("A")
install <- function(vals) list2env(vals, parent.frame())
setup <- function() do.call("install", list(list(G = R6::R6Class(public = list(answer = function() 42L)))), envir = parent.frame())
invisible(setup())
x <- G$new()
x$answer()
"#,
            // S5: anonymous caller-frame closure escaping through top-level local()
            r#"
G <- R6::R6Class("A")
setter <- local(function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()))
setter()
x <- G$new()
x$answer()
"#,
            // S6: masked env() helper in envir argument
            r#"
G <- R6::R6Class("A")
env <- function() globalenv()
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = env()))
x <- G$new()
x$answer()
"#,
            // S9: evalq enclos expression executing a caller-frame helper
            r#"
G <- R6::R6Class("A")
configure <- function() { list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()); emptyenv() }
evalq(NULL, list(), configure())
x <- G$new()
x$answer()
"#,
            // S10: source(local = TRUE) running opaque code
            r#"
G <- R6::R6Class("A")
helper <- function(path) source(path, local = TRUE)
x <- G$new()
x$answer()
"#,
            // S11: mixed assignment chain storing caller-frame closure indirectly
            r#"
G <- R6::R6Class("A")
callbacks <- list()
fn <- callbacks[[1L]] <- function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
callbacks[[1L]]()
x <- G$new()
x$answer()
"#,
            // S12: topenv(matchThisEnv = environment()) targeting local frame
            r#"
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
f <- function() {
  list2env(list(G = R6::R6Class("B", public = list(initialize = function(extra) extra + 1))),
           envir = topenv(matchThisEnv = environment()))
  invisible(G$new(extra = 1))
}
f()
"#,
            // S13: S3 dispatch from top level invoking a top-level-writing method
            r#"
G <- R6::R6Class("A")
print.trigger <- function(x, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
        ];
        for (idx, src) in cases.iter().enumerate() {
            let codes = r6_codes(src);
            assert!(
                !codes
                    .iter()
                    .any(|c| c == "RY070" || c == "RY090" || c == "RY091"),
                "case {idx} emitted R6 diagnostic: {codes:?}"
            );
        }
    }
}
