//! Static, bounded script-entrypoint analysis with ordered literal `source()`.
//!
//! In script-entrypoint mode, each non-package R script is checked under a
//! fresh-session assumption instead of pooling functions and top-level bindings
//! across unrelated sibling files. Proven ordinary top-level literal `source()`
//! calls execute statically in source order against the modeled working
//! directory (updated temporarily only when `chdir = TRUE`). Missing files,
//! cycles, dynamic paths, non-global/dynamic `local` destinations, non-top-level
//! `source()` calls, unavailable overlays, unparseable files, and budget limits
//! are never executed and degrade conservatively so subsequent unknown names do
//! not emit false-positive `RY010` diagnostics.

use crate::definitions::FunctionId;
use crate::infer::call::callee_name;
use crate::infer::{match_arguments, semantic_argument_name};
use crate::{Checker, FnTable, ReturnSlots, Scope, binding_name, box_imports};
use ry_core::ast::{Arg, Expr, Stmt};
use ry_core::types::{Length, Mode, RType};
use ry_core::{SourceFile, Span};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Resource budgets bounding static top-level `source()` traversal in
/// script-entrypoint mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceBudgets {
    /// Maximum number of top-level `source()` calls expanded per entrypoint.
    pub max_files: usize,
    /// Maximum nested `source()` recursion depth.
    pub max_depth: usize,
    /// Maximum total top-level statements walked across sourced files.
    pub max_steps: usize,
}

impl Default for SourceBudgets {
    fn default() -> Self {
        Self {
            max_files: 64,
            max_depth: 16,
            max_steps: 4096,
        }
    }
}

/// Configuration for checking non-package scripts as isolated entrypoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptEntrypointOptions {
    /// Starting modeled working directory for resolving relative literal
    /// `source()` paths.
    pub working_dir: PathBuf,
    /// Bounded budgets for static `source()` expansion.
    pub budgets: SourceBudgets,
}

impl ScriptEntrypointOptions {
    pub fn new(working_dir: PathBuf) -> Self {
        Self {
            working_dir,
            budgets: SourceBudgets::default(),
        }
    }

    pub fn with_budgets(mut self, budgets: SourceBudgets) -> Self {
        self.budgets = budgets;
        self
    }
}

/// Why a `source()` call was not expanded statically (and instead degraded
/// conservatively).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceFallbackReason {
    /// `file` is missing or not a non-empty string literal.
    DynamicPath,
    /// `local` is neither absent nor literal `FALSE`.
    UnsupportedLocal,
    /// `chdir` is neither absent nor a literal boolean.
    DynamicChdir,
    /// Call uses `...`, unknown named arguments, unmatched positionals, or `exprs`.
    UnsupportedArgs,
    /// `source()` appeared inside a branch, loop, nested expression, or
    /// deferred function body rather than an unconditional top-level statement.
    NonTopLevel,
    /// Sourced file does not exist or could not be read.
    MissingFile(PathBuf),
    /// Sourced file is open in an editor as an unavailable/over-cap buffer.
    UnavailableOverlay(PathBuf),
    /// Sourced file failed decoding or R parsing.
    UnparseableFile(PathBuf),
    /// Expanding the sourced file would re-enter an active ancestor.
    Cycle(PathBuf),
    /// One of the [`SourceBudgets`] limits was reached.
    BudgetExhausted(&'static str),
}

/// Observable record of one `source()` call encountered while analyzing a
/// script entrypoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEvent {
    pub caller_path: String,
    pub span: Span,
    pub target_path: Option<PathBuf>,
    pub chdir: bool,
    pub fallback: Option<SourceFallbackReason>,
}

/// Summary produced when checking a script entrypoint.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptEntrypointReport {
    pub events: Vec<SourceEvent>,
    pub sourced_files: usize,
    pub steps_used: usize,
    pub budget_exhausted: bool,
}

/// In-memory buffers keyed by physical path identity (`scoped_path_identity`).
/// `Some(file)` overlays disk; `None` marks an open buffer whose disk copy may
/// be stale and must not be read.
pub(crate) type ScriptSources = HashMap<PathBuf, Option<Arc<SourceFile>>>;

