//! Resolved symbol identity and cross-file navigation facts.
//!
//! Captured only on request (never during batch checking), directly from the
//! checker's semantic walk so every definition and reference comes from actual
//! scope, shadowing, namespace, and `source()` resolution -- never from
//! identifier spelling alone.
//!
//! Designed to stay well-typed and reusable for downstream cross-file analyses
//! such as value-origin related spans (#581).

use crate::definitions::{Callee, FunctionId};
use crate::infer::call::callee_name;
use crate::infer::match_arguments;
use crate::infer::semantic_argument_name;
use crate::semantic_lists::{bare_name, is_base_qualified};
use crate::{Checker, Scope};
use ry_core::Span;
use ry_core::ast::{Arg, BinOpKind, Expr, Param, SourceFile, Stmt};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[cfg(test)]
mod tests;

/// What syntactic form introduced a binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolKind {
    /// A named function definition (`f <- function(...) ...`).
    Function,
    /// A variable binding (`x <- expr`, `x = expr`, `for (x in ...)`).
    Variable,
    /// A formal parameter of a function (`function(x, ...)`).
    Parameter,
}

/// Stable, project-level identity of a resolved binding, anchored at its
/// defining file and exact source span.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SymbolId {
    /// Display path of the file containing the definition.
    pub path: String,
    /// Byte span of the defining identifier token in `path`.
    pub definition_span: Span,
    /// What syntactic form introduced this binding.
    pub kind: SymbolKind,
}

impl SymbolId {
    pub fn new(path: impl Into<String>, definition_span: Span, kind: SymbolKind) -> Self {
        Self {
            path: path.into(),
            definition_span,
            kind,
        }
    }

    /// Sort key for deterministic ordering across files and spans.
    pub fn sort_key(&self) -> (&str, usize, usize, SymbolKind) {
        (
            &self.path,
            self.definition_span.start,
            self.definition_span.end,
            self.kind,
        )
    }
}

/// A concrete source location returned by navigation queries.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SymbolLocation {
    pub path: String,
    pub span: Span,
}

impl SymbolLocation {
    pub fn new(path: impl Into<String>, span: Span) -> Self {
        Self {
            path: path.into(),
            span,
        }
    }

    /// Sort key for deterministic ordering by `(path, span.start, span.end)`.
    pub fn sort_key(&self) -> (&str, usize, usize) {
        (&self.path, self.span.start, self.span.end)
    }
}

/// A recorded binding definition in one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolDefinition {
    pub id: SymbolId,
    pub name: String,
    pub span: Span,
    pub kind: SymbolKind,
    /// `true` if introduced in the file's top-level frame (visible to other
    /// files in pooled/package mode or via `source()` in script-entrypoint mode).
    pub is_top_level: bool,
}

/// A recorded reference to a resolved [`SymbolId`] in one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolReference {
    pub target: SymbolId,
    pub span: Span,
    /// `true` for a same-frame reassignment (`x <- 2` after `x <- 1`) or
    /// superassignment (`x <<- 2`) targeting an enclosing binding.
    pub is_write: bool,
}

/// Per-file symbol navigation facts captured during one semantic walk.
#[derive(Clone, Debug, Default)]
pub struct FileSymbolFacts {
    pub definitions: Vec<SymbolDefinition>,
    pub references: Vec<SymbolReference>,
}

impl FileSymbolFacts {
    /// Find the resolved symbol under byte `offset` (definition site or
    /// reference/call site), preferring the innermost matching span.
    pub fn symbol_at(&self, offset: usize) -> Option<&SymbolId> {
        let contains = |span: &Span| span.start <= offset && offset < span.end;
        let width = |span: &Span| span.end.saturating_sub(span.start);

        let def = self
            .definitions
            .iter()
            .filter(|d| contains(&d.span))
            .min_by_key(|d| width(&d.span));
        let reference = self
            .references
            .iter()
            .filter(|r| contains(&r.span))
            .min_by_key(|r| width(&r.span));

        match (def, reference) {
            (Some(d), Some(r)) if width(&d.span) <= width(&r.span) => Some(&d.id),
            (_, Some(r)) => Some(&r.target),
            (Some(d), None) => Some(&d.id),
            (None, None) => None,
        }
    }

    /// Find the recorded definition entry for `id` if it lives in this file.
    pub fn definition_for(&self, id: &SymbolId) -> Option<&SymbolDefinition> {
        self.definitions.iter().find(|d| &d.id == id)
    }

    /// Check whether `id` was declared in the file's top-level frame.
    /// Defaults to `true` when unknown so callers conservatively scan cross-file.
    pub fn is_top_level(&self, id: &SymbolId) -> bool {
        self.definition_for(id).is_none_or(|d| d.is_top_level)
    }
}

/// Canonical lexical key for symbol storage and lookup (strips matching
/// surrounding quotes/backticks so `` `x` `` and `x` share one slot).
fn canonical_key(name: &str) -> &str {
    semantic_argument_name(name)
}

/// Whether a `Stmt::Assign` lowers a statement-position `<<-` / `->>`
/// superassignment (whose `value` wraps a `SuperAssign` marker spanning the
/// entire statement).
pub(crate) fn is_super_assign_stmt(stmt_span: Span, value: &Expr) -> bool {
    matches!(
        value,
        Expr::BinOp {
            op: BinOpKind::SuperAssign,
            span: marker_span,
            ..
        } if *marker_span == stmt_span
    )
}

