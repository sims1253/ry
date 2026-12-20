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
use crate::infer::semantic_argument_name;
use crate::{Checker, Scope};
use ry_core::Span;
use ry_core::ast::{Expr, SourceFile, Stmt};
use std::collections::HashMap;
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
    /// `true` for a same-frame reassignment (`x <- 2` after `x <- 1`).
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

/// Project-wide top-level symbol table built once per query in pooled/package
/// mode from the project's canonical file order (e.g. `DESCRIPTION` `Collate:`).
#[derive(Clone, Debug, Default)]
pub(crate) struct ProjectSymbols {
    /// Maps a collected function literal's [`FunctionId`] to its binding
    /// identifier [`SymbolId`].
    pub(crate) fn_ids: HashMap<FunctionId, SymbolId>,
    /// Maps `(source_package, raw_binding_name)` to the winning top-level
    /// variable [`SymbolId`]. Later files in project order win.
    pub(crate) vars: HashMap<(Option<String>, String), SymbolId>,
}

impl ProjectSymbols {
    /// Collect top-level function name spans and variable definitions from
    /// `files` in canonical project order.
    pub(crate) fn from_files<'a>(
        files: &[(String, Arc<SourceFile>)],
        package_of: impl Fn(&str) -> Option<&'a str>,
    ) -> Self {
        let mut symbols = Self::default();
        for (path, file) in files {
            let pkg = package_of(path).map(str::to_string);
            for stmt in &file.stmts {
                match stmt {
                    Stmt::Assign { target, value, .. } => {
                        record_top_level_assign(
                            &mut symbols,
                            path,
                            &file.source,
                            pkg.as_deref(),
                            target,
                            value,
                        );
                    }
                    Stmt::For {
                        name, name_span, ..
                    } if source_matches(&file.source, *name_span, name) => {
                        let id = SymbolId::new(path.clone(), *name_span, SymbolKind::Variable);
                        symbols.vars.insert((pkg.clone(), name.clone()), id);
                    }
                    _ => {}
                }
            }
        }
        symbols
    }

    pub(crate) fn resolve_fn(&self, id: &FunctionId) -> Option<&SymbolId> {
        self.fn_ids.get(id)
    }

    pub(crate) fn resolve_var(&self, namespace: Option<&str>, name: &str) -> Option<&SymbolId> {
        let pkg = namespace.map(str::to_string);
        if let Some(id) = self.vars.get(&(pkg.clone(), name.to_string())) {
            return Some(id);
        }
        // Quoted spellings (`x` vs `` `x` ``) bind the same R name.
        let semantic = semantic_argument_name(name);
        if semantic != name {
            if let Some(id) = self.vars.get(&(pkg.clone(), semantic.to_string())) {
                return Some(id);
            }
        } else {
            for quote in ['`', '\'', '"'] {
                let quoted = format!("{quote}{name}{quote}");
                if let Some(id) = self.vars.get(&(pkg.clone(), quoted)) {
                    return Some(id);
                }
            }
        }
        None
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
            let mut matches = self
                .vars
                .iter()
                .filter(|((_, var_name), _)| {
                    semantic_argument_name(var_name) == semantic_argument_name(name)
                })
                .map(|(_, id)| id);
            let first = matches.next()?;
            if matches.next().is_none() {
                return Some(first);
            }
        }
        None
    }
}

