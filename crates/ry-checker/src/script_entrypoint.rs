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
use crate::infer::{assigned_names_in_body, match_arguments, semantic_argument_name};
use crate::{Checker, FnTable, ReturnSlots, Scope, binding_name, box_imports};
use ry_core::ast::{Arg, Expr, Stmt};
use ry_core::types::{Length, Mode, RType};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use ry_core::{SourceFile, Span};
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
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

/// Maximum byte size read from a sourced file on disk before falling back
/// conservatively.
const MAX_SOURCE_FILE_BYTES: u64 = 8 * 1024 * 1024;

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
    /// Bare `source()` ran after an unknown effect that may have rebound `source`.
    UncertainSource,
    /// Relative `source()` ran after an unmodeled `setwd()` invalidated the
    /// modeled working directory.
    UnknownWorkingDir,
    /// `source()` appeared inside a branch, loop, nested expression, or
    /// deferred function body rather than an unconditional top-level statement.
    NonTopLevel,
    /// Sourced file does not exist.
    MissingFile(PathBuf),
    /// Sourced file is not a regular file, exceeds [`MAX_SOURCE_FILE_BYTES`],
    /// or failed to read with a non-`NotFound` I/O error.
    UnreadableFile(PathBuf),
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

/// Per-file static summary used to compute deferred-global visibility across
/// literal `source()` chains without leaking unrelated neighbor scripts.
#[derive(Debug, Clone, Default)]
struct FileSourceSummary {
    top_level_bindings: HashSet<String>,
    /// Literal top-level `(raw_path, chdir)` calls in source order.
    source_calls: Vec<(String, bool)>,
}

/// Precomputed static literal `source()` graph shared across entrypoint checks
/// in one `Project` pass.
#[derive(Debug, Default)]
pub(crate) struct ScriptSourceGraph {
    summaries: HashMap<PathBuf, FileSourceSummary>,
    /// Disk-loaded files parsed while building the graph, reused by runtime
    /// `expand_script_source_call` so each disk file is parsed at most once.
    parsed_disk: HashMap<PathBuf, Arc<SourceFile>>,
    /// Forward reachability from each file in `sources` (resolved with the
    /// configured starting working directory and `chdir` semantics).
    forward: HashMap<PathBuf, HashSet<PathBuf>>,
    /// Reverse callers: for each target path, files in `sources` that reach it
    /// via literal `source()` edges.
    reverse: HashMap<PathBuf, HashSet<PathBuf>>,
}

impl ScriptSourceGraph {
    pub(crate) fn build(
        options: &ScriptEntrypointOptions,
        sources: &ScriptSources,
        source_formals: &[&str],
    ) -> Self {
        let working_dir = ry_config::scoped_path_identity(&options.working_dir)
            .unwrap_or_else(|| options.working_dir.clone());
        let mut summaries = HashMap::with_capacity(sources.len());
        for (id, file) in sources {
            if let Some(file) = file {
                summaries.insert(id.clone(), summarize_file(file, source_formals));
            }
        }

        let mut graph = Self {
            summaries,
            parsed_disk: HashMap::new(),
            forward: HashMap::new(),
            reverse: HashMap::new(),
        };

        let roots: Vec<PathBuf> = graph.summaries.keys().cloned().collect();
        for root in roots {
            let reachable = graph.compute_forward(
                &root,
                &working_dir,
                sources,
                source_formals,
                options.budgets,
            );
            for target in &reachable {
                if target != &root {
                    graph
                        .reverse
                        .entry(target.clone())
                        .or_default()
                        .insert(root.clone());
                }
            }
            graph.forward.insert(root, reachable);
        }
        graph
    }

    fn compute_forward(
        &mut self,
        root: &Path,
        start_wd: &Path,
        sources: &ScriptSources,
        source_formals: &[&str],
        budgets: SourceBudgets,
    ) -> HashSet<PathBuf> {
        let mut reachable = HashSet::new();
        reachable.insert(root.to_path_buf());
        if budgets.max_steps == 0 || budgets.max_depth == 0 || budgets.max_files == 0 {
            return reachable;
        }
        let mut stack: Vec<(PathBuf, PathBuf, usize)> =
            vec![(root.to_path_buf(), start_wd.to_path_buf(), 0)];
        let mut visited_states: HashSet<(PathBuf, PathBuf)> = HashSet::new();
        visited_states.insert((root.to_path_buf(), start_wd.to_path_buf()));
        let mut expanded = 0usize;
        let mut steps = 0usize;

        while let Some((current, wd, depth)) = stack.pop() {
            if depth >= budgets.max_depth || expanded >= budgets.max_files {
                continue;
            }
            let calls = self
                .summaries
                .get(&current)
                .map(|summary| summary.source_calls.clone())
                .unwrap_or_default();
            for (raw_path, chdir) in calls {
                if expanded >= budgets.max_files || steps >= budgets.max_steps {
                    break;
                }
                // Charge file expansion and inspection BEFORE touching the
                // filesystem so repeated missing targets cannot bypass budgets.
                expanded += 1;
                steps += 1;
                let target = resolve_source_path(&wd, &raw_path);
                let next_wd = if chdir {
                    target
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| wd.clone())
                } else {
                    wd.clone()
                };
                if !self.summaries.contains_key(&target) {
                    match load_source_file(&target, sources, Some(&self.parsed_disk)) {
                        Ok((file, from_disk)) => {
                            self.summaries
                                .insert(target.clone(), summarize_file(&file, source_formals));
                            if from_disk {
                                self.parsed_disk.insert(target.clone(), file);
                            }
                        }
                        Err(_) => continue,
                    }
                }
                reachable.insert(target.clone());
                if visited_states.insert((target.clone(), next_wd.clone())) {
                    stack.push((target, next_wd, depth + 1));
                }
            }
        }
        reachable
    }

    /// Top-level bindings visible to deferred function bodies inside `entry_id`:
    /// bindings defined anywhere in `entry_id`, its forward `source()` closure,
    /// and the forward `source()` closure of any script in the group that
    /// reaches `entry_id` via literal `source()` edges. Unrelated neighbor
    /// scripts are never included.
    pub(crate) fn deferred_globals_for(&self, entry_id: &Path) -> HashSet<String> {
        let mut files: HashSet<&Path> = HashSet::new();
        files.insert(entry_id);
        if let Some(fwd) = self.forward.get(entry_id) {
            files.extend(fwd.iter().map(PathBuf::as_path));
        }
        if let Some(callers) = self.reverse.get(entry_id) {
            for caller in callers {
                files.insert(caller.as_path());
                if let Some(caller_fwd) = self.forward.get(caller) {
                    files.extend(caller_fwd.iter().map(PathBuf::as_path));
                }
            }
        }
        let mut globals = HashSet::new();
        for path in files {
            if let Some(summary) = self.summaries.get(path) {
                globals.extend(summary.top_level_bindings.iter().cloned());
            }
        }
        globals
    }

    /// Iterate over disk-sourced files cached during graph construction.
    pub(crate) fn parsed_disk_files(&self) -> impl Iterator<Item = &Arc<SourceFile>> {
        self.parsed_disk.values()
    }

    /// Return the exact source file snapshot cached in `parsed_disk` for `path`, if any.
    pub(crate) fn disk_file_for(&self, path: &str) -> Option<&Arc<SourceFile>> {
        if let Some(identity) = ry_config::scoped_path_identity(Path::new(path))
            && let Some(file) = self.parsed_disk.get(&identity)
        {
            return Some(file);
        }
        self.parsed_disk.values().find(|file| file.path == path)
    }
}