/// Unwrap a chain of right-nested assignments (`f <- g <- function(...) ...`)
/// to locate the underlying function literal's span, if any.
pub(crate) fn unwrap_fn_literal_span(mut expr: &Expr) -> Option<Span> {
    loop {
        match expr {
            Expr::Function { span, .. } => return Some(*span),
            Expr::BinOp {
                op: BinOpKind::Assign,
                rhs,
                ..
            } => expr = rhs,
            _ => return None,
        }
    }
}

/// Project-wide top-level symbol table built once per query in pooled/package
/// mode from the project's canonical file order (e.g. `DESCRIPTION` `Collate:`).
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectSymbols {
    /// Maps `FunctionId -> (canonical_binding_name -> SymbolId)`, so chained
    /// assignments (`f <- g <- function(...)`) keep distinct identities for
    /// `f` and `g` and lookups avoid cloning `FunctionId` or binding names.
    pub(crate) fn_ids: HashMap<FunctionId, HashMap<String, SymbolId>>,
    /// Maps `(source_package, canonical_binding_name)` to the winning top-level
    /// variable [`SymbolId`]. Within a single file the first definition wins
    /// (matching `record_symbol_binding`); later files in project order
    /// override earlier files.
    pub(crate) vars: HashMap<(Option<String>, String), SymbolId>,
}

impl ProjectSymbols {
    /// Collect top-level function name spans and variable definitions from
    /// `files` in canonical project order, descending into supported control
    /// flow (`if`, `for`, `while`, braced blocks) while skipping function
    /// bodies.
    pub(crate) fn from_files<'a>(
        files: &[(String, Arc<SourceFile>)],
        package_of: impl Fn(&str) -> Option<&'a str>,
    ) -> Self {
        let mut symbols = Self::default();
        for (path, file) in files {
            let pkg = package_of(path).map(str::to_string);
            let mut file_vars: HashMap<(Option<String>, String), SymbolId> = HashMap::new();
            collect_top_level_stmts(
                &file.stmts,
                &mut symbols,
                &mut file_vars,
                path,
                &file.source,
                pkg.as_deref(),
            );
            // Later files in project order override earlier files, while
            // within each file the first assignment stays canonical.
            symbols.vars.extend(file_vars);
        }
        symbols
    }

    pub(crate) fn resolve_fn(&self, id: &FunctionId, name: Option<&str>) -> Option<&SymbolId> {
        let by_name = self.fn_ids.get(id)?;
        if let Some(name) = name
            && let Some(sym) = by_name.get(canonical_key(name))
        {
            return Some(sym);
        }
        // Fall back only when a single binding owns this literal.
        (by_name.len() == 1)
            .then(|| by_name.values().next())
            .flatten()
    }

    pub(crate) fn resolve_var(&self, namespace: Option<&str>, name: &str) -> Option<&SymbolId> {
        let pkg = namespace.map(str::to_string);
        self.vars.get(&(pkg, canonical_key(name).to_string()))
    }

    /// Resolve a bare variable for a file in `namespace`: package files see
    /// only their own package's bindings; scripts/tests (`None`) see script
    /// bindings first.
    pub(crate) fn resolve_bare_var(
        &self,
        namespace: Option<&str>,
        name: &str,
    ) -> Option<&SymbolId> {
        if let Some(id) = self.resolve_var(namespace, name) {
            return Some(id);
        }
        // In pooled non-package mode (`namespace == None`), `known_vars` pools
        // across all files in the group. Only return a match when unique
        // across non-namespaced or single-project bindings.
        if namespace.is_none() {
            let target_key = canonical_key(name);
            let mut matches = self
                .vars
                .iter()
                .filter(|((_, var_name), _)| var_name == target_key)
                .map(|(_, id)| id);
            let first = matches.next()?;
            if matches.next().is_none() {
                return Some(first);
            }
        }
        None
    }
}

fn collect_top_level_stmts(
    stmts: &[Stmt],
    symbols: &mut ProjectSymbols,
    file_vars: &mut HashMap<(Option<String>, String), SymbolId>,
    path: &str,
    source: &str,
    pkg: Option<&str>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Assign {
                target,
                value,
                span,
            } => {
                if !is_super_assign_stmt(*span, value) {
                    record_top_level_assign(symbols, file_vars, path, source, pkg, target, value);
                }
            }
            Stmt::For {
                name,
                name_span,
                body,
                ..
            } => {
                if source_matches(source, *name_span, name) {
                    let key = (pkg.map(str::to_string), canonical_key(name).to_string());
                    let id = SymbolId::new(path, *name_span, SymbolKind::Variable);
                    file_vars.entry(key).or_insert(id);
                }
                collect_top_level_stmts(body, symbols, file_vars, path, source, pkg);
            }
            Stmt::While { body, .. } => {
                collect_top_level_stmts(body, symbols, file_vars, path, source, pkg);
            }
            Stmt::If { then, else_, .. } => {
                collect_top_level_stmts(then, symbols, file_vars, path, source, pkg);
                if let Some(else_stmts) = else_ {
                    collect_top_level_stmts(else_stmts, symbols, file_vars, path, source, pkg);
                }
            }
            Stmt::Expr(expr) => {
                collect_top_level_expr(expr, symbols, file_vars, path, source, pkg);
            }
            // Do not descend into function bodies (inner scopes).
            Stmt::FunctionDef { .. } | Stmt::Return { .. } => {}
        }
    }
}