fn record_top_level_assign(
    symbols: &mut ProjectSymbols,
    path: &str,
    source: &str,
    pkg: Option<&str>,
    target: &Expr,
    value: &Expr,
) {
    let Expr::Ident { name, span } = target else {
        return;
    };
    if !source_matches(source, *span, name) {
        return;
    }
    match value {
        Expr::Function { span: fn_span, .. } => {
            let fn_id = FunctionId::new(path, *fn_span);
            let sym_id = SymbolId::new(path, *span, SymbolKind::Function);
            symbols.fn_ids.entry(fn_id).or_insert(sym_id);
        }
        Expr::BinOp {
            op: ry_core::ast::BinOpKind::Assign,
            lhs,
            rhs,
            ..
        } => {
            // Chained assignment: `f <- g <- function(...) ...`.
            record_top_level_assign(symbols, path, source, pkg, lhs, rhs);
            if let Expr::Function { span: fn_span, .. } = rhs.as_ref() {
                let fn_id = FunctionId::new(path, *fn_span);
                let sym_id = SymbolId::new(path, *span, SymbolKind::Function);
                symbols.fn_ids.entry(fn_id).or_insert(sym_id);
            } else {
                let id = SymbolId::new(path, *span, SymbolKind::Variable);
                symbols
                    .vars
                    .insert((pkg.map(str::to_string), name.clone()), id);
            }
        }
        _ => {
            let id = SymbolId::new(path, *span, SymbolKind::Variable);
            symbols
                .vars
                .insert((pkg.map(str::to_string), name.clone()), id);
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

#[derive(Clone, Default)]
struct FrameBindings {
    /// Bindings defined directly in this frame (local to the frame).
    local: HashMap<String, SymbolId>,
    /// Shadowed/unknown markers (e.g. `deferred_captures`, `superassigned`,
    /// or `assign("x", ...)`) that must not fall through to an enclosing frame.
    shadowed: std::collections::HashSet<String>,
    /// Set when a dynamic binding installer (`assign(var, ...)`, `list2env`,
    /// etc.) may have rewritten any name in this frame.
    invalidated: bool,
}

/// Active capture state while walking one file with symbol navigation enabled.
pub(crate) struct SymbolCapture {
    /// Project-level symbols shared across files in pooled/package mode.
    project: Arc<ProjectSymbols>,
    /// Dynamic map of `FunctionId -> SymbolId` populated during
    /// `script-entrypoint` `source()` expansion.
    sourced_fn_ids: HashMap<FunctionId, SymbolId>,
    /// Lexical frame stack: index 0 is the file's top-level frame; each
    /// `enter_function_body` pushes a child frame and pops on exit.
    frames: Vec<FrameBindings>,
    /// Saved frame snapshots for branch (`if`/`else`) restoration.
    saved_frames: Vec<FrameBindings>,
    /// Recorded definitions for the target file (never includes discarded
    /// `source()`d files' definitions unless explicitly queried separately).
    definitions: Vec<SymbolDefinition>,
    /// Recorded references for the target file.
    references: Vec<SymbolReference>,
}

impl SymbolCapture {
    pub(crate) fn new(project: Arc<ProjectSymbols>) -> Self {
        Self {
            project,
            sourced_fn_ids: HashMap::new(),
            frames: vec![FrameBindings::default()],
            saved_frames: Vec::new(),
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
    /// `Some(None)` if shadowed by an untracked/deferred binding in an inner frame,
    /// or `None` if not bound in any lexical frame.
    fn lookup_lexical(&self, name: &str) -> Option<Option<&SymbolId>> {
        let semantic = semantic_argument_name(name);
        for frame in self.frames.iter().rev() {
            if let Some(id) = frame.local.get(name) {
                return Some(Some(id));
            }
            if semantic != name
                && let Some(id) = frame.local.get(semantic)
            {
                return Some(Some(id));
            }
            if frame.invalidated
                || frame.shadowed.contains(name)
                || frame.shadowed.contains(semantic)
            {
                return Some(None);
            }
        }
        None
    }

    fn lookup_in_current_frame(&self, name: &str) -> Option<&SymbolId> {
        let frame = self.frames.last()?;
        frame.local.get(name)
    }

    fn resolve_fn_symbol(&self, id: &FunctionId) -> Option<&SymbolId> {
        self.sourced_fn_ids
            .get(id)
            .or_else(|| self.project.resolve_fn(id))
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
        let semantic = semantic_argument_name(name).to_string();
        let frame = self.current_frame_mut();
        if !frame.local.contains_key(name) && !frame.local.contains_key(&semantic) {
            frame.shadowed.insert(name.to_string());
            if semantic != name {
                frame.shadowed.insert(semantic);
            }
        }
    }

    pub(crate) fn invalidate_binding(&mut self, name: &str) {
        let semantic = semantic_argument_name(name).to_string();
        let frame = self.current_frame_mut();
        frame.local.remove(name);
        frame.local.remove(&semantic);
        frame.shadowed.insert(name.to_string());
        if semantic != name {
            frame.shadowed.insert(semantic);
        }
    }

    pub(crate) fn invalidate_frame(&mut self) {
        let frame = self.current_frame_mut();
        frame.local.clear();
        frame.invalidated = true;
    }

    pub(crate) fn finish(self) -> FileSymbolFacts {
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

        FileSymbolFacts {
            definitions,
            references,
        }
    }
}

impl Checker {
    /// Enable symbol identity capture for Go-to-Definition and Find-References.
    pub(crate) fn enable_symbol_capture(&mut self, project: Arc<ProjectSymbols>) {
        self.symbol_capture = Some(Box::new(SymbolCapture::new(project)));
    }

    /// Take the captured symbol facts from the latest check.
    pub(crate) fn take_symbol_facts(&mut self) -> FileSymbolFacts {
        self.symbol_capture
            .take()
            .map(|capture| capture.finish())
            .unwrap_or_default()
    }

    /// Whether symbol capture is active and recording for the current file
    /// (not inside a discarding walk).
    fn capturing_symbols(&self) -> bool {
        self.symbol_capture.is_some() && !self.discarding
    }

    /// True when symbol capture is tracking bindings for `script-entrypoint`
    /// `source()` expansion (which runs with `discarding = true`).
    fn capturing_script_source(&self) -> bool {
        self.symbol_capture.is_some()
            && self
                .script_entrypoint
                .as_ref()
                .is_some_and(|state| !state.in_refinement_walk())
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

    /// Invalidate symbol bindings affected by dynamic binding installers
    /// (`assign`, `delayedAssign`, `makeActiveBinding`, `rm`, `remove`,
    /// `list2env`). A literal target invalidates that binding; a dynamic
    /// target invalidates the current frame.
    pub(crate) fn symbol_handle_dynamic_binding(
        &mut self,
        lookup_name: &str,
        args: &[ry_core::ast::Arg],
    ) {
        if !self.capturing_symbols() {
            return;
        }
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        if matches!(
            lookup_name,
            "assign" | "delayedAssign" | "makeActiveBinding"
        ) {
            if let Some(ry_core::ast::Expr::String(target, _)) = args.first().map(|a| &a.value) {
                capture.invalidate_binding(target);
            } else {
                capture.invalidate_frame();
            }
        } else if matches!(lookup_name, "rm" | "remove") {
            let mut saw_dynamic = false;
            for arg in args {
                if arg.name.is_some() {
                    if arg.name.as_deref() == Some("list") {
                        saw_dynamic = true;
                    }
                    continue;
                }
                match &arg.value {
                    ry_core::ast::Expr::Ident { name, .. } => capture.invalidate_binding(name),
                    ry_core::ast::Expr::String(name, _) => capture.invalidate_binding(name),
                    _ => saw_dynamic = true,
                }
            }
            if saw_dynamic {
                capture.invalidate_frame();
            }
        } else if lookup_name == "list2env" {
            capture.invalidate_frame();
        }
    }

    /// Mark an untracked deferred/superassigned capture in the current frame so
    /// reads inside this frame do not falsely resolve to an outer binding.
    pub(crate) fn symbol_mark_shadowed(&mut self, name: &str) {
        if self.capturing_symbols()
            && let Some(capture) = self.symbol_capture.as_mut()
        {
            capture.mark_shadowed(name);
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
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let id = SymbolId::new(path, name_span, SymbolKind::Parameter);
        let frame = capture.current_frame_mut();
        frame.shadowed.remove(name);
        frame.local.insert(name.to_string(), id.clone());
        capture.definitions.push(SymbolDefinition {
            id,
            name: name.to_string(),
            span: name_span,
            kind: SymbolKind::Parameter,
            is_top_level: false,
        });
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
        let Some(capture) = self.symbol_capture.as_mut() else {
            return;
        };
        let is_top_level = capture.is_top_level();

        if let Some(fn_span) = fn_literal_span {
            let fn_id = FunctionId::new(&path, fn_span);
            let id = if is_top_level {
                capture
                    .project
                    .resolve_fn(&fn_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        SymbolId::new(path.clone(), target_span, SymbolKind::Function)
                    })
            } else {
                SymbolId::new(path.clone(), target_span, SymbolKind::Function)
            };
            if track_sourced || is_top_level {
                capture.sourced_fn_ids.insert(fn_id, id.clone());
            }
            let frame = capture.current_frame_mut();
            frame.shadowed.remove(name);
            frame.local.insert(name.to_string(), id.clone());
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
        // binding identity and record this site as a write reference.
        if emit_here
            && let Some(existing) = capture
                .lookup_in_current_frame(name)
                .filter(|id| id.kind != SymbolKind::Function)
                .cloned()
        {
            if existing.definition_span != target_span || existing.path != path {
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
        frame.shadowed.remove(name);
        frame.local.insert(name.to_string(), id.clone());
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
                        .resolve_fn_symbol(&user_fn.id())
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
        //    capture, or same-file / sourced top-level binding).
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
        if scope.get(name).is_some() {
            return;
        }

        // 2. External / typeshed value / typeshed function / attached package
        //    function shadow project-wide names in R's search path.
        if self.resolve_typeshed_value(name).is_some()
            || self.external_bindings.contains(name)
            || self.is_selectively_attached_binding(name)
        {
            return;
        }
        let base_visible =
            self.base_database_symbol_visible_bare(name, crate::resolve::StubLookup::Ordinary);
        if base_visible && self.typeshed.functions.contains_key(name) {
            return;
        }
        if self.bare_loaded.iter().any(|pkg| {
            !self.excluded_namespace_import(pkg, name)
                && self.package_may_attach_name(pkg, name, crate::resolve::StubLookup::Ordinary)
                && self.package_is_known(pkg)
                && self
                    .package_typeshed(pkg)
                    .is_some_and(|t| t.functions.contains_key(name))
        }) {
            return;
        }

        // 3. Project function used as a value (`lapply(xs, helper)`).
        if let Some(user_fn) = self
            .fn_table
            .functions
            .select_in(Callee::Bare(name), self.namespace.as_deref())
            && (self.script_entrypoint.is_none()
                || self.script_entrypoint_binds(name, user_fn, scope))
        {
            if let Some(target) = self
                .symbol_capture
                .as_ref()
                .and_then(|capture| capture.resolve_fn_symbol(&user_fn.id()).cloned())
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

        // 4. Cross-file top-level variable in pooled/package mode.
        if self.script_entrypoint.is_none() && self.known_vars.contains(name) {
            if let Some(target) = self.symbol_capture.as_ref().and_then(|capture| {
                capture
                    .project
                    .resolve_bare_var(self.namespace.as_deref(), name)
                    .cloned()
            }) && let Some(capture) = self.symbol_capture.as_mut()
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

        // Bare call head: a lexical function literal, parameter, or callable
        // local in an inner frame shadows any same-named project function.
        if !qualified
            && (scope.is_lexical_function(lookup_name)
                || scope.is_parameter(lookup_name)
                || scope.binding_may_be_callee(lookup_name))
        {
            let lexical = self
                .symbol_capture
                .as_ref()
                .and_then(|capture| capture.lookup_lexical(lookup_name));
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

        // Project function (bare or current-package qualified `pkg::sym`).
        if let Some(user_fn) = self
            .fn_table
            .functions
            .select_in(callee, self.namespace.as_deref())
            && (qualified
                || self.script_entrypoint.is_none()
                || self.script_entrypoint_binds(lookup_name, user_fn, scope))
        {
            if let Some(target) = self
                .symbol_capture
                .as_ref()
                .and_then(|capture| capture.resolve_fn_symbol(&user_fn.id()).cloned())
                && let Some(capture) = self.symbol_capture.as_mut()
            {
                capture.references.push(SymbolReference {
                    target,
                    span,
                    is_write: false,
                });
            }
        }
        // External / stub / unknown call head: record nothing.
    }
}