fn summarize_file(file: &SourceFile, source_formals: &[&str]) -> FileSourceSummary {
    let mut top_level_bindings = assigned_names_in_body(&file.stmts);
    let mut source_calls = Vec::new();
    let mut source_shadowed = false;
    let mut setwd_shadowed = false;
    let mut wd_unknown = false;
    let mut source_aliases: HashMap<String, String> = HashMap::new();
    for stmt in &file.stmts {
        let call = match stmt {
            Stmt::Expr(Expr::Call { func, args, .. }) => Some((func, args)),
            Stmt::Assign {
                value: Expr::Call { func, args, .. },
                ..
            } => Some((func, args)),
            _ => None,
        };
        if let Some((func, args)) = call
            && let Some(raw_name) = callee_name(func)
        {
            let semantic_name = source_aliases
                .get(raw_name.as_str())
                .map(String::as_str)
                .unwrap_or(raw_name.as_str());
            let is_source = matches!(semantic_name, "base::source" | "base:::source")
                || (semantic_name == "source" && !source_shadowed);
            let is_setwd = matches!(semantic_name, "base::setwd" | "base:::setwd")
                || (semantic_name == "setwd" && !setwd_shadowed);
            if is_setwd {
                wd_unknown = true;
            } else if is_source
                && let SourceCallSpec::Literal { file, chdir, .. } =
                    parse_source_call(args, source_formals)
                && (!wd_unknown || Path::new(file).is_absolute())
            {
                source_calls.push((file.to_string(), chdir));
            }
        }
        if let Stmt::Assign { target, value, .. } = stmt
            && let Some(name) = binding_name(target)
        {
            top_level_bindings.insert(name.to_string());
            let semantic = semantic_argument_name(name);
            if semantic == "setwd" {
                setwd_shadowed = true;
            }
            let new_alias = match value {
                Expr::Ident { name: rhs, .. } => {
                    let resolved = source_aliases
                        .get(rhs.as_str())
                        .map(String::as_str)
                        .unwrap_or(rhs.as_str());
                    if matches!(resolved, "base::source" | "base:::source")
                        || (resolved == "source" && !source_shadowed)
                    {
                        Some(resolved.to_string())
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(target_name) = new_alias {
                source_aliases.insert(name.to_string(), target_name.clone());
                if semantic != name {
                    source_aliases.insert(semantic.to_string(), target_name);
                }
                if semantic == "source" {
                    source_shadowed = false;
                }
            } else {
                source_aliases.remove(name);
                if semantic != name {
                    source_aliases.remove(semantic);
                }
                if semantic == "source" {
                    source_shadowed = true;
                }
            }
        }
    }
    FileSourceSummary {
        top_level_bindings,
        source_calls,
    }
}

/// Collect identifier names referenced inside a function body (excluding
/// assignment targets and formal parameter names) so incremental scoped
/// refinement can find callers of forward-referenced or rebound functions.
fn collect_body_callees(params: &[ry_core::ast::Param], body: &[Stmt]) -> HashSet<String> {
    let formals: HashSet<&str> = params
        .iter()
        .map(|p| semantic_argument_name(&p.name))
        .collect();
    let mut refs = HashSet::new();
    let _ = walk_stmts(
        body,
        Walk {
            assign_targets: false,
            ..Walk::ALL
        },
        |node, _| {
            if let AstNode::Expr(Expr::Ident { name, .. }) = node {
                let semantic = semantic_argument_name(name);
                if !formals.contains(semantic) && !name.contains("::") {
                    refs.insert(name.clone());
                }
            }
            ControlFlow::<(), _>::Continue(Descend::Into)
        },
    );
    refs
}

/// Deferred opaque script effects inside a script-bound top-level function
/// body, propagated when that function is invoked at top level.
#[derive(Debug, Clone, Copy, Default)]
struct DeferredScriptEffects {
    has_source: bool,
    has_setwd: bool,
}

fn body_script_effects(body: &[Stmt]) -> DeferredScriptEffects {
    let mut effects = DeferredScriptEffects::default();
    let _ = walk_stmts(body, Walk::ALL, |node, _| {
        match node {
            AstNode::Expr(Expr::Function { .. }) => {
                // Constructing a nested closure does not execute its body.
                return ControlFlow::<(), _>::Continue(Descend::Skip);
            }
            AstNode::Expr(Expr::Call { func, .. }) => {
                if let Some(name) = callee_name(func) {
                    if is_source_head_name(&name) {
                        effects.has_source = true;
                    } else if is_setwd_head_name(&name) {
                        effects.has_setwd = true;
                    }
                }
            }
            _ => {}
        }
        ControlFlow::<(), _>::Continue(Descend::Into)
    });
    effects
}

/// Runtime state carried on [`Checker`] while executing a script entrypoint.
pub(crate) struct ScriptEntrypointState {
    working_dir: PathBuf,
    working_dir_unknown: bool,
    budgets: SourceBudgets,
    sources: Arc<ScriptSources>,
    graph: Option<Arc<ScriptSourceGraph>>,
    active_stack: Vec<PathBuf>,
    sourced_files: usize,
    steps_used: usize,
    budget_exhausted: bool,
    /// Live top-level function definitions keyed by raw binding spelling, with
    /// each entry grounded in `(source_path, definition_span)` via [`FunctionId`].
    live_defs: HashMap<String, FunctionId>,
    /// Deferred `source()` / `setwd()` effects inside live script-bound
    /// function bodies, propagated when invoked at top level.
    fn_effects: HashMap<String, DeferredScriptEffects>,
    /// Top-level bindings reachable from this entrypoint (self, forward
    /// `source()` closure, and callers in the group that reach this file).
    /// Consulted ONLY inside deferred function bodies (`in_fn_body > 0`).
    deferred_globals: HashSet<String>,
    /// Observed refinement dependencies (`caller -> callees`) for scoped
    /// fixpoint updates.
    refinement_deps: HashMap<String, HashSet<String>>,
    /// Syntactic reverse call/reference edges (`callee -> callers`) so defining
    /// a forward-referenced function still refines earlier callers.
    syntactic_callers: HashMap<String, HashSet<String>>,
    events: Vec<SourceEvent>,
    /// Depth inside deferred function bodies (`enter_function_body`,
    /// `function_value_from_literal`, and return-type refinement).
    in_fn_body: usize,
    /// True while `script_refine_live_fns` runs `run_fixpoint_scoped` with
    /// `self.path` cleared, so deferred `source()` calls inside bodies do not
    /// record bogus empty-path events.
    in_refinement_walk: bool,
    /// Set when a non-top-level `source()` call runs outside a deferred
    /// function body (for example inside `if (cond) source(...)` or a loop).
    opaque_source_seen: bool,
}

impl ScriptEntrypointState {
    fn new(
        entry_id: PathBuf,
        options: &ScriptEntrypointOptions,
        sources: Arc<ScriptSources>,
        graph: Arc<ScriptSourceGraph>,
        deferred_globals: HashSet<String>,
    ) -> Self {
        let working_dir = ry_config::scoped_path_identity(&options.working_dir)
            .unwrap_or_else(|| options.working_dir.clone());
        Self {
            working_dir,
            working_dir_unknown: false,
            budgets: options.budgets,
            sources,
            graph: Some(graph),
            active_stack: vec![entry_id],
            sourced_files: 0,
            steps_used: 0,
            budget_exhausted: false,
            live_defs: HashMap::new(),
            fn_effects: HashMap::new(),
            deferred_globals,
            refinement_deps: HashMap::new(),
            syntactic_callers: HashMap::new(),
            events: Vec::new(),
            in_fn_body: 0,
            in_refinement_walk: false,
            opaque_source_seen: false,
        }
    }

    pub(crate) fn live_def(&self, name: &str) -> Option<&FunctionId> {
        self.live_defs.get(name)
    }

    /// Whether `name` is a top-level global reachable via this script's
    /// literal `source()` neighborhood, consulted only inside deferred
    /// function bodies (`in_fn_body > 0`).
    pub(crate) fn is_deferred_global(&self, name: &str) -> bool {
        self.in_fn_body > 0 && self.deferred_globals.contains(name)
    }

    pub(crate) fn in_refinement_walk(&self) -> bool {
        self.in_refinement_walk
    }

    pub(crate) fn in_fn_body(&self) -> bool {
        self.in_fn_body > 0
    }

    pub(crate) fn enter_fn_body(&mut self) {
        self.in_fn_body += 1;
    }

    pub(crate) fn leave_fn_body(&mut self) {
        self.in_fn_body = self.in_fn_body.saturating_sub(1);
    }

    pub(crate) fn record_syntactic_refs(
        &mut self,
        caller: &str,
        params: &[ry_core::ast::Param],
        body: &[Stmt],
    ) {
        for callee in collect_body_callees(params, body) {
            self.syntactic_callers
                .entry(callee)
                .or_default()
                .insert(caller.to_string());
        }
    }

    pub(crate) fn note_non_top_level_source(&mut self, caller_path: &str, span: Span) {
        if self.in_refinement_walk {
            return;
        }
        let already_recorded = self.events.iter().any(|event| {
            event.fallback == Some(SourceFallbackReason::NonTopLevel)
                && event.caller_path == caller_path
                && event.span == span
        });
        if !already_recorded {
            self.events.push(SourceEvent {
                caller_path: caller_path.to_string(),
                span,
                target_path: None,
                chdir: false,
                fallback: Some(SourceFallbackReason::NonTopLevel),
            });
        }
        if self.in_fn_body == 0 {
            self.opaque_source_seen = true;
        }
    }

    pub(crate) fn note_setwd(&mut self) {
        if self.in_fn_body == 0 && !self.in_refinement_walk {
            self.working_dir_unknown = true;
        }
    }

    pub(crate) fn propagate_fn_effects(&mut self, name: &str, scope: &mut Scope) {
        if self.in_fn_body > 0 || self.in_refinement_walk {
            return;
        }
        let Some(&effects) = self.fn_effects.get(name) else {
            return;
        };
        if effects.has_source {
            self.opaque_source_seen = true;
            scope.mark_search_path_unknown();
        }
        if effects.has_setwd {
            self.working_dir_unknown = true;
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
    if !matched.is_one_to_one() || exprs_pos.is_some_and(|pos| matched.arg_for_param(pos).is_some())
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

fn is_setwd_head_name(name: &str) -> bool {
    matches!(name, "setwd" | "base::setwd" | "base:::setwd")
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

/// Load a sourced file, preferring open-buffer overlays in `sources`, then
/// disk files cached in `disk_cache`, and finally parsing from disk. Returns
/// `(file, from_disk)` where `from_disk` is true only when parsed from disk.
fn load_source_file(
    target: &Path,
    sources: &ScriptSources,
    disk_cache: Option<&HashMap<PathBuf, Arc<SourceFile>>>,
) -> Result<(Arc<SourceFile>, bool), SourceFallbackReason> {
    if let Some(overlay) = sources.get(target) {
        let Some(file) = overlay else {
            return Err(SourceFallbackReason::UnavailableOverlay(
                target.to_path_buf(),
            ));
        };
        return if box_imports::rejected_by_r(file) {
            Err(SourceFallbackReason::UnparseableFile(target.to_path_buf()))
        } else {
            Ok((Arc::clone(file), false))
        };
    }
    if let Some(cached) = disk_cache.and_then(|cache| cache.get(target)) {
        return Ok((Arc::clone(cached), false));
    }
    // Check metadata before opening so non-regular files (e.g. FIFOs/named
    // pipes, sockets, directories, devices) cannot hang the checker, and bound
    // oversized regular files before reading and parsing.
    let meta = std::fs::metadata(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SourceFallbackReason::MissingFile(target.to_path_buf())
        } else {
            SourceFallbackReason::UnreadableFile(target.to_path_buf())
        }
    })?;
    if !meta.is_file() || meta.len() > MAX_SOURCE_FILE_BYTES {
        return Err(SourceFallbackReason::UnreadableFile(target.to_path_buf()));
    }
    let file_handle = std::fs::File::open(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            SourceFallbackReason::MissingFile(target.to_path_buf())
        } else {
            SourceFallbackReason::UnreadableFile(target.to_path_buf())
        }
    })?;
    let opened_meta = file_handle
        .metadata()
        .map_err(|_| SourceFallbackReason::UnreadableFile(target.to_path_buf()))?;
    if !opened_meta.is_file() || opened_meta.len() > MAX_SOURCE_FILE_BYTES {
        return Err(SourceFallbackReason::UnreadableFile(target.to_path_buf()));
    }
    let mut bytes = Vec::with_capacity(opened_meta.len().min(MAX_SOURCE_FILE_BYTES) as usize);
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file_handle, MAX_SOURCE_FILE_BYTES + 1),
        &mut bytes,
    )
    .map_err(|_| SourceFallbackReason::UnreadableFile(target.to_path_buf()))?;
    if bytes.len() as u64 > MAX_SOURCE_FILE_BYTES {
        return Err(SourceFallbackReason::UnreadableFile(target.to_path_buf()));
    }
    let file =
        ry_workspace::parse_source_file(target, Some(&bytes)).map_err(|error| match error {
            ry_workspace::SourceError::Read(err) if err.kind() == std::io::ErrorKind::NotFound => {
                SourceFallbackReason::MissingFile(target.to_path_buf())
            }
            ry_workspace::SourceError::Read(_) => {
                SourceFallbackReason::UnreadableFile(target.to_path_buf())
            }
            ry_workspace::SourceError::Parse { .. } => {
                SourceFallbackReason::UnparseableFile(target.to_path_buf())
            }
        })?;
    if box_imports::rejected_by_r(&file) {
        return Err(SourceFallbackReason::UnparseableFile(target.to_path_buf()));
    }
    Ok((Arc::new(file), true))
}

/// Saved per-file checker state swapped when stepping into a sourced file or
/// refining live function returns.
struct SavedFileState {
    discarding: bool,
    path: String,
    path_arc: Arc<str>,
    native_path: Option<PathBuf>,
    source: String,
    assignment_types: Option<HashMap<Span, RType>>,
    use_capture: Option<crate::use_facts::UseCapture>,
    reference_capture: Option<Box<crate::reference_facts::ReferenceCapture>>,
    leading_dot_chains: crate::FxMap<Span, bool>,
    vacuous_guards: Vec<crate::infer::vacuous::VacuousGuard>,
    vacuous_helpers: crate::FxMap<String, crate::infer::vacuous::VacuousHelper>,
    vacuous_map_results: crate::FxMap<String, crate::infer::vacuous::VacuousMapProvenance>,
    stmt_continuations: crate::FxMap<Span, Span>,
    formal_shadows: Vec<(String, Span)>,
    formal_reads: crate::FxMap<Span, crate::FxSet<String>>,
    dynamic_closure_literals: crate::infer::dynamic_closure::DynamicClosures,
    network_guarded_spans: Vec<Span>,
    network_wrapper_cache: crate::FxMap<Span, bool>,
    assertion_probe_spans: Vec<(Span, crate::ProbeKind)>,
    guarded_null_names: Vec<String>,
    tail_unseen_exit_nulls: Vec<String>,
    shadowed_diverging_call_heads: crate::FxSet<Span>,
}

impl Checker {
    pub(crate) fn rebuild_file_indexes(&mut self, stmts: &[Stmt]) {
        self.rebuild_file_indexes_fused(stmts, false, false);
    }

    /// Single fused AST pass for Pass-3 setup: populates statement
    /// continuations, formal shadows, formal reads, vacuous-all helpers,
    /// dynamic-closure placeholders, network guard spans, and (optionally)
    /// in-file package attachments and dead top-level function signature spans.
    pub(crate) fn rebuild_file_indexes_fused(
        &mut self,
        stmts: &[Stmt],
        collect_attachments: bool,
        collect_dead_fn_sigs: bool,
    ) {
        self.vacuous_guards.clear();
        self.vacuous_helpers.clear();
        self.vacuous_map_results.clear();
        self.stmt_continuations.clear();
        if stmts.len() > 1 {
            self.stmt_continuations.reserve(stmts.len() - 1);
        }
        self.formal_shadows.clear();
        self.formal_reads.clear();
        self.assertion_probe_spans.clear();
        self.dynamic_closure_literals = Default::default();
        self.network_guarded_spans.clear();
        self.network_wrapper_cache.clear();

        let track_dead_fn_sigs = collect_dead_fn_sigs
            && stmts.iter().any(|stmt| {
                matches!(
                    stmt,
                    Stmt::Assign {
                        target: Expr::Ident { .. },
                        value: Expr::Function { .. },
                        ..
                    }
                )
            });

        #[derive(Clone, Copy)]
        struct Ctx {
            fn_depth: usize,
            index_continuations: bool,
            in_top_stmt_chain: bool,
            in_default: bool,
            in_dollar_arg: bool,
        }

        struct Walker<'a, 'c> {
            user_stubs: &'c std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
            collect_attachments: bool,
            track_dead_fn_sigs: bool,
            every_attachments: Vec<String>,
            eager_attachments: Vec<String>,
            stmt_continuations: &'c mut crate::FxMap<Span, Span>,
            formal_shadows: &'c mut Vec<(String, Span)>,
            formal_reads: &'c mut crate::FxMap<Span, crate::FxSet<String>>,
            read_tracker: crate::infer::FormalReadTracker,
            vacuous_candidates: Vec<(&'a str, &'a [ry_core::ast::Param], &'a [Stmt])>,
            has_closure_replacement: bool,
            guard_collector: crate::infer::network::GuardIndexCollector<'a>,
            referenced: crate::FxSet<&'a str>,
        }

        impl<'a> Walker<'a, '_> {
            fn record_referenced(&mut self, name: &'a str) {
                self.referenced.insert(name);
                let sem = semantic_argument_name(name);
                self.referenced.insert(sem);
                self.referenced
                    .insert(crate::semantic_lists::bare_name(sem));
            }

            fn index_formals(&mut self, params: &'a [ry_core::ast::Param], span: Span) {
                for param in params {
                    if param.name != "..." {
                        self.formal_shadows.push((param.name.clone(), span));
                    }
                }
            }

            fn walk_stmts(&mut self, stmts: &'a [Stmt], ctx: Ctx, depth: usize) {
                if ctx.index_continuations && stmts.len() > 1 {
                    let last = crate::infer::vacuous::stmt_span(stmts.last().unwrap());
                    for index in 0..stmts.len() - 1 {
                        let start = crate::infer::vacuous::stmt_span(&stmts[index + 1]);
                        self.stmt_continuations.insert(
                            crate::infer::vacuous::stmt_span(&stmts[index]),
                            Span {
                                start: start.start,
                                end: last.end,
                                line: start.line,
                                col: start.col,
                            },
                        );
                    }
                }
                for stmt in stmts {
                    self.walk_stmt(stmt, ctx, depth);
                }
            }

            fn walk_stmt(&mut self, stmt: &'a Stmt, ctx: Ctx, depth: usize) {
                ry_core::stack::grow_depth(depth, || self.walk_stmt_inner(stmt, ctx, depth + 1));
            }

            fn walk_stmt_inner(&mut self, stmt: &'a Stmt, ctx: Ctx, depth: usize) {
                match stmt {
                    Stmt::Assign {
                        target,
                        value,
                        span,
                    } => {
                        if !ctx.in_default {
                            if ctx.fn_depth == 0 {
                                self.guard_collector.note_top_level_assign(target, *span);
                            }
                            if !self.has_closure_replacement
                                && crate::infer::dynamic_closure::is_closure_replacement_target(
                                    target,
                                )
                            {
                                self.has_closure_replacement = true;
                            }
                            if ctx.in_top_stmt_chain
                                && let (Some(name), Expr::Function { params, body, .. }) =
                                    (binding_name(target), value)
                                && params.len() == 1
                                && params[0].name != "..."
                                && body.len() == 1
                            {
                                self.vacuous_candidates.push((name, params, body));
                            }
                        }
                        let target_ctx = Ctx {
                            index_continuations: false,
                            in_top_stmt_chain: false,
                            ..ctx
                        };
                        let plain_ident_target = matches!(target, Expr::Ident { .. });
                        self.walk_assign_target(target, target_ctx, plain_ident_target, depth);
                        self.walk_expr(
                            value,
                            Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Stmt::Expr(expression) => {
                        self.walk_expr(
                            expression,
                            Ctx {
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                    }
                    Stmt::If {
                        cond,
                        then,
                        else_,
                        span,
                    } => {
                        if !ctx.in_default {
                            self.guard_collector
                                .note_if_stmt(cond, then, else_.as_deref(), *span);
                        }
                        self.walk_expr(
                            cond,
                            Ctx {
                                index_continuations: false,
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
                        name,
                        iter,
                        body,
                        span,
                        ..
                    } => {
                        self.walk_expr(
                            iter,
                            Ctx {
                                index_continuations: false,
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        let pushed = self.read_tracker.enter_for_body(name, *span);
                        self.walk_stmts(body, ctx, depth);
                        if pushed {
                            self.read_tracker.exit_for_body();
                        }
                    }
                    Stmt::While { cond, body, .. } => {
                        self.walk_expr(
                            cond,
                            Ctx {
                                index_continuations: false,
                                in_top_stmt_chain: false,
                                ..ctx
                            },
                            depth,
                        );
                        self.walk_stmts(body, ctx, depth);
                    }
                    Stmt::FunctionDef { params, body, span } => {
                        self.walk_function(params, body, *span, ctx, depth);
                    }
                    Stmt::Return { value, .. } => {
                        if let Some(value) = value {
                            self.walk_expr(
                                value,
                                Ctx {
                                    index_continuations: false,
                                    in_top_stmt_chain: false,
                                    ..ctx
                                },
                                depth,
                            );
                        }
                    }
                }
            }

            fn walk_function(
                &mut self,
                params: &'a [ry_core::ast::Param],
                body: &'a [Stmt],
                span: Span,
                ctx: Ctx,
                depth: usize,
            ) {
                if ctx.index_continuations {
                    self.index_formals(params, span);
                }
                if !ctx.in_default {
                    self.guard_collector.note_function(params, body, span);
                }
                self.read_tracker.enter_function(params, span);
                let default_ctx = Ctx {
                    fn_depth: ctx.fn_depth + 1,
                    index_continuations: false,
                    in_top_stmt_chain: false,
                    in_default: true,
                    in_dollar_arg: false,
                };
                for param in params {
                    if let Some(default) = &param.default {
                        self.walk_expr(default, default_ctx, depth);
                    }
                }
                self.walk_stmts(
                    body,
                    Ctx {
                        fn_depth: ctx.fn_depth + 1,
                        in_top_stmt_chain: false,
                        ..ctx
                    },
                    depth,
                );
                self.read_tracker.exit_function(self.formal_reads);
            }

            fn walk_assign_target(
                &mut self,
                target: &'a Expr,
                ctx: Ctx,
                skip_dead_fn_ident: bool,
                depth: usize,
            ) {
                match target {
                    Expr::Ident { name, .. } => {
                        // A plain identifier assignment target is a write, not a
                        // formal read; `dead_fn_sig` skips plain `Stmt::Assign`
                        // identifier targets too.
                        if self.track_dead_fn_sigs && !ctx.in_dollar_arg && !skip_dead_fn_ident {
                            self.record_referenced(name);
                        }
                    }
                    Expr::Index {
                        base, kind, args, ..
                    } => {
                        self.walk_assign_target(base, ctx, false, depth);
                        let is_dollar = matches!(
                            kind,
                            ry_core::ast::IndexKind::Dollar | ry_core::ast::IndexKind::Slot
                        );
                        let arg_ctx = Ctx {
                            in_dollar_arg: ctx.in_dollar_arg || is_dollar,
                            ..ctx
                        };
                        for arg in args {
                            self.walk_expr(&arg.value, arg_ctx, depth);
                        }
                    }
                    other => self.walk_expr(other, ctx, depth),
                }
            }

            fn walk_expr(&mut self, expr: &'a Expr, ctx: Ctx, depth: usize) {
                match expr {
                    Expr::Logical(_, _)
                    | Expr::Integer(_, _)
                    | Expr::Double(_, _)
                    | Expr::String(_, _)
                    | Expr::Null(_)
                    | Expr::Na(_, _)
                    | Expr::Unknown(_)
                    | Expr::Missing(_) => {}
                    Expr::Ident { name, .. } => {
                        if !ctx.in_dollar_arg {
                            if self.track_dead_fn_sigs {
                                self.record_referenced(name);
                            }
                            self.read_tracker.note_ident(name);
                        }
                    }
                    _ => ry_core::stack::grow_depth(depth, || {
                        self.walk_expr_inner(expr, ctx, depth + 1);
                    }),
                }
            }

            fn walk_expr_inner(&mut self, expr: &'a Expr, ctx: Ctx, depth: usize) {
                match expr {
                    Expr::Call { func, args, .. } => {
                        if self.collect_attachments
                            && !ctx.in_default
                            && let Some(call_name) = binding_name(func)
                            && let Some(parsed) =
                                ry_workspace::parse_attach_call(call_name, args, |_| true)
                        {
                            for (package, _) in parsed.attached_entries(self.user_stubs) {
                                if !self.every_attachments.iter().any(|seen| seen == package) {
                                    self.every_attachments.push(package.to_owned());
                                }
                                if ctx.fn_depth == 0
                                    && !self.eager_attachments.iter().any(|seen| seen == package)
                                {
                                    self.eager_attachments.push(package.to_owned());
                                }
                            }
                        }
                        if !ctx.in_dollar_arg {
                            if self.track_dead_fn_sigs
                                && let Expr::String(name, _) = func.as_ref()
                            {
                                self.record_referenced(name);
                            }
                            self.read_tracker.note_call(func, args);
                        }
                        self.walk_expr(func, ctx, depth);
                        for arg in args {
                            self.walk_expr(&arg.value, ctx, depth);
                        }
                    }
                    Expr::BinOp { op, lhs, rhs, span } => {
                        if !ctx.in_default {
                            match op {
                                ry_core::ast::BinOpKind::Assign
                                | ry_core::ast::BinOpKind::SuperAssign
                                    if ctx.fn_depth == 0 =>
                                {
                                    self.guard_collector.note_top_level_assign(lhs, *span);
                                }
                                ry_core::ast::BinOpKind::AndAnd | ry_core::ast::BinOpKind::OrOr => {
                                    self.guard_collector.note_short_circuit(*op, lhs, rhs);
                                }
                                _ => {}
                            }
                        }
                        self.walk_expr(lhs, ctx, depth);
                        self.walk_expr(rhs, ctx, depth);
                    }
                    Expr::UnaryOp { expr, .. } => self.walk_expr(expr, ctx, depth),
                    Expr::Index {
                        base, kind, args, ..
                    } => {
                        self.walk_expr(base, ctx, depth);
                        let is_dollar = matches!(
                            kind,
                            ry_core::ast::IndexKind::Dollar | ry_core::ast::IndexKind::Slot
                        );
                        let arg_ctx = Ctx {
                            in_dollar_arg: ctx.in_dollar_arg || is_dollar,
                            ..ctx
                        };
                        for arg in args {
                            self.walk_expr(&arg.value, arg_ctx, depth);
                        }
                    }
                    Expr::Function {
                        params, body, span, ..
                    } => {
                        self.walk_function(params, body, *span, ctx, depth);
                    }
                    Expr::Block { body, .. } => {
                        self.walk_stmts(body, ctx, depth);
                    }
                    Expr::If {
                        cond, then, else_, ..
                    } => {
                        if !ctx.in_default {
                            self.guard_collector
                                .note_if_expr(cond, then, else_.as_deref());
                        }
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

        let mut walker = Walker {
            user_stubs: &self.user_stubs,
            collect_attachments,
            track_dead_fn_sigs,
            every_attachments: Vec::new(),
            eager_attachments: Vec::new(),
            stmt_continuations: &mut self.stmt_continuations,
            formal_shadows: &mut self.formal_shadows,
            formal_reads: &mut self.formal_reads,
            read_tracker: crate::infer::FormalReadTracker::default(),
            vacuous_candidates: Vec::new(),
            has_closure_replacement: false,
            guard_collector: crate::infer::network::GuardIndexCollector::default(),
            referenced: crate::FxSet::default(),
        };
        ry_core::stack::grow(|| {
            walker.walk_stmts(
                stmts,
                Ctx {
                    fn_depth: 0,
                    index_continuations: true,
                    in_top_stmt_chain: true,
                    in_default: false,
                    in_dollar_arg: false,
                },
                1,
            );
        });

        let Walker {
            every_attachments,
            eager_attachments,
            vacuous_candidates,
            has_closure_replacement,
            guard_collector,
            referenced,
            ..
        } = walker;

        if collect_attachments {
            self.apply_raw_attachments(stmts, every_attachments, eager_attachments);
        }
        if track_dead_fn_sigs {
            for stmt in stmts {
                if let Stmt::Assign {
                    target: Expr::Ident { name, .. },
                    value: Expr::Function { span, .. },
                    ..
                } = stmt
                {
                    let sem = semantic_argument_name(name);
                    if !referenced.contains(name.as_str())
                        && !referenced.contains(sem)
                        && self.fn_table.functions.binds(sem)
                    {
                        self.dead_fn_sig_spans.insert(*span);
                    }
                }
            }
        }
        self.index_vacuous_helper_candidates(&vacuous_candidates);
        if has_closure_replacement {
            crate::infer::dynamic_closure::index_dynamic_closure_literals(
                stmts,
                &mut self.dynamic_closure_literals,
            );
        }
        guard_collector.finish(&self.stmt_continuations, &mut self.network_guarded_spans);
    }
    /// Whether `function` is the unique live definition bound to `name` at
    /// this execution point in script-entrypoint mode (grounded in
    /// `(source_path, definition_span)` and rejecting lexical shadows such as
    /// function parameters or local bindings).
    pub(crate) fn script_entrypoint_binds(
        &self,
        name: &str,
        function: &crate::UserFn,
        scope: &Scope,
    ) -> bool {
        if scope.is_parameter(name)
            || (scope.get(name).is_some()
                && scope.lexical_definition(name) != Some(function.definition_span))
        {
            return false;
        }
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
        graph: Option<Arc<ScriptSourceGraph>>,
    ) -> (Scope, ScriptEntrypointReport) {
        self.diagnostics.clear();
        self.fn_table = Arc::new(FnTable::default());
        self.return_slots = Arc::new(ReturnSlots::default());
        self.known_vars = Arc::new(crate::FxSet::default());
        self.clear_fn_table_caches();
        let (invalid_source, semantic_start, mut scope) = self.begin_file_emit(file, false);
        let entry_id = entry_identity(file);
        let graph = match graph {
            Some(graph) => graph,
            None => {
                let formals = self.source_formals();
                Arc::new(ScriptSourceGraph::build(options, &sources, &formals))
            }
        };
        let deferred_globals = graph.deferred_globals_for(&entry_id);
        self.superassigned_captures.push(Default::default());
        self.script_entrypoint = Some(ScriptEntrypointState::new(
            entry_id,
            options,
            sources,
            graph,
            deferred_globals,
        ));

        for stmt in &file.stmts {
            self.walk_script_top_level_stmt(stmt, &mut scope);
        }
        self.symbol_resolve_deferred_calls();

        let report = self
            .script_entrypoint
            .take()
            .expect("script entrypoint state installed")
            .into_report();
        self.superassigned_captures.pop();

        self.finish_file_emit(file, invalid_source, semantic_start, &scope);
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

    fn source_dispatch_uncertain(&self, func: &Expr, scope: &Scope) -> bool {
        let Some(raw_name) = callee_name(func) else {
            return false;
        };
        let semantic_name = scope.function_alias(&raw_name).unwrap_or(&raw_name);
        if semantic_name != "source" {
            return false;
        }
        scope.search_path_unknown
            || self
                .script_entrypoint
                .as_ref()
                .is_some_and(|state| state.opaque_source_seen)
    }

    fn record_uncertain_source_call(
        &mut self,
        args: &[Arg],
        span: Span,
        scope: &mut Scope,
    ) -> RType {
        let caller_path = self.path.clone();
        for arg in args {
            let _ = self.infer(&arg.value, scope);
        }
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.opaque_source_seen = false;
            state.events.push(SourceEvent {
                caller_path,
                span,
                target_path: None,
                chdir: false,
                fallback: Some(SourceFallbackReason::UncertainSource),
            });
        }
        self.degrade_script_source_effect(scope);
        RType::new(Mode::List, Length::Unknown)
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
            if self.source_dispatch_uncertain(func, scope) {
                let _ = self.record_uncertain_source_call(args, *span, scope);
            } else {
                let _ = self.expand_script_source_call(args, *span, scope);
            }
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
            let result = if self.source_dispatch_uncertain(func, scope) {
                self.record_uncertain_source_call(args, *span, scope)
            } else {
                self.expand_script_source_call(args, *span, scope)
            };
            if let Some(name) = binding_name(target) {
                self.remove_script_live_def(name);
            }
            self.assign_target(target, result, scope);
            if let Some(name) = binding_name(target) {
                self.record_symbol_binding(name, crate::infer::span_of(target), None);
            }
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
            let effects = body_script_effects(body);
            let _ = self.record_fn(raw_name.clone(), params, body.clone(), *span);
            self.clear_fn_table_caches();
            if let Some(state) = self.script_entrypoint.as_mut() {
                state.live_defs.insert(raw_name.clone(), id);
                if effects.has_source || effects.has_setwd {
                    state.fn_effects.insert(raw_name.clone(), effects);
                } else {
                    state.fn_effects.remove(&raw_name);
                }
                state.record_syntactic_refs(&raw_name, params, body);
            }
            self.record_symbol_binding(&raw_name, crate::infer::span_of(target), Some(*span));
            self.script_refine_live_fns(&raw_name);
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
        let overwritten = if let Stmt::Assign {
            target,
            value,
            span,
        } = stmt
        {
            binding_name(target).map(|name| {
                (
                    name.to_string(),
                    crate::infer::span_of(target),
                    crate::symbols::is_super_assign_stmt(*span, value),
                )
            })
        } else {
            None
        };
        self.walk_stmt(stmt, scope, None);
        if let Some((name, target_span, is_super)) = overwritten
            && self.enclosing_formals.is_empty()
            && scope.is_file_frame()
        {
            if !is_super {
                self.remove_script_live_def(&name);
                if self.discarding {
                    self.record_symbol_binding(&name, target_span, None);
                }
            }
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
            let semantic = semantic_argument_name(name);
            if let Some(state) = self.script_entrypoint.as_mut() {
                state.fn_effects.remove(name);
                state.refinement_deps.remove(name);
                if semantic != name {
                    state.live_defs.remove(semantic);
                    state.fn_effects.remove(semantic);
                    state.refinement_deps.remove(semantic);
                }
            }
            if semantic != name {
                let _ = Arc::make_mut(&mut self.fn_table)
                    .functions
                    .remove_live(semantic);
            }
            self.clear_fn_table_caches();
        }
    }

    /// Incrementally refine `changed_name` and its live reverse callers using
    /// `run_fixpoint_scoped`, avoiding O(N^2) full-table sweeps when a script
    /// defines many top-level functions.
    fn script_refine_live_fns(&mut self, changed_name: &str) {
        if self.fn_table.functions.len() == 0 {
            return;
        }
        let affected = self.script_refinement_scope(changed_name);
        if affected.is_empty() {
            return;
        }
        let saved = self.save_file_state(true);
        let prev_deps = self.refinement_dependencies.replace(HashMap::new());
        let prev_refining = if let Some(state) = self.script_entrypoint.as_mut() {
            let prev = state.in_refinement_walk;
            state.in_refinement_walk = true;
            state.enter_fn_body();
            prev
        } else {
            false
        };
        self.run_fixpoint_scoped(Some(&affected));
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.leave_fn_body();
            state.in_refinement_walk = prev_refining;
        }
        let recorded = self.refinement_dependencies.take().unwrap_or_default();
        self.refinement_dependencies = prev_deps;
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.refinement_deps.extend(recorded);
            state
                .refinement_deps
                .retain(|name, _| self.fn_table.functions.binds(name));
        }
        self.restore_file_state(saved);
    }

    fn script_refinement_scope(&self, changed_name: &str) -> HashSet<String> {
        let mut affected = HashSet::new();
        if !self.fn_table.functions.binds(changed_name) {
            return affected;
        }
        let Some(state) = self.script_entrypoint.as_ref() else {
            return affected;
        };
        let methods = crate::fixpoint::s3_evaluation_methods(&self.fn_table);
        let mut callers: HashMap<&str, HashSet<&str>> = HashMap::new();
        for (caller, deps) in &state.refinement_deps {
            for dep in deps {
                callers
                    .entry(dep.as_str())
                    .or_default()
                    .insert(caller.as_str());
            }
        }
        for (generic, method_names) in &methods {
            for method in method_names {
                callers
                    .entry(method.as_str())
                    .or_default()
                    .insert(generic.as_str());
            }
        }
        let mut queue = vec![changed_name.to_string()];
        affected.insert(changed_name.to_string());
        while let Some(callee) = queue.pop() {
            let semantic = semantic_argument_name(&callee);
            let reverse_obs = callers.get(callee.as_str()).into_iter().flatten().copied();
            let reverse_syn = state
                .syntactic_callers
                .get(&callee)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .chain(
                    (semantic != callee)
                        .then(|| state.syntactic_callers.get(semantic))
                        .flatten()
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            for caller in reverse_obs.chain(reverse_syn) {
                if self.fn_table.functions.binds(caller) && affected.insert(caller.to_string()) {
                    queue.push(caller.to_string());
                }
            }
        }
        affected
    }

    pub(crate) fn source_formals(&self) -> Vec<&str> {
        self.typeshed
            .function("source")
            .map(|sig| sig.params.iter().map(|p| p.name.as_str()).collect())
            .unwrap_or_default()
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
        self.clear_fn_table_caches();
        if let Some(state) = self.script_entrypoint.as_mut() {
            state.fn_effects.clear();
            state.refinement_deps.clear();
            state.syntactic_callers.clear();
        }
    }

    fn expand_script_source_call(&mut self, args: &[Arg], span: Span, scope: &mut Scope) -> RType {
        let caller_path = self.path.clone();
        let formals = self.source_formals();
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

        let (target, sources, graph, preflight_error) = {
            let state = self
                .script_entrypoint
                .as_mut()
                .expect("script entrypoint state active");
            let is_absolute = Path::new(&file_raw).is_absolute();
            let target = resolve_source_path(&state.working_dir, &file_raw);
            let error = if !is_absolute && state.working_dir_unknown {
                Some(SourceFallbackReason::UnknownWorkingDir)
            } else if state.active_stack.contains(&target) {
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
            (
                target,
                Arc::clone(&state.sources),
                state.graph.clone(),
                error,
            )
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

        let (sourced, _) =
            match load_source_file(&target, &sources, graph.as_deref().map(|g| &g.parsed_disk)) {
                Ok(loaded) => loaded,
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
        self.symbol_record_sourced_file(&sourced);
        self.set_path(&sourced.path);
        self.native_path.clone_from(&sourced.native_path);
        self.source.clone_from(&sourced.source);
        self.rebuild_file_indexes(&sourced.stmts);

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
                        span: crate::infer::vacuous::stmt_span(stmt),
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
            path_arc: std::mem::replace(&mut self.path_arc, Arc::from("")),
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
            network_wrapper_cache: std::mem::take(&mut self.network_wrapper_cache),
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
        self.path_arc = saved.path_arc;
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
        self.network_wrapper_cache = saved.network_wrapper_cache;
        self.assertion_probe_spans = saved.assertion_probe_spans;
        self.guarded_null_names = saved.guarded_null_names;
        self.tail_unseen_exit_nulls = saved.tail_unseen_exit_nulls;
        self.shadowed_diverging_call_heads = saved.shadowed_diverging_call_heads;
    }
}