fn collect_top_level_expr(
    expr: &Expr,
    symbols: &mut ProjectSymbols,
    file_vars: &mut HashMap<(Option<String>, String), SymbolId>,
    path: &str,
    source: &str,
    pkg: Option<&str>,
) {
    match expr {
        Expr::Block { body, .. } => {
            collect_top_level_stmts(body, symbols, file_vars, path, source, pkg);
        }
        Expr::If { then, else_, .. } => {
            collect_top_level_expr(then, symbols, file_vars, path, source, pkg);
            if let Some(else_expr) = else_ {
                collect_top_level_expr(else_expr, symbols, file_vars, path, source, pkg);
            }
        }
        Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            rhs,
            ..
        } => {
            record_top_level_assign(symbols, file_vars, path, source, pkg, lhs, rhs);
        }
        _ => {}
    }
}

fn record_top_level_assign(
    symbols: &mut ProjectSymbols,
    file_vars: &mut HashMap<(Option<String>, String), SymbolId>,
    path: &str,
    source: &str,
    pkg: Option<&str>,
    target: &Expr,
    value: &Expr,
) {
    let (name, span) = match target {
        Expr::Ident { name, span } | Expr::String(name, span) => (name.as_str(), *span),
        _ => return,
    };
    if !source_matches(source, span, name) {
        return;
    }
    match value {
        Expr::Function { span: fn_span, .. } => {
            let fn_id = FunctionId::new(path, *fn_span);
            let sym_id = SymbolId::new(path, span, SymbolKind::Function);
            symbols
                .fn_ids
                .entry(fn_id)
                .or_default()
                .entry(canonical_key(name).to_string())
                .or_insert(sym_id);
        }
        Expr::BinOp {
            op: BinOpKind::Assign,
            lhs,
            rhs,
            ..
        } => {
            // Chained assignment: `f <- g <- function(...) ...`.
            record_top_level_assign(symbols, file_vars, path, source, pkg, lhs, rhs);
            if let Some(fn_span) = unwrap_fn_literal_span(rhs) {
                let fn_id = FunctionId::new(path, fn_span);
                let sym_id = SymbolId::new(path, span, SymbolKind::Function);
                symbols
                    .fn_ids
                    .entry(fn_id)
                    .or_default()
                    .entry(canonical_key(name).to_string())
                    .or_insert(sym_id);
            } else {
                let key = (pkg.map(str::to_string), canonical_key(name).to_string());
                let id = SymbolId::new(path, span, SymbolKind::Variable);
                file_vars.entry(key).or_insert(id);
            }
        }
        Expr::Block { .. } | Expr::If { .. } => {
            let key = (pkg.map(str::to_string), canonical_key(name).to_string());
            let id = SymbolId::new(path, span, SymbolKind::Variable);
            file_vars.entry(key).or_insert(id);
            collect_top_level_expr(value, symbols, file_vars, path, source, pkg);
        }
        _ => {
            let key = (pkg.map(str::to_string), canonical_key(name).to_string());
            let id = SymbolId::new(path, span, SymbolKind::Variable);
            file_vars.entry(key).or_insert(id);
        }
    }
}

/// Whether `source[span]` matches `name` (ignoring surrounding quotes/whitespace).
fn source_matches(source: &str, span: Span, name: &str) -> bool {
    if span.start >= span.end {
        return false;
    }
    let Some(written) = source.get(span.start..span.end) else {
        return false;
    };
    fn stripped(text: &str) -> impl Iterator<Item = char> + '_ {
        text.chars()
            .filter(|c| !c.is_whitespace() && !matches!(c, '`' | '"' | '\''))
    }
    stripped(written).eq(stripped(name))
}

/// Whether `scope` is inside an NSE / data-mask / unseen-callee argument where
/// bare identifiers may be column names rather than lexical variable reads.
fn in_nse_context(scope: &Scope) -> bool {
    scope.data_mask.is_some()
        || scope.data_mask_unknown
        || scope.data_mask_columns_first()
        || scope.unseen_callee_argument
}

/// Deferred dynamic binding invalidation computed before evaluating a call's
/// arguments and applied after they finish (so `assign("x", x + 1L)` still
/// resolves the RHS read of `x` to the pre-existing binding).
#[derive(Clone, Debug)]
pub(crate) enum PendingDynamicEffect {
    Names(Vec<String>),
    Frame,
}

#[derive(Clone, Default)]
struct FrameBindings {
    /// Bindings defined directly in this frame (local to the frame), keyed by
    /// [`canonical_key`].
    local: HashMap<String, SymbolId>,
    /// Shadowed/unknown markers (e.g. `deferred_captures`, `local()`/`pipe`
    /// pronouns, or `assign("x", ...)`) that must not fall through to an
    /// enclosing frame or project-wide table. Keyed by [`canonical_key`].
    shadowed: HashSet<String>,
    /// Set when a dynamic binding installer (`assign(var, ...)`, `list2env`,
    /// etc.) may have rewritten any name in this frame.
    invalidated: bool,
}