/// Runtime state carried on [`Checker`] while executing a script entrypoint.
pub(crate) struct ScriptEntrypointState {
    working_dir: PathBuf,
    budgets: SourceBudgets,
    sources: Arc<ScriptSources>,
    active_stack: Vec<PathBuf>,
    sourced_files: usize,
    steps_used: usize,
    budget_exhausted: bool,
    /// Live top-level function definitions keyed by raw binding spelling, with
    /// each entry grounded in `(source_path, definition_span)` via [`FunctionId`].
    live_defs: HashMap<String, FunctionId>,
    events: Vec<SourceEvent>,
    /// Depth inside deferred function bodies (`enter_function_body` and
    /// return-type refinement). A `source()` inside a deferred body stays
    /// local to that body's analysis instead of poisoning top level.
    in_fn_body: usize,
    /// Set when a non-top-level `source()` call runs outside a deferred
    /// function body (for example inside `if (cond) source(...)` or a loop).
    opaque_source_seen: bool,
    /// True once an opaque `source()` effect has already degraded the live
    /// top-level function table and scope.
    degraded: bool,
}

impl ScriptEntrypointState {
    fn new(
        entry_id: PathBuf,
        options: &ScriptEntrypointOptions,
        sources: Arc<ScriptSources>,
    ) -> Self {
        let working_dir = ry_config::scoped_path_identity(&options.working_dir)
            .unwrap_or_else(|| options.working_dir.clone());
        Self {
            working_dir,
            budgets: options.budgets,
            sources,
            active_stack: vec![entry_id],
            sourced_files: 0,
            steps_used: 0,
            budget_exhausted: false,
            live_defs: HashMap::new(),
            events: Vec::new(),
            in_fn_body: 0,
            opaque_source_seen: false,
            degraded: false,
        }
    }

    pub(crate) fn live_def(&self, name: &str) -> Option<&FunctionId> {
        self.live_defs.get(name)
    }

    pub(crate) fn enter_fn_body(&mut self) {
        self.in_fn_body += 1;
    }

    pub(crate) fn leave_fn_body(&mut self) {
        self.in_fn_body = self.in_fn_body.saturating_sub(1);
    }

    pub(crate) fn note_non_top_level_source(&mut self, caller_path: &str, span: Span) {
        self.events.push(SourceEvent {
            caller_path: caller_path.to_string(),
            span,
            target_path: None,
            chdir: false,
            fallback: Some(SourceFallbackReason::NonTopLevel),
        });
        if self.in_fn_body == 0 {
            self.opaque_source_seen = true;
        }
    }

    fn into_report(self) -> ScriptEntrypointReport {
        ScriptEntrypointReport {
            events: self.events,
            sourced_files: self.sourced_files,
            steps_used: self.steps_used,
            budget_exhausted: self.budget_exhausted,
        }
    }
}

enum SourceCallSpec<'a> {
    Literal {
        file: &'a str,
        chdir: bool,
        other_arg_indices: Vec<usize>,
    },
    Unsupported {
        reason: SourceFallbackReason,
        chdir: bool,
    },
}

fn parse_source_call<'a>(args: &'a [Arg], formals: &[&str]) -> SourceCallSpec<'a> {
    if args.iter().any(|arg| {
        arg.name.is_none() && matches!(&arg.value, Expr::Ident { name, .. } if name == "...")
    }) {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::UnsupportedArgs,
            chdir: false,
        };
    }
    let Some(file_pos) = formals.iter().position(|&name| name == "file") else {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::UnsupportedArgs,
            chdir: false,
        };
    };
    let local_pos = formals.iter().position(|&name| name == "local");
    let exprs_pos = formals.iter().position(|&name| name == "exprs");
    let chdir_pos = formals.iter().position(|&name| name == "chdir");
    let matched = match_arguments(formals, args);
    if matched.param_for_arg.iter().any(Option::is_none)
        || exprs_pos.is_some_and(|pos| matched.arg_for_param(pos).is_some())
    {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::UnsupportedArgs,
            chdir: false,
        };
    }
    let chdir = match chdir_pos.and_then(|pos| matched.arg_for_param(pos)) {
        None => false,
        Some(idx) => match &args[idx].value {
            Expr::Logical(value, _) => *value,
            _ => {
                return SourceCallSpec::Unsupported {
                    reason: SourceFallbackReason::DynamicChdir,
                    chdir: false,
                };
            }
        },
    };
    if let Some(idx) = local_pos.and_then(|pos| matched.arg_for_param(pos))
        && !matches!(&args[idx].value, Expr::Logical(false, _))
    {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::UnsupportedLocal,
            chdir,
        };
    }
    let Some(file_idx) = matched.arg_for_param(file_pos) else {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::DynamicPath,
            chdir,
        };
    };
    let Expr::String(file, _) = &args[file_idx].value else {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::DynamicPath,
            chdir,
        };
    };
    if file.is_empty() {
        return SourceCallSpec::Unsupported {
            reason: SourceFallbackReason::DynamicPath,
            chdir,
        };
    }
    let local_idx = local_pos.and_then(|pos| matched.arg_for_param(pos));
    let chdir_idx = chdir_pos.and_then(|pos| matched.arg_for_param(pos));
    let other_arg_indices = (0..args.len())
        .filter(|&idx| idx != file_idx && Some(idx) != local_idx && Some(idx) != chdir_idx)
        .collect();
    SourceCallSpec::Literal {
        file,
        chdir,
        other_arg_indices,
    }
}