/// Active capture state while walking one file with symbol navigation enabled.
pub(crate) struct SymbolCapture {
    /// Project-level symbols shared across files in pooled/package mode.
    project: Arc<ProjectSymbols>,
    /// Dynamic map of `FunctionId -> (canonical_name -> SymbolId)` populated
    /// during `script-entrypoint` `source()` expansion and top-level registration.
    sourced_fn_ids: HashMap<FunctionId, HashMap<String, SymbolId>>,
    /// Exact `SourceFile` snapshots loaded via `source()` during this walk so
    /// LSP range conversion uses the exact text that produced the spans.
    sourced_files: HashMap<String, Arc<SourceFile>>,
    /// Lexical frame stack: index 0 is the file's top-level frame; each
    /// child execution scope pushes a frame and pops on exit.
    frames: Vec<FrameBindings>,
    /// Saved frame snapshots for defaults restoration.
    saved_frames: Vec<FrameBindings>,
    /// Function literal spans already walked with symbol capture enabled, so
    /// expression-position and callback walkers never double-record a body.
    walked_fn_bodies: HashSet<Span>,
    /// Span of a direct `Stmt::Assign` function-literal RHS currently being
    /// inferred, so `Expr::Function` defers to `enter_function_body` (which
    /// runs with the binding name and S3 context).
    deferred_fn_span: Option<Span>,
    /// Unresolved bare call heads observed inside deferred function bodies
    /// during `script-entrypoint` mode, resolved once the file's top-level
    /// bindings finish executing (`caller <- function() late_helper(); late_helper <- function() 1L`).
    deferred_calls: Vec<(String, Span)>,
    /// Recorded definitions for the target file.
    definitions: Vec<SymbolDefinition>,
    /// Recorded references for the target file.
    references: Vec<SymbolReference>,
}

impl SymbolCapture {
    pub(crate) fn new(project: Arc<ProjectSymbols>) -> Self {
        Self {
            project,
            sourced_fn_ids: HashMap::new(),
            sourced_files: HashMap::new(),
            frames: vec![FrameBindings::default()],
            saved_frames: Vec::new(),
            walked_fn_bodies: HashSet::new(),
            deferred_fn_span: None,
            deferred_calls: Vec::new(),
            definitions: Vec::new(),
            references: Vec::new(),
        }
    }

    fn is_top_level(&self) -> bool {
        self.frames.len() <= 1
    }

    fn current_frame_mut(&mut self) -> &mut FrameBindings {
        self.frames
            .last_mut()
            .expect("symbol capture always has a top-level frame")
    }

    /// Look up `name` from innermost frame outward.
    /// Returns `Some(Some(id))` for a resolved lexical binding,
    /// `Some(None)` if shadowed or invalidated in this/an enclosing frame,
    /// or `None` if not bound in any lexical frame.
    fn lookup_lexical(&self, name: &str) -> Option<Option<&SymbolId>> {
        let key = canonical_key(name);
        for frame in self.frames.iter().rev() {
            if let Some(id) = frame.local.get(key) {
                return Some(Some(id));
            }
            if frame.invalidated || frame.shadowed.contains(key) {
                return Some(None);
            }
        }
        None
    }

    /// Look up `name` strictly in enclosing frames (excluding the current
    /// frame), matching R's `<<-` superassignment lookup.
    fn lookup_enclosing(&self, name: &str) -> Option<Option<&SymbolId>> {
        if self.frames.len() <= 1 {
            return None;
        }
        let key = canonical_key(name);
        for frame in self.frames[..self.frames.len() - 1].iter().rev() {
            if let Some(id) = frame.local.get(key) {
                return Some(Some(id));
            }
            if frame.invalidated || frame.shadowed.contains(key) {
                return Some(None);
            }
        }
        None
    }

    fn lookup_in_current_frame(&self, name: &str) -> Option<&SymbolId> {
        let key = canonical_key(name);
        self.frames.last()?.local.get(key)
    }

    fn resolve_fn_symbol(&self, id: &FunctionId, name: Option<&str>) -> Option<&SymbolId> {
        if let Some(by_name) = self.sourced_fn_ids.get(id) {
            if let Some(name) = name
                && let Some(sym) = by_name.get(canonical_key(name))
            {
                return Some(sym);
            }
            if let Some(sym) = self.project.resolve_fn(id, name) {
                return Some(sym);
            }
            return (by_name.len() == 1)
                .then(|| by_name.values().next())
                .flatten();
        }
        self.project.resolve_fn(id, name)
    }

    pub(crate) fn push_frame(&mut self) {
        self.frames.push(FrameBindings::default());
    }

    pub(crate) fn pop_frame(&mut self) {
        if self.frames.len() > 1 {
            self.frames.pop();
        }
    }

    pub(crate) fn save_frame(&mut self) {
        if let Some(frame) = self.frames.last() {
            self.saved_frames.push(frame.clone());
        }
    }

    pub(crate) fn restore_frame(&mut self) {
        if let (Some(saved), Some(current)) = (self.saved_frames.pop(), self.frames.last_mut()) {
            *current = saved;
        }
    }

    pub(crate) fn mark_shadowed(&mut self, name: &str) {
        let key = canonical_key(name);
        let frame = self.current_frame_mut();
        if !frame.local.contains_key(key) {
            frame.shadowed.insert(key.to_string());
        }
    }

    pub(crate) fn invalidate_binding(&mut self, name: &str) {
        let key = canonical_key(name);
        let frame = self.current_frame_mut();
        frame.local.remove(key);
        frame.shadowed.insert(key.to_string());
    }

    pub(crate) fn invalidate_frame(&mut self) {
        let frame = self.current_frame_mut();
        frame.local.clear();
        frame.invalidated = true;
    }

    pub(crate) fn record_sourced_file(&mut self, file: &Arc<SourceFile>) {
        self.sourced_files
            .entry(file.path.clone())
            .or_insert_with(|| Arc::clone(file));
    }

    pub(crate) fn finish(self) -> (FileSymbolFacts, HashMap<String, Arc<SourceFile>>) {
        let mut definitions = self.definitions;
        definitions.sort_by(|a, b| {
            a.span
                .start
                .cmp(&b.span.start)
                .then(a.span.end.cmp(&b.span.end))
        });
        definitions.dedup_by(|a, b| a.id == b.id && a.span == b.span);

        let mut references = self.references;
        references.sort_by(|a, b| {
            a.target
                .sort_key()
                .cmp(&b.target.sort_key())
                .then(a.span.start.cmp(&b.span.start))
                .then(a.span.end.cmp(&b.span.end))
        });
        references.dedup_by(|a, b| a.target == b.target && a.span == b.span);

        (
            FileSymbolFacts {
                definitions,
                references,
            },
            self.sourced_files,
        )
    }
}

impl Checker {
    /// Extract literal string names from a `rm(..., list = ...)` argument,
    /// requiring `base` provenance for `c(...)`.
    fn literal_string_list(&self, expr: &Expr, scope: &Scope) -> Option<Vec<String>> {
        match expr {
            Expr::String(s, _) => Some(vec![s.clone()]),
            Expr::Call { func, args, .. }
                if callee_name(func).is_some_and(|name| {
                    bare_name(canonical_key(&name)) == "c" && self.base_call_head(&name, scope)
                }) =>
            {
                let mut names = Vec::with_capacity(args.len());
                for arg in args {
                    if arg.name.is_some() {
                        return None;
                    }
                    match &arg.value {
                        Expr::String(s, _) => names.push(s.clone()),
                        _ => return None,
                    }
                }
                Some(names)
            }
            _ => None,
        }
    }

    /// Enable symbol identity capture for Go-to-Definition and Find-References.
    pub(crate) fn enable_symbol_capture(&mut self, project: Arc<ProjectSymbols>) {
        self.symbol_capture = Some(Box::new(SymbolCapture::new(project)));
    }

    /// Take the captured symbol facts and any sourced file snapshots from the
    /// latest check.
    pub(crate) fn take_symbol_facts(
        &mut self,
    ) -> (FileSymbolFacts, HashMap<String, Arc<SourceFile>>) {
        self.symbol_capture
            .take()
            .map(|capture| capture.finish())
            .unwrap_or_default()
    }

    /// Whether symbol capture is active and recording for the current file
    /// (not inside a discarding walk).
    pub(crate) fn capturing_symbols(&self) -> bool {
        self.symbol_capture.is_some() && !self.discarding
    }

    /// True when symbol capture is tracking top-level bindings during
    /// `script-entrypoint` `source()` expansion (which runs with
    /// `discarding = true`). Never fires inside a sourced function body or
    /// refinement walk so locals/loop binders cannot leak into top-level scope.
    fn capturing_script_source(&self) -> bool {
        self.symbol_capture.is_some()
            && self
                .script_entrypoint
                .as_ref()
                .is_some_and(|state| !state.in_refinement_walk() && !state.in_fn_body())
    }