fn is_source_head_name(name: &str) -> bool {
    matches!(name, "source" | "base::source" | "base:::source")
}

fn resolve_source_path(working_dir: &Path, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        working_dir.join(candidate)
    };
    ry_config::scoped_path_identity(&joined).unwrap_or(joined)
}

fn entry_identity(file: &SourceFile) -> PathBuf {
    let path = file.native_or_display_path();
    ry_config::scoped_path_identity(path).unwrap_or_else(|| path.to_path_buf())
}

fn load_source_file(
    target: &Path,
    sources: &ScriptSources,
) -> Result<Arc<SourceFile>, SourceFallbackReason> {
    if let Some(overlay) = sources.get(target) {
        let Some(file) = overlay else {
            return Err(SourceFallbackReason::UnavailableOverlay(
                target.to_path_buf(),
            ));
        };
        return if box_imports::rejected_by_r(file) {
            Err(SourceFallbackReason::UnparseableFile(target.to_path_buf()))
        } else {
            Ok(Arc::clone(file))
        };
    }
    let file = ry_workspace::parse_source_file(target, None).map_err(|error| match error {
        ry_workspace::SourceError::Read(_) => {
            SourceFallbackReason::MissingFile(target.to_path_buf())
        }
        ry_workspace::SourceError::Parse { .. } => {
            SourceFallbackReason::UnparseableFile(target.to_path_buf())
        }
    })?;
    if box_imports::rejected_by_r(&file) {
        return Err(SourceFallbackReason::UnparseableFile(target.to_path_buf()));
    }
    Ok(Arc::new(file))
}

/// Saved per-file checker state swapped when stepping into a sourced file or
/// refining live function returns.
struct SavedFileState {
    discarding: bool,
    path: String,
    native_path: Option<PathBuf>,
    source: String,
    assignment_types: Option<HashMap<Span, RType>>,
    use_capture: Option<crate::use_facts::UseCapture>,
    reference_capture: Option<Box<crate::reference_facts::ReferenceCapture>>,
    leading_dot_chains: HashMap<Span, bool>,
    vacuous_guards: Vec<crate::infer::vacuous::VacuousGuard>,
    vacuous_helpers: crate::FxMap<String, crate::infer::vacuous::VacuousHelper>,
    vacuous_map_results: crate::FxMap<String, crate::infer::vacuous::VacuousMapProvenance>,
    stmt_continuations: HashMap<Span, Span>,
    formal_shadows: Vec<(String, Span)>,
    formal_reads: crate::FxMap<Span, crate::FxSet<String>>,
    dynamic_closure_literals: crate::infer::dynamic_closure::DynamicClosures,
    network_guarded_spans: Vec<Span>,
    assertion_probe_spans: Vec<(Span, crate::ProbeKind)>,
    guarded_null_names: Vec<String>,
    tail_unseen_exit_nulls: Vec<String>,
    shadowed_diverging_call_heads: crate::FxSet<Span>,
}

impl Checker {
    /// Whether `function` is the unique live definition bound to `name` at
    /// this execution point in script-entrypoint mode (grounded in
    /// `(source_path, definition_span)`).
    pub(crate) fn script_entrypoint_binds(&self, name: &str, function: &crate::UserFn) -> bool {
        self.script_entrypoint
            .as_ref()
            .is_some_and(|state| state.live_def(name) == Some(&function.id()))
    }

    /// Analyze a single non-package script as an isolated entrypoint under a
    /// fresh-session assumption, expanding proven top-level literal `source()`
    /// calls in execution order.
    pub(crate) fn emit_script_entrypoint(
        &mut self,
        file: &SourceFile,
        options: &ScriptEntrypointOptions,
        sources: Arc<ScriptSources>,
    ) -> (Scope, ScriptEntrypointReport) {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source.clone_from(&file.source);
        self.declaration_findings.clear();
        self.reset_attachments(&file.stmts);
        self.escaped_operator_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| crate::infer::custom_operator::escaped_name_may_mask_operator(name));
        self.escaped_slot_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| crate::infer::custom_operator::escaped_name_may_mask_slot(name));
        if let Some(types) = &mut self.assignment_types {
            types.clear();
        }
        if let Some(capture) = &mut self.use_capture {
            capture.clear();
        }
        self.diagnostics.clear();
        self.fn_table = Arc::new(FnTable::default());
        self.return_slots = Arc::new(ReturnSlots::default());
        self.known_vars = Arc::new(std::collections::HashSet::new());
        self.fn_rebind_cache.clear();
        self.vacuous_guards.clear();
        self.vacuous_helpers.clear();
        self.vacuous_map_results.clear();
        self.stmt_continuations.clear();
        self.formal_shadows.clear();
        self.formal_reads.clear();
        self.assertion_probe_spans.clear();
        self.reset_opacity_capture();
        crate::infer::vacuous::index_statement_continuations(
            &file.stmts,
            &mut self.stmt_continuations,
            &mut self.formal_shadows,
        );
        crate::infer::index_formal_reads(&file.stmts, &mut self.formal_reads);
        self.index_vacuous_helpers(&file.stmts);
        self.dynamic_closure_literals = Default::default();
        crate::infer::dynamic_closure::index_dynamic_closure_literals(
            &file.stmts,
            &mut self.dynamic_closure_literals,
        );
        self.network_guarded_spans.clear();
        self.network_wrapper_cache.clear();
        self.load_hook_frames.clear();
        self.lazy_context_depth = 0;
        self.closure_depth = 0;
        self.network_load_context_file = false;
        crate::infer::network::index_guarded_spans(
            &file.stmts,
            &self.stmt_continuations,
            &mut self.network_guarded_spans,
        );

        let encoding_flagged = self.emit_encoding_diagnostics(file);
        self.emit_parse_errors(file);
        let misparsed =
            !file.parse_errors.is_empty() || file.syntax_violations.iter().any(|v| v.misparsed);
        if !encoding_flagged && !misparsed {
            self.declaration_findings
                .extend(self.declarations.reports_for(&file.path));
        }

        let semantic_start = self.diagnostics.len();
        let mut scope = self.top_level_scope();
        if self.capture_references {
            self.reference_capture = Some(Box::new(crate::reference_facts::ReferenceCapture::new(
                file,
            )));
            self.start_reference_scope(&mut scope, crate::whole_file_span(&file.source));
        }
        self.superassigned_captures.push(Default::default());
        self.script_entrypoint = Some(ScriptEntrypointState::new(
            entry_identity(file),
            options,
            sources,
        ));

        for stmt in &file.stmts {
            self.walk_script_top_level_stmt(stmt, &mut scope);
        }

        let report = self
            .script_entrypoint
            .take()
            .expect("script entrypoint state installed")
            .into_report();
        self.superassigned_captures.pop();

        if encoding_flagged || misparsed {
            self.diagnostics.truncate(semantic_start);
            self.declaration_findings.clear();
            self.reset_opacity_capture();
        } else {
            self.diagnostics
                .extend(crate::diagnostics::invalid_suppression_diagnostics(
                    &file.comments,
                    &file.source,
                    &self.path,
                ));
        }
        if self.capture_scopes {
            let record = crate::ScopeRecord {
                kind: crate::ScopeRecordKind::Top,
                name: None,
                span: crate::whole_file_span(&self.source),
                params: Vec::new(),
                scope: scope.clone(),
            };
            self.scope_records.push(record);
        }
        (scope, report)
    }

    fn is_unshadowed_source_call(&self, func: &Expr, scope: &Scope) -> bool {
        let Some(raw_name) = callee_name(func) else {
            return false;
        };
        let semantic_name = scope.function_alias(&raw_name).unwrap_or(&raw_name);
        if !is_source_head_name(semantic_name) {
            return false;
        }
        if semantic_name == "source" {
            let bound_locally = scope.get("source").is_some()
                || self
                    .script_entrypoint
                    .as_ref()
                    .is_some_and(|state| state.live_def("source").is_some())
                || self.fn_table.functions.binds("source");
            if bound_locally {
                return false;
            }
        }
        true
    }

    fn walk_script_top_level_stmt(&mut self, stmt: &Stmt, scope: &mut Scope) {
        if scope.unreachable {
            if matches!(
                stmt,
                Stmt::FunctionDef { .. }
                    | Stmt::Assign {
                        value: Expr::Function { .. },
                        ..
                    }
            ) {
                scope.unreachable = false;
                self.walk_script_top_level_stmt(stmt, scope);
                scope.unreachable = true;
            }
            return;
        }

        // Unconditional top-level `source(...)` expression statement.
        if let Stmt::Expr(Expr::Call { func, args, span }) = stmt
            && self.is_unshadowed_source_call(func, scope)
        {
            let _ = self.expand_script_source_call(args, *span, scope);
            return;
        }

        // Unconditional top-level `res <- source(...)`.
        if let Stmt::Assign {
            target,
            value: Expr::Call { func, args, span },
            ..
        } = stmt
            && self.is_unshadowed_source_call(func, scope)
        {
            let result = self.expand_script_source_call(args, *span, scope);
            if let Some(name) = binding_name(target) {
                self.remove_script_live_def(name);
            }
            self.assign_target(target, result, scope);
            return;
        }

        // Top-level named function literal: register it under `(path, span)`
        // before walking its body so recursive self-calls resolve, and refine
        // live functions so callers see the latest definition and return type.
        if let Stmt::Assign {
            target,
            value: Expr::Function { params, body, span },
            ..
        } = stmt
            && let Some(name) = binding_name(target)
            && self.enclosing_formals.is_empty()
            && scope.is_file_frame()
        {
            let raw_name = name.to_string();
            let id = FunctionId::new(&self.path, *span);
            let _ = self.record_fn(raw_name.clone(), params, body.clone(), *span);
            self.fn_rebind_cache.clear();
            if let Some(state) = self.script_entrypoint.as_mut() {
                state.live_defs.insert(raw_name, id);
            }
            self.script_refine_live_fns();
            self.walk_stmt(stmt, scope, None);
            if let Some(state) = self.script_entrypoint.as_mut()
                && state.opaque_source_seen
            {
                state.opaque_source_seen = false;
                self.degrade_script_source_effect(scope);
            }
            return;
        }

        // Ordinary statement: walk first (so `f <- f()` still sees old `f`),
        // then remove any overwritten non-function binding from live_defs.
        let overwritten_name = if let Stmt::Assign { target, .. } = stmt {
            binding_name(target).map(str::to_string)
        } else {
            None
        };
        self.walk_stmt(stmt, scope, None);
        if let Some(name) = overwritten_name
            && self.enclosing_formals.is_empty()
            && scope.is_file_frame()
        {
            self.remove_script_live_def(&name);
        }
        if let Some(state) = self.script_entrypoint.as_mut()
            && state.opaque_source_seen
        {
            state.opaque_source_seen = false;
            self.degrade_script_source_effect(scope);
        }
    }

    fn remove_script_live_def(&mut self, name: &str) {
        let removed_from_state = self
            .script_entrypoint
            .as_mut()
            .and_then(|state| state.live_defs.remove(name))
            .is_some();
        let removed_from_table = Arc::make_mut(&mut self.fn_table)
            .functions
            .remove_live(name)
            .is_some();
        if removed_from_state || removed_from_table {
            // Also remove a backtick/plain equivalent if the same semantic
            // spelling was bound earlier.
            self.fn_rebind_cache.clear();
            let semantic = semantic_argument_name(name);
            if semantic != name {
                if let Some(state) = self.script_entrypoint.as_mut() {
                    state.live_defs.remove(semantic);
                }
                let _ = Arc::make_mut(&mut self.fn_table)
                    .functions
                    .remove_live(semantic);
            }
        }
    }

    /// Re-run fixpoint refinement over the currently live script functions
    /// while preserving diagnostic-walk state and per-file span caches.
    fn script_refine_live_fns(&mut self) {
        if self.fn_table.functions.len() == 0 {
            return;
        }
        let saved = self.save_file_state(true);
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.enter_fn_body();
        }
        self.run_fixpoint();
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.leave_fn_body();
        }
        self.restore_file_state(saved);
    }

    fn degrade_script_source_effect(&mut self, scope: &mut Scope) {
        scope.invalidate_unknown_effects();
        let live_names: Vec<String> = self
            .script_entrypoint
            .as_mut()
            .map(|state| state.live_defs.drain().map(|(name, _)| name).collect())
            .unwrap_or_default();
        let table = Arc::make_mut(&mut self.fn_table);
        for name in live_names {
            let _ = table.functions.remove_live(&name);
        }
        table.may_install_bindings = true;
        table.unproven_top_level = true;
        self.fn_rebind_cache.clear();
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.degraded = true;
        }
    }

    fn expand_script_source_call(&mut self, args: &[Arg], span: Span, scope: &mut Scope) -> RType {
        let caller_path = self.path.clone();
        let formals: Vec<&str> = self
            .typeshed
            .functions
            .get("source")
            .map(|sig| sig.params.iter().map(|p| p.name.as_str()).collect())
            .unwrap_or_default();
        let (file_raw, chdir, other_arg_indices) = match parse_source_call(args, &formals) {
            SourceCallSpec::Literal {
                file,
                chdir,
                other_arg_indices,
            } => (file.to_string(), chdir, other_arg_indices),
            SourceCallSpec::Unsupported { reason, chdir } => {
                // Infer argument expressions for local diagnostics without
                // treating any result as a resolved path.
                for arg in args {
                    let _ = self.infer(&arg.value, scope);
                }
                if let Some(state) = self.script_entrypoint.as_mut() {
                    state.opaque_source_seen = false;
                    state.events.push(SourceEvent {
                        caller_path,
                        span,
                        target_path: None,
                        chdir,
                        fallback: Some(reason),
                    });
                }
                self.degrade_script_source_effect(scope);
                return RType::new(Mode::List, Length::Unknown);
            }
        };

        // Check any optional non-path/non-destination arguments (e.g. echo = ...).
        for idx in other_arg_indices {
            let _ = self.infer(&args[idx].value, scope);
        }

        let (target, sources, preflight_error) = {
            let state = self
                .script_entrypoint
                .as_mut()
                .expect("script entrypoint state active");
            let target = resolve_source_path(&state.working_dir, &file_raw);
            let error = if state.active_stack.contains(&target) {
                Some(SourceFallbackReason::Cycle(target.clone()))
            } else if state.active_stack.len() > state.budgets.max_depth {
                state.budget_exhausted = true;
                Some(SourceFallbackReason::BudgetExhausted("max_depth"))
            } else if state.sourced_files >= state.budgets.max_files {
                state.budget_exhausted = true;
                Some(SourceFallbackReason::BudgetExhausted("max_files"))
            } else if state.steps_used >= state.budgets.max_steps {
                state.budget_exhausted = true;
                Some(SourceFallbackReason::BudgetExhausted("max_steps"))
            } else {
                None
            };
            (target, Arc::clone(&state.sources), error)
        };

        if let Some(reason) = preflight_error {
            if let Some(state) = self.script_entrypoint.as_mut() {
                state.events.push(SourceEvent {
                    caller_path,
                    span,
                    target_path: Some(target),
                    chdir,
                    fallback: Some(reason),
                });
            }
            self.degrade_script_source_effect(scope);
            return RType::new(Mode::List, Length::Unknown);
        }

        let sourced = match load_source_file(&target, &sources) {
            Ok(file) => file,
            Err(reason) => {
                if let Some(state) = self.script_entrypoint.as_mut() {
                    state.events.push(SourceEvent {
                        caller_path,
                        span,
                        target_path: Some(target),
                        chdir,
                        fallback: Some(reason),
                    });
                }
                self.degrade_script_source_effect(scope);
                return RType::new(Mode::List, Length::Unknown);
            }
        };

        let prev_working_dir = {
            let state = self
                .script_entrypoint
                .as_mut()
                .expect("script entrypoint state active");
            state.sourced_files += 1;
            state.active_stack.push(target.clone());
            state.events.push(SourceEvent {
                caller_path,
                span,
                target_path: Some(target.clone()),
                chdir,
                fallback: None,
            });
            if chdir {
                let next_dir = target
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| state.working_dir.clone());
                Some(std::mem::replace(&mut state.working_dir, next_dir))
            } else {
                None
            }
        };

        let saved = self.save_file_state(true);
        self.path = sourced.path.clone();
        self.native_path.clone_from(&sourced.native_path);
        self.source.clone_from(&sourced.source);

        for stmt in &sourced.stmts {
            let over_budget = {
                let state = self
                    .script_entrypoint
                    .as_mut()
                    .expect("script entrypoint state active");
                if state.steps_used >= state.budgets.max_steps {
                    state.budget_exhausted = true;
                    state.events.push(SourceEvent {
                        caller_path: sourced.path.clone(),
                        span: Span::default(),
                        target_path: Some(target.clone()),
                        chdir,
                        fallback: Some(SourceFallbackReason::BudgetExhausted("max_steps")),
                    });
                    true
                } else {
                    state.steps_used += 1;
                    false
                }
            };
            if over_budget {
                self.degrade_script_source_effect(scope);
                break;
            }
            self.walk_script_top_level_stmt(stmt, scope);
        }

        self.restore_file_state(saved);
        if let Some(state) = self.script_entrypoint.as_mut() {
            if let Some(prev_wd) = prev_working_dir {
                state.working_dir = prev_wd;
            }
            state.active_stack.pop();
        }
        RType::new(Mode::List, Length::Unknown)
    }

    fn save_file_state(&mut self, discard: bool) -> SavedFileState {
        let saved = SavedFileState {
            discarding: self.discarding,
            path: std::mem::take(&mut self.path),
            native_path: self.native_path.take(),
            source: std::mem::take(&mut self.source),
            assignment_types: self.assignment_types.take(),
            use_capture: self.use_capture.take(),
            reference_capture: self.reference_capture.take(),
            leading_dot_chains: std::mem::take(&mut self.leading_dot_chains),
            vacuous_guards: std::mem::take(&mut self.vacuous_guards),
            vacuous_helpers: std::mem::take(&mut self.vacuous_helpers),
            vacuous_map_results: std::mem::take(&mut self.vacuous_map_results),
            stmt_continuations: std::mem::take(&mut self.stmt_continuations),
            formal_shadows: std::mem::take(&mut self.formal_shadows),
            formal_reads: std::mem::take(&mut self.formal_reads),
            dynamic_closure_literals: std::mem::take(&mut self.dynamic_closure_literals),
            network_guarded_spans: std::mem::take(&mut self.network_guarded_spans),
            assertion_probe_spans: std::mem::take(&mut self.assertion_probe_spans),
            guarded_null_names: std::mem::take(&mut self.guarded_null_names),
            tail_unseen_exit_nulls: std::mem::take(&mut self.tail_unseen_exit_nulls),
            shadowed_diverging_call_heads: std::mem::take(&mut self.shadowed_diverging_call_heads),
        };
        if discard {
            self.discarding = true;
        }
        saved
    }

    fn restore_file_state(&mut self, saved: SavedFileState) {
        self.discarding = saved.discarding;
        self.path = saved.path;
        self.native_path = saved.native_path;
        self.source = saved.source;
        self.assignment_types = saved.assignment_types;
        self.use_capture = saved.use_capture;
        self.reference_capture = saved.reference_capture;
        self.leading_dot_chains = saved.leading_dot_chains;
        self.vacuous_guards = saved.vacuous_guards;
        self.vacuous_helpers = saved.vacuous_helpers;
        self.vacuous_map_results = saved.vacuous_map_results;
        self.stmt_continuations = saved.stmt_continuations;
        self.formal_shadows = saved.formal_shadows;
        self.formal_reads = saved.formal_reads;
        self.dynamic_closure_literals = saved.dynamic_closure_literals;
        self.network_guarded_spans = saved.network_guarded_spans;
        self.assertion_probe_spans = saved.assertion_probe_spans;
        self.guarded_null_names = saved.guarded_null_names;
        self.tail_unseen_exit_nulls = saved.tail_unseen_exit_nulls;
        self.shadowed_diverging_call_heads = saved.shadowed_diverging_call_heads;
    }
}