    pub(crate) fn symbol_record_sourced_file(&mut self, file: &Arc<SourceFile>) {
        if self.capturing_script_source()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.record_sourced_file(file);
        }
    }

    pub(crate) fn symbol_push_frame(&mut self) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.push_frame();
        }
    }

    pub(crate) fn symbol_pop_frame(&mut self) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.pop_frame();
        }
    }

    pub(crate) fn symbol_save_frame(&mut self) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.save_frame();
        }
    }

    pub(crate) fn symbol_restore_frame(&mut self) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.restore_frame();
        }
    }

    pub(crate) fn symbol_mark_shadowed(&mut self, name: &str) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.mark_shadowed(name);
        }
    }

    pub(crate) fn symbol_invalidate_frame(&mut self) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.invalidate_frame();
        }
    }

    pub(crate) fn symbol_mark_fn_walked(&mut self, span: Span) -> bool {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            return capture.walked_fn_bodies.insert(span);
        }
        false
    }

    pub(crate) fn symbol_set_deferred_fn_span(&mut self, span: Option<Span>) -> Option<Span> {
        if let Some(capture) = self.symbol_capture.as_mut() {
            return std::mem::replace(&mut capture.deferred_fn_span, span);
        }
        None
    }

    pub(crate) fn symbol_is_deferred_fn_span(&self, span: Span) -> bool {
        self.symbol_capture
            .as_ref()
            .is_some_and(|capture| capture.deferred_fn_span == Some(span))
    }

    /// Walk an expression-position function literal body purely to capture
    /// symbols (without duplicating diagnostics or already-walked bodies).
    pub(crate) fn record_expr_function_symbols(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        span: Span,
        scope: &Scope,
    ) {
        if !self.capturing_symbols() || self.symbol_is_deferred_fn_span(span) {
            return;
        }
        if self
            .symbol_capture
            .as_ref()
            .is_some_and(|capture| capture.walked_fn_bodies.contains(&span))
        {
            return;
        }
        let diag_len = self.diagnostics.len();
        let decl_len = self.declaration_findings.len();
        self.enter_function_body(None, false, params, body, span, scope);
        self.diagnostics.truncate(diag_len);
        self.declaration_findings.truncate(decl_len);
    }

    /// Whether `envir` is proven to refer to an environment distinct from the
    /// current calling frame (so `assign(..., envir = e)` or `rm(..., envir = e)`
    /// cannot mutate current-frame bindings).
    fn proven_other_environment(&self, envir: &Expr, scope: &Scope) -> bool {
        match envir {
            Expr::Call { func, .. } => callee_name(func).is_some_and(|name| {
                let bare = bare_name(canonical_key(&name));
                matches!(
                    bare,
                    "new.env" | "asNamespace" | "getNamespace" | "loadNamespace"
                ) && (!crate::semantic_lists::has_double_colon(&name) || is_base_qualified(&name))
            }),
            Expr::Ident { name, .. } => {
                // `environment()` is a call; a plain variable bound to an
                // environment object (e.g. `e <- new.env()`) is distinct from
                // the current frame unless it's a known global alias.
                !matches!(name.as_str(), ".GlobalEnv")
                    && scope
                        .get(name)
                        .is_some_and(|ty| ty.mode == ry_core::types::Mode::Environment)
            }
            _ => false,
        }
    }

    /// Classify any dynamic binding effect of a call BEFORE evaluating its
    /// arguments, so the effect can be applied strictly AFTER argument
    /// evaluation (preserving reads like `x <- 1L; assign("x", x + 1L)`).
    pub(crate) fn classify_dynamic_symbol_effect(
        &self,
        func: &Expr,
        args: &[Arg],
        scope: &Scope,
    ) -> Option<PendingDynamicEffect> {
        if !self.capturing_symbols() {
            return None;
        }
        let name = callee_name(func)?;
        let semantic_name = scope.function_alias(&name).unwrap_or(&name);
        let lookup_name = bare_name(canonical_key(semantic_name));
        if !matches!(
            lookup_name,
            "assign" | "delayedAssign" | "makeActiveBinding" | "rm" | "remove" | "list2env"
        ) {
            return None;
        }
        // Only unqualified or `base::`/`base:::` calls act as base installers.
        if crate::semantic_lists::has_double_colon(semantic_name)
            && !is_base_qualified(semantic_name)
        {
            return None;
        }
        if !crate::semantic_lists::has_double_colon(semantic_name)
            && self
                .imported_from
                .get(lookup_name)
                .is_some_and(|pkg| pkg != "base")
        {
            return None;
        }
        if self
            .call_head_binding(semantic_name, lookup_name, scope)
            .is_local()
        {
            return None;
        }

        match lookup_name {
            "assign" => {
                let matched = match_arguments(
                    &["x", "value", "pos", "envir", "inherits", "immediate"],
                    args,
                );
                let inherits_true = matched
                    .arg_for_param(4)
                    .is_some_and(|i| !matches!(args[i].value, Expr::Logical(false, _)));
                let env_arg = matched
                    .arg_for_param(3)
                    .or_else(|| matched.arg_for_param(2))
                    .map(|i| &args[i].value);
                if !inherits_true
                    && matched.arg_for_param(2).is_none()
                    && env_arg.is_some_and(|e| self.proven_other_environment(e, scope))
                {
                    return None;
                }
                if let Some(target_idx) = matched.arg_for_param(0)
                    && let Expr::String(target, _) = &args[target_idx].value
                {
                    Some(PendingDynamicEffect::Names(vec![target.clone()]))
                } else {
                    Some(PendingDynamicEffect::Frame)
                }
            }
            "delayedAssign" => {
                let matched = match_arguments(&["x", "value", "eval.env", "assign.env"], args);
                if let Some(env_idx) = matched.arg_for_param(3)
                    && self.proven_other_environment(&args[env_idx].value, scope)
                {
                    return None;
                }
                if let Some(target_idx) = matched.arg_for_param(0)
                    && let Expr::String(target, _) = &args[target_idx].value
                {
                    Some(PendingDynamicEffect::Names(vec![target.clone()]))
                } else {
                    Some(PendingDynamicEffect::Frame)
                }
            }
            "makeActiveBinding" => {
                let matched = match_arguments(&["sym", "fun", "env"], args);
                if let Some(env_idx) = matched.arg_for_param(2)
                    && self.proven_other_environment(&args[env_idx].value, scope)
                {
                    return None;
                }
                if let Some(target_idx) = matched.arg_for_param(0)
                    && let Expr::String(target, _) = &args[target_idx].value
                {
                    Some(PendingDynamicEffect::Names(vec![target.clone()]))
                } else {
                    Some(PendingDynamicEffect::Frame)
                }
            }
            "rm" | "remove" => {
                let mut names = Vec::new();
                let mut saw_dynamic = false;
                let mut inherits_true = false;
                let mut env_expr: Option<&Expr> = None;
                let mut has_pos = false;
                for arg in args {
                    match arg.name.as_deref() {
                        Some("list") => match self.literal_string_list(&arg.value, scope) {
                            Some(list) => names.extend(list),
                            None => saw_dynamic = true,
                        },
                        Some("envir") => env_expr = Some(&arg.value),
                        Some("pos") => has_pos = true,
                        Some("inherits") => {
                            inherits_true = !matches!(arg.value, Expr::Logical(false, _));
                        }
                        Some(_) => saw_dynamic = true,
                        None => match &arg.value {
                            Expr::Ident { name, .. } => names.push(name.clone()),
                            Expr::String(name, _) => names.push(name.clone()),
                            _ => saw_dynamic = true,
                        },
                    }
                }
                if !inherits_true
                    && !has_pos
                    && env_expr.is_some_and(|e| self.proven_other_environment(e, scope))
                {
                    return None;
                }
                if saw_dynamic {
                    Some(PendingDynamicEffect::Frame)
                } else if names.is_empty() {
                    None
                } else {
                    Some(PendingDynamicEffect::Names(names))
                }
            }
            "list2env" => {
                let matched = match_arguments(&["x", "envir", "parent", "hash", "size"], args);
                // In R, `list2env(x)` defaults to `envir = NULL`, which creates
                // a fresh environment and cannot mutate the current frame.
                let env_idx = matched.arg_for_param(1)?;
                if self.proven_other_environment(&args[env_idx].value, scope) {
                    return None;
                }
                Some(PendingDynamicEffect::Frame)
            }
            _ => None,
        }
    }

    pub(crate) fn apply_dynamic_symbol_effect(&mut self, effect: Option<PendingDynamicEffect>) {
        let Some(effect) = effect else {
            return;
        };
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        match effect {
            PendingDynamicEffect::Names(names) => {
                for name in names {
                    capture.invalidate_binding(&name);
                }
            }
            PendingDynamicEffect::Frame => capture.invalidate_frame(),
        }
    }

    /// Record a formal parameter binding in the current function frame.
    pub(crate) fn record_symbol_param(&mut self, name: &str, param_span: Span) {
        if !self.capturing_symbols() {
            return;
        }
        let name_span = Span {
            end: param_span.start.saturating_add(name.len()),
            ..param_span
        };
        if !source_matches(&self.source, name_span, name) {
            return;
        }
        let path = self.path.clone();
        let key = canonical_key(name).to_string();
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let id = SymbolId::new(path, name_span, SymbolKind::Parameter);
        let frame = capture.current_frame_mut();
        frame.shadowed.remove(&key);
        frame.local.insert(key, id.clone());
        capture.definitions.push(SymbolDefinition {
            id,
            name: name.to_string(),
            span: name_span,
            kind: SymbolKind::Parameter,
            is_top_level: false,
        });
    }

    /// Record a superassignment (`name <<- expr`): resolve strictly in
    /// enclosing frames and emit a write reference when proven. Never creates
    /// a phantom local definition.
    pub(crate) fn record_symbol_superassign(&mut self, name: &str, target_span: Span) {
        if !self.capturing_symbols() || !source_matches(&self.source, target_span, name) {
            return;
        }
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let target = if capture.frames.len() == 1 {
            capture.lookup_in_current_frame(name).cloned()
        } else {
            capture.lookup_enclosing(name).and_then(|opt| opt.cloned())
        };
        if let Some(target) = target {
            capture.references.push(SymbolReference {
                target,
                span: target_span,
                is_write: true,
            });
        }
    }

    /// Record a binding assignment (`name <- expr` or `for (name in ...)`).
    /// `fn_literal_span` is `Some(span)` when `value` is a function literal.
    pub(crate) fn record_symbol_binding(
        &mut self,
        name: &str,
        target_span: Span,
        fn_literal_span: Option<Span>,
    ) {
        let emit_here = self.capturing_symbols();
        let track_sourced =
            !emit_here && self.capturing_script_source() && self.enclosing_formals.is_empty();
        if !emit_here && !track_sourced {
            return;
        }
        if !source_matches(&self.source, target_span, name) {
            return;
        }
        let path = self.path.clone();
        let key = canonical_key(name).to_string();
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let is_top_level = capture.is_top_level();

        if let Some(fn_span) = fn_literal_span {
            let fn_id = FunctionId::new(&path, fn_span);
            let id = if is_top_level {
                capture
                    .project
                    .resolve_fn(&fn_id, Some(&key))
                    .cloned()
                    .unwrap_or_else(|| {
                        SymbolId::new(path.clone(), target_span, SymbolKind::Function)
                    })
            } else {
                SymbolId::new(path.clone(), target_span, SymbolKind::Function)
            };
            if track_sourced || is_top_level {
                capture
                    .sourced_fn_ids
                    .entry(fn_id)
                    .or_default()
                    .insert(key.clone(), id.clone());
            }
            let frame = capture.current_frame_mut();
            frame.shadowed.remove(&key);
            frame.local.insert(key, id.clone());
            if emit_here {
                capture.definitions.push(SymbolDefinition {
                    id,
                    name: name.to_string(),
                    span: target_span,
                    kind: SymbolKind::Function,
                    is_top_level,
                });
            }
            return;
        }

        // Ordinary variable or `for`-loop binding: if already bound in the
        // current frame (and not a function definition), keep the frame's
        // binding identity. On same-file re-assignments during `track_sourced`,
        // preserve the first definition ID without recording a reference.
        if let Some(existing) = capture
            .lookup_in_current_frame(name)
            .filter(|id| id.kind != SymbolKind::Function)
            .cloned()
            && (emit_here || existing.path == path)
        {
            if emit_here && (existing.definition_span != target_span || existing.path != path) {
                capture.references.push(SymbolReference {
                    target: existing,
                    span: target_span,
                    is_write: true,
                });
            }
            return;
        }

        let id = SymbolId::new(path, target_span, SymbolKind::Variable);
        let frame = capture.current_frame_mut();
        frame.shadowed.remove(&key);
        frame.local.insert(key, id.clone());
        if emit_here {
            capture.definitions.push(SymbolDefinition {
                id,
                name: name.to_string(),
                span: target_span,
                kind: SymbolKind::Variable,
                is_top_level,
            });
        }
    }

    /// Record a value-position identifier read resolved by `infer_identifier`.
    pub(crate) fn record_symbol_read(&mut self, name: &str, span: Span, scope: &Scope) {
        if !self.capturing_symbols()
            || scope.uncertainty.effects
            || in_nse_context(scope)
            || !source_matches(&self.source, span, name)
        {
            return;
        }

        // Namespace-qualified value reference (`pkg::sym`): only resolve if
        // `pkg` is a project package with a real source definition.
        if let Callee::Qualified { package, member } = Callee::parse(name) {
            let target = self
                .fn_table
                .functions
                .select_in(
                    Callee::Qualified { package, member },
                    self.namespace.as_deref(),
                )
                .and_then(|user_fn| {
                    self.symbol_capture
                        .as_ref()?
                        .resolve_fn_symbol(&user_fn.id(), Some(member))
                        .cloned()
                })
                .or_else(|| {
                    self.symbol_capture
                        .as_ref()?
                        .project
                        .resolve_var(Some(package), member)
                        .cloned()
                });
            if let (Some(target), Some(capture)) = (target, self.symbol_capture.as_mut()) {
                capture.references.push(SymbolReference {
                    target,
                    span,
                    is_write: false,
                });
            }
            return;
        }

        // 1. Lexical binding (parameter, local variable, enclosing closure
        //    capture, or same-file / sourced top-level binding). Also catches
        //    shadowed/dynamically-invalidated entries (`Some(None)`).
        if let Some(lexical) = self
            .symbol_capture
            .as_ref()
            .and_then(|capture| capture.lookup_lexical(name))
        {
            if let Some(target) = lexical.cloned()
                && let Some(capture) = self.symbol_capture.as_mut()
            {
                capture.references.push(SymbolReference {
                    target,
                    span,
                    is_write: false,
                });
            }
            return;
        }

        // If `scope` knows about `name` as a local binding but our capture
        // didn't track it (e.g. dynamic/unproven binding), never fall through to
        // a project-wide symbol with the same spelling.
        if scope.get(name).is_some() || scope.get(canonical_key(name)).is_some() {
            return;
        }

        // 2. Project symbols shadow attached/base exports in R's namespace and
        //    global environment lookup order.
        if let Some(user_fn) = self
            .fn_table
            .functions
            .select_in(Callee::Bare(name), self.namespace.as_deref())
            && (self.script_entrypoint.is_none()
                || self.script_entrypoint_binds(name, user_fn, scope))
        {
            if let Some(target) = self.symbol_capture.as_ref().and_then(|capture| {
                capture
                    .resolve_fn_symbol(&user_fn.id(), Some(name))
                    .cloned()
            }) && let Some(capture) = self.symbol_capture.as_mut()
            {
                capture.references.push(SymbolReference {
                    target,
                    span,
                    is_write: false,
                });
            }
            return;
        }

        // 3. Cross-file top-level variable in pooled/package mode.
        if self.script_entrypoint.is_none()
            && (self.known_vars.contains(name) || self.known_vars.contains(canonical_key(name)))
            && let Some(target) = self.symbol_capture.as_ref().and_then(|capture| {
                capture
                    .project
                    .resolve_bare_var(self.namespace.as_deref(), name)
                    .cloned()
            })
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.references.push(SymbolReference {
                target,
                span,
                is_write: false,
            });
        }
        // External / typeshed / attached package exports have no project
        // source location, so record nothing.
    }

    pub(crate) fn symbol_resolve_deferred_calls(&mut self) {
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let Some(top_frame) = capture.frames.first() else {
            return;
        };
        if top_frame.invalidated {
            capture.deferred_calls.clear();
            return;
        }
        let pending = std::mem::take(&mut capture.deferred_calls);
        for (name, span) in pending {
            let key = canonical_key(&name);
            if !top_frame.shadowed.contains(key)
                && let Some(target) = top_frame
                    .local
                    .get(key)
                    .filter(|id| id.kind == SymbolKind::Function)
                    .cloned()
            {
                capture.references.push(SymbolReference {
                    target,
                    span,
                    is_write: false,
                });
            }
        }
    }

    /// Record a call-head symbol reference (`f(...)` or `pkg::f(...)`).
    pub(crate) fn record_symbol_call_head(
        &mut self,
        name: &str,
        semantic_name: &str,
        lookup_name: &str,
        span: Span,
        scope: &Scope,
    ) {
        if !self.capturing_symbols()
            || scope.uncertainty.effects
            || in_nse_context(scope)
            || !self.written_as(span, name)
        {
            return;
        }
        let callee = Callee::parse(semantic_name);
        let qualified = callee.is_qualified();

        // Bare call head: check dynamic invalidation/shadowing first (e.g.
        // `rm("helper"); helper()` must not fall back to a project function),
        // while preserving qualified `pkg::helper` lookups.
        if !qualified {
            let lexical = self
                .symbol_capture
                .as_ref()
                .and_then(|capture| capture.lookup_lexical(lookup_name));
            if let Some(None) = lexical {
                return;
            }
            if scope.is_lexical_function(lookup_name)
                || scope.is_parameter(lookup_name)
                || scope.binding_may_be_callee(lookup_name)
            {
                if let Some(Some(target)) = lexical.map(|opt| opt.cloned())
                    && let Some(capture) = self.symbol_capture.as_mut()
                {
                    capture.references.push(SymbolReference {
                        target,
                        span,
                        is_write: false,
                    });
                }
                return;
            }
        }

        // Project function (bare or current-package qualified `pkg::sym`).
        let member_name = callee.member();
        if let Some(user_fn) = self
            .fn_table
            .functions
            .select_in(callee, self.namespace.as_deref())
            && (qualified
                || self.script_entrypoint.is_none()
                || self.script_entrypoint_binds(lookup_name, user_fn, scope))
            && let Some(target) = self.symbol_capture.as_ref().and_then(|capture| {
                capture
                    .resolve_fn_symbol(&user_fn.id(), Some(member_name))
                    .cloned()
            })
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.references.push(SymbolReference {
                target,
                span,
                is_write: false,
            });
            return;
        }

        // In script-entrypoint mode, a bare call inside a deferred function
        // body may target a function defined later in the entrypoint (or a
        // later top-level `source()`). Defer resolution until top-level
        // execution finishes; top-level calls stay strictly order-sensitive.
        if !qualified
            && self
                .script_entrypoint
                .as_ref()
                .is_some_and(|state| state.in_fn_body())
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.deferred_calls.push((lookup_name.to_string(), span));
        }
        // External / stub / unknown call head: record nothing.
    }
}
