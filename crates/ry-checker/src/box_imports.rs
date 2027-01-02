//! Static, bounded interpretation of box's quoted import syntax. This never
//! loads a module or a package: only parsed project buffers, local module
//! source, installed NAMESPACE declarations, and typeshed are consulted.

use crate::scope_journal::BranchDelta;
use crate::*;
use ry_core::walk::{AstNode, Descend, Walk, walk_stmt, walk_stmts};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_MODULE_BYTES: u64 = 1_048_576;

/// Project buffers by physical identity. `None` marks an open buffer that
/// this check does not read, whose disk copy may be stale.
pub(crate) type BoxSources = HashMap<PathBuf, Option<Arc<SourceFile>>>;

/// Relative module state shared by every checker of one run, nested modules
/// included. The lock does not span analysis, so concurrent misses may
/// analyse a module twice, with identical results.
#[derive(Default)]
pub(crate) struct BoxModules {
    /// Editor and project buffers, which take precedence over disk. Keys
    /// use the existing ancestor's identity.
    sources: BoxSources,
    /// `None` marks a module that reaches an import cycle. Its inventory
    /// would depend on which module was loaded first, so it stays opaque.
    inventories: Mutex<HashMap<PathBuf, Option<Arc<BoxInventory>>>>,
}

impl BoxModules {
    pub(crate) fn new(sources: BoxSources) -> Self {
        Self {
            sources,
            inventories: Mutex::default(),
        }
    }

    pub(crate) fn forget_inventories(&self) {
        self.inventories.lock().unwrap().clear();
    }
}

/// Box provenance of a binding, stored beside its value type.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BoxObject {
    Package(String),
    Module(Arc<BoxInventory>),
    /// A selected or wildcard attachment, with its call target if known.
    Attached(Option<BoxCallable>),
    /// A binding whose call target is unknown: an own non-function value
    /// hiding an attachment, or provenance that differs between branches.
    OpaqueCall,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BoxFunction {
    params: Vec<UserParam>,
    return_type: RType,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum BoxCallable {
    Function(Arc<BoxFunction>),
    /// A package function, by its qualified `pkg::name`.
    Package(String),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BoxExport {
    pub(crate) value: RType,
    pub(crate) callable: Option<BoxCallable>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct BoxInventory {
    pub(crate) exports: BTreeMap<String, BoxExport>,
    /// False if a dynamic export declaration or unmodeled source effect may
    /// add names; absence then cannot support RY118.
    pub(crate) complete: bool,
}

#[derive(Debug)]
enum Target {
    Package(String, Span),
    Module(Vec<String>, Span),
    UnresolvedModule,
}

#[derive(Debug)]
struct Selection {
    original: String,
    bound: String,
    span: Span,
}

#[derive(Debug)]
struct Import {
    target: Target,
    object_name: Option<String>,
    selection: Option<Vec<Selection>>,
    wildcard: bool,
    selection_unknown: bool,
}

pub(crate) fn binding_name_token(raw: &str) -> Option<String> {
    if matches!(raw.as_bytes().first(), Some(b'`' | b'\'' | b'"')) {
        ry_core::parser::decode_r_quoted_name(raw)
    } else {
        Some(raw.to_string())
    }
}

fn static_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident { name, .. } => binding_name_token(name),
        // String expressions have already been decoded by the parser.
        Expr::String(name, _) => Some(name.clone()),
        _ => None,
    }
}

fn path_segments(expr: &Expr, segments: &mut Vec<String>) -> bool {
    match expr {
        Expr::Ident { name, .. } => binding_name_token(name)
            .map(|name| segments.push(name))
            .is_some(),
        Expr::BinOp {
            op: BinOpKind::Div,
            lhs,
            rhs,
            ..
        } => path_segments(lhs, segments) && path_segments(rhs, segments),
        _ => false,
    }
}

/// Collect an import's path and return its span and optional selection.
/// The parser attaches an index to the final path component (`./a/b[x]` is
/// `./a/(b[x])`). Only the single-bracket index selects names.
fn import_path<'a>(
    expr: &'a Expr,
    segments: &mut Vec<String>,
) -> Option<(Span, Option<&'a [Arg]>)> {
    match expr {
        Expr::Index {
            base, kind, args, ..
        } => path_segments(base, segments).then_some((
            infer::span_of(base),
            (*kind == IndexKind::Single).then_some(args.as_slice()),
        )),
        Expr::BinOp {
            op: BinOpKind::Div,
            lhs,
            rhs,
            span,
        } if matches!(rhs.as_ref(), Expr::Index { .. }) => {
            if !path_segments(lhs, segments) {
                return None;
            }
            let (last, selection) = import_path(rhs, segments)?;
            let path = Span {
                end: last.end,
                ..*span
            };
            Some((path, selection))
        }
        _ => path_segments(expr, segments).then_some((infer::span_of(expr), None)),
    }
}

fn parse_import(argument: &Arg) -> Option<Import> {
    let mut segments = Vec::new();
    let (path_span, selected) = import_path(&argument.value, &mut segments)?;
    let mut wildcard = false;
    let mut selection_unknown = false;
    let selection = selected.map(|args| {
        let mut picked = Vec::new();
        for arg in args {
            let original = static_name(&arg.value);
            if original.as_deref() == Some("...") && arg.name.is_none() {
                wildcard = true;
                continue;
            }
            let bound = match &arg.name {
                Some(alias) => Some(alias.clone()),
                None => original.clone(),
            };
            match (original, bound) {
                (Some(original), Some(bound)) if original != "..." => picked.push(Selection {
                    original,
                    bound,
                    span: arg.span,
                }),
                _ => selection_unknown = true,
            }
        }
        picked
    });
    // A selective import binds only the selected names unless the import
    // explicitly names the module/package object.
    let object_name = match &argument.name {
        Some(alias) => Some(alias.clone()),
        None if selection.is_none() => segments.last().cloned(),
        None => None,
    };
    let target = match segments.as_slice() {
        [package] if package != "." && package != ".." => {
            Target::Package(package.clone(), path_span)
        }
        [first, ..] if first == "." || first == ".." => Target::Module(segments, path_span),
        // Non-relative modules use box's search path, which is not
        // modeled. Their aliases and selections still bind opaque values.
        _ => Target::UnresolvedModule,
    };
    Some(Import {
        target,
        object_name,
        selection,
        wildcard,
        selection_unknown,
    })
}

/// Collect every name that one `box::use(...)` call's arguments may attach
/// into the current frame, setting `*opaque = true` when any argument uses a
/// wildcard, unknown selection, or unparseable import spec. Returns early once
/// an argument is opaque without scanning the remaining arguments: callers
/// must treat every name as possibly bound while `*opaque` is set.
pub(crate) fn collect_box_use_attached_names(
    args: &[Arg],
    names: &mut FxSet<String>,
    opaque: &mut bool,
) {
    for argument in args {
        let Some(import) = parse_import(argument) else {
            *opaque = true;
            return;
        };
        if import.wildcard || import.selection_unknown {
            *opaque = true;
            return;
        }
        if let Some(object_name) = import.object_name {
            names.insert(object_name);
        }
        if let Some(selections) = import.selection {
            for selection in selections {
                names.insert(selection.bound);
            }
        }
    }
}

/// Whether any argument of a `box::use(...)` call may bind `target_name`
/// (by direct attachment, alias, wildcard `[...]`, or an unparseable/unknown
/// selection).
pub(crate) fn call_args_may_attach_name(args: &[Arg], target_name: &str) -> bool {
    args.iter().any(|argument| {
        let Some(import) = parse_import(argument) else {
            return true;
        };
        import.wildcard
            || import.selection_unknown
            || import.object_name.as_deref() == Some(target_name)
            || import.selection.as_ref().is_some_and(|selections| {
                selections
                    .iter()
                    .any(|selection| selection.bound == target_name)
            })
    })
}

/// Whether any `box::use(...)` call in `stmts`'s own frame (not nested
/// function bodies) may bind `target_name` (by direct attachment, alias,
/// wildcard `[...]`, or an unparseable/unknown selection).
pub(crate) fn stmts_may_attach_name(stmts: &[Stmt], target_name: &str) -> bool {
    let policy = Walk {
        fn_bodies: false,
        ..Walk::ALL
    };
    walk_stmts(stmts, policy, |node, _| {
        let AstNode::Expr(Expr::Call { func, args, .. }) = node else {
            return ControlFlow::Continue(Descend::Into);
        };
        if ident_name(func) != Some("box::use") {
            return ControlFlow::Continue(Descend::Into);
        }
        if call_args_may_attach_name(args, target_name) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Descend::Into)
        }
    })
    .is_break()
}

/// Whether `file` calls `box::use`, so it may import an edited module.
pub(crate) fn has_box_use(file: &SourceFile) -> bool {
    if !file.source.contains("box") {
        return false;
    }
    walk_stmts(&file.stmts, Walk::ALL, |node, _| {
        if matches!(node, AstNode::Expr(Expr::Call { func, .. }) if ident_name(func) == Some("box::use")) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(Descend::Into)
        }
    })
    .is_break()
}

/// Whether R's parser rejects `file`. Such source is never evidence: its
/// recovered AST may invent definitions.
pub(crate) fn rejected_by_r(file: &SourceFile) -> bool {
    file.leading_bom
        || !file.invalid_utf8.is_empty()
        || !file.parse_errors.is_empty()
        || !file.syntax_violations.is_empty()
}

/// Physical identity of a module path, which may name an unsaved file, so
/// an open module matches its on-disk caller under a symlinked root.
pub(crate) use ry_config::scoped_path_identity as path_identity;

fn module_candidates(caller: &Path, segments: &[String]) -> Option<[PathBuf; 4]> {
    let mut stem = caller.parent()?.to_path_buf();
    for segment in segments {
        if !matches!(segment.as_str(), "." | "..")
            && (segment.is_empty() || segment.contains(['/', '\\']))
        {
            return None;
        }
        stem.push(segment);
    }
    // `with_extension` replaces the suffix of `./foo.bar`, but box appends
    // `.r` to the entire module name and loads `foo.bar.r`.
    let suffixed = |extension: &str| {
        let mut path = stem.as_os_str().to_os_string();
        path.push(extension);
        PathBuf::from(path)
    };
    Some([
        suffixed(".r"),
        suffixed(".R"),
        stem.join("__init__.r"),
        stem.join("__init__.R"),
    ])
}

/// What loading a module does and declares, from one pass over its
/// top-level statements. Names are decoded binding names. Function bodies
/// are inert until called; only `box::export` calls inside them count.
#[derive(Default)]
struct ModuleLoad {
    /// Load-time assignments per target, including nested ones.
    counts: HashMap<String, usize>,
    /// Targets of assignment expressions, which also cover `<<-`/`%<>%`.
    expression_names: HashSet<String>,
    /// Own bindings: assignment statements, `<-`/`=` expressions, and
    /// plain or aliased imports. Legacy modules export these.
    assigned: HashSet<String>,
    /// Targets of direct `name <- function` statements.
    function_literals: Vec<String>,
    /// Calls may create caller-frame bindings, so a missing assignment does
    /// not prove a name absent.
    unmodeled_effects: bool,
    /// box's quoted imports change the lexical environment of functions.
    imports: bool,
    /// Top-level control flow or runtime writers may add legacy exports.
    legacy_open: bool,
    /// Whether any statement carries an `@export` tag.
    tagged: bool,
    tagged_names: HashSet<String>,
    /// A tagged statement may export names that are not enumerated.
    tags_open: bool,
    /// Static names of top-level `box::export()` calls.
    explicit_names: HashSet<String>,
    /// A top-level `box::export()` argument is not a static name.
    explicit_open: bool,
    top_level_export_calls: usize,
    /// `box::export` calls anywhere, including function bodies.
    export_calls: usize,
}

fn has_export_tag(lines: &[&str]) -> bool {
    for line in lines {
        let text = line.trim_start_matches([' ', '\t']);
        if text.starts_with('#') {
            // box 1.2.3's scanner requires the tag to end the line; even
            // trailing spaces make it an ordinary comment.
            if text
                .trim_start_matches('#')
                .strip_prefix('\'')
                .is_some_and(|tag| tag.trim_start_matches([' ', '\t']) == "@export")
            {
                return true;
            }
        } else if !text.is_empty() {
            return false;
        }
    }
    false
}

fn module_load(file: &SourceFile) -> ModuleLoad {
    let mut load = ModuleLoad::default();
    let lines: Vec<&str> = file.source.lines().collect();
    let mut region_start = 0;
    for statement in &file.stmts {
        let _ = walk_stmt(statement, Walk::ALL, |node, fn_depth| {
            load.visit(node, fn_depth)
        });
        let span = infer::vacuous::stmt_span(statement);
        // box begins each comment region on the line after the preceding
        // expression ends. Blank lines and ordinary comments do not end it.
        let tagged = has_export_tag(lines.get(region_start..span.line).unwrap_or_default());
        region_start = span.line
            + file.source[span.start..span.end]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
            + 1;
        load.tagged |= tagged;
        load.declare(statement, tagged);
    }
    load
}

impl ModuleLoad {
    /// Record the load-time effects of one node.
    fn visit(&mut self, node: AstNode<'_>, fn_depth: usize) -> ControlFlow<(), Descend> {
        let call = match node {
            AstNode::Expr(Expr::Call { func, args, .. }) => Some((ident_name(func), args)),
            _ => None,
        };
        if matches!(call, Some((Some("box::export"), _))) {
            self.export_calls += 1;
        }
        if fn_depth > 0 {
            return ControlFlow::Continue(Descend::Into);
        }
        let (target, operator) = match node {
            AstNode::Stmt(Stmt::Assign { target, .. }) => (Some(target), None),
            AstNode::Expr(Expr::BinOp { op, lhs, .. })
                if matches!(
                    op,
                    BinOpKind::Assign | BinOpKind::SuperAssign | BinOpKind::PipeAssign
                ) =>
            {
                (Some(lhs.as_ref()), Some(*op))
            }
            _ => (None, None),
        };
        if let Some(name) = target.and_then(static_name) {
            if let Some(op) = operator {
                if op == BinOpKind::Assign {
                    self.assigned.insert(name.clone());
                }
                self.expression_names.insert(name.clone());
            }
            *self.counts.entry(name).or_default() += 1;
        }
        let descend = match call {
            Some((Some("box::use"), args)) => {
                self.imports = true;
                self.unmodeled_effects |=
                    args.iter().any(|argument| parse_import(argument).is_none());
                Descend::Skip
            }
            Some((Some("box::export"), args))
                if args
                    .iter()
                    .all(|argument| static_name(&argument.value).is_some()) =>
            {
                Descend::Skip
            }
            // `%<>%` is dispatched through an operator, and executed braced
            // or conditional expressions can write bindings without a
            // top-level Stmt::Assign.
            Some(_) => {
                self.unmodeled_effects = true;
                Descend::Into
            }
            None if matches!(
                node,
                AstNode::Expr(
                    Expr::BinOp {
                        op: BinOpKind::PipeAssign,
                        ..
                    } | Expr::Block { .. }
                        | Expr::If { .. }
                )
            ) =>
            {
                self.unmodeled_effects = true;
                Descend::Into
            }
            None => Descend::Into,
        };
        ControlFlow::Continue(descend)
    }

    /// Record the names one top-level statement binds or exports.
    fn declare(&mut self, statement: &Stmt, tagged: bool) {
        match statement {
            Stmt::Expr(Expr::Call { func, args, .. }) if ident_name(func) == Some("box::use") => {
                for argument in args {
                    let Some(import) = parse_import(argument) else {
                        self.tags_open |= tagged;
                        continue;
                    };
                    // Plain and explicitly aliased imports bind in the module
                    // namespace. A tag also exports that object and the
                    // attached aliases; a wildcard may add unenumerated names.
                    if let Some(name) = import.object_name {
                        if tagged {
                            self.tagged_names.insert(name.clone());
                        }
                        self.assigned.insert(name);
                    }
                    if tagged {
                        self.tagged_names.extend(
                            import
                                .selection
                                .into_iter()
                                .flatten()
                                .map(|selection| selection.bound),
                        );
                        self.tags_open |= import.wildcard || import.selection_unknown;
                    }
                }
            }
            Stmt::Expr(Expr::Call { func, args, .. })
                if ident_name(func) == Some("box::export") =>
            {
                self.top_level_export_calls += 1;
                for argument in args {
                    match static_name(&argument.value) {
                        Some(name) => {
                            self.explicit_names.insert(name);
                        }
                        None => self.explicit_open = true,
                    }
                }
            }
            Stmt::Assign {
                target,
                value,
                span,
            } => {
                // The parser wraps a statement `foo <<- value` in
                // Stmt::Assign with a SuperAssign spanning the whole
                // statement. It writes no own binding, and box rejects a tag
                // on it. `foo <- (bar <<- value)` has a smaller inner span.
                let direct_superassignment = matches!(value, Expr::BinOp { op: BinOpKind::SuperAssign, lhs, span: marker, .. }
                    if marker == span && static_name(lhs) == static_name(target));
                let Some(name) = static_name(target).filter(|_| !direct_superassignment) else {
                    self.tags_open |= tagged;
                    return;
                };
                if matches!(value, Expr::Function { .. }) {
                    self.function_literals.push(name.clone());
                }
                if tagged {
                    self.tagged_names.insert(name.clone());
                }
                self.assigned.insert(name);
            }
            _ => {
                self.tags_open |= tagged;
                self.legacy_open |= match statement {
                    Stmt::If { .. } | Stmt::For { .. } | Stmt::While { .. } => true,
                    Stmt::Expr(Expr::Call { func, .. }) => matches!(
                        ident_name(func),
                        Some("assign" | "delayedAssign" | "makeActiveBinding")
                    ),
                    _ => false,
                };
            }
        }
    }

    /// The exported names, and whether that set is complete.
    fn exports(&self) -> (HashSet<String>, bool) {
        let complete = !self.unmodeled_effects;
        // A braced, conditional, or otherwise nested export call may add
        // names at runtime. It also prevents legacy fallback, even when it
        // declares no statically readable name.
        if self.export_calls > 0 {
            return (
                self.explicit_names.clone(),
                complete && !self.explicit_open && self.export_calls == self.top_level_export_calls,
            );
        }
        // box 1.2.3 falls back to legacy exports when tags name nothing.
        // An aliased or computed box::export() can extend a tagged module's
        // inventory during load. Only an effect-free body proves absence.
        if self.tagged && (self.tags_open || !self.tagged_names.is_empty()) {
            return (self.tagged_names.clone(), complete && !self.tags_open);
        }
        // Legacy modules export their own non-dot bindings. Imported names
        // live in an attachment environment and are not implicitly
        // re-exported. Dynamic writes or control flow make absence uncertain.
        let names = self
            .assigned
            .iter()
            .filter(|name| !name.starts_with('.'))
            .cloned()
            .collect();
        (names, complete && !self.legacy_open)
    }

    /// Whether the collected signature describes `name`'s final value: a
    /// single direct literal binding with no other load-time assignment to
    /// the name. Control-flow bindings count. Nested function bodies do not.
    fn stable_functions(&self) -> HashSet<&str> {
        if self.unmodeled_effects {
            return HashSet::new();
        }
        self.function_literals
            .iter()
            .filter(|name| self.counts.get(*name) == Some(&1))
            .map(String::as_str)
            .collect()
    }
}

/// Bind a selected or wildcard attachment. box attaches it in a parent of
/// the caller's environment, so an existing own binding stays visible; a
/// call skips an own non-function value and may reach the attachment.
/// Inside a function an existing binding may instead belong to an
/// enclosing frame, which the attachment shadows.
fn bind_attachment(scope: &mut Scope, name: &str, export: Option<&BoxExport>, top_level: bool) {
    if let Some(own) = scope.get(name)
        && !matches!(scope.box_objects.get(name), Some(BoxObject::Attached(_)))
    {
        let own_function = own.mode == Mode::Function;
        if !top_level {
            scope.insert(name.to_string(), RType::unknown());
        }
        if !top_level || !own_function {
            scope.set_box_object(name, BoxObject::OpaqueCall);
        }
        return;
    }
    let value = export.map_or_else(RType::unknown, |export| export.value.clone());
    let callable = export.and_then(|export| export.callable.clone());
    scope.insert(name.to_string(), value);
    scope.set_box_attachment(name, callable);
}

impl Scope {
    /// An attachment lives in a parent environment. After a local write of
    /// a value that may not be a function, a call can still reach it, so
    /// calls through the name stay opaque until a function is assigned.
    pub(crate) fn box_call_after_write(&self, name: &str, value: &RType) -> bool {
        // `Scope::insert` asks on every write; most scopes have no box objects.
        !self.box_objects.is_empty()
            && value.mode != Mode::Function
            && matches!(
                self.box_objects.get(name),
                Some(BoxObject::Attached(_) | BoxObject::OpaqueCall)
            )
    }

    /// `box_call_after_write` for writers that journal the whole binding.
    pub(crate) fn replace_box_call_after_write(&mut self, name: &str, value: &RType) {
        if self.box_call_after_write(name, value) {
            self.box_objects
                .insert(name.to_string(), BoxObject::OpaqueCall);
        } else {
            self.box_objects.remove(name);
        }
    }

    /// Effect invalidation forgets values, not the attachments beneath them.
    pub(crate) fn keep_box_calls_after_writes(&mut self) {
        self.box_objects.retain(|_, object| {
            let call = matches!(object, BoxObject::Attached(_) | BoxObject::OpaqueCall);
            *object = BoxObject::OpaqueCall;
            call
        });
    }

    fn set_box_attachment(&mut self, name: &str, callable: Option<BoxCallable>) {
        // Other call stages see a package function through its alias.
        if let Some(BoxCallable::Package(target)) = &callable {
            self.set_function_alias(name, target.clone());
        }
        self.set_box_object(name, BoxObject::Attached(callable));
    }

    /// Install the provenance from `join_box_provenance` after a branch
    /// merge. Disagreeing paths leave a binding whose calls are opaque.
    pub(crate) fn apply_box_provenance(&mut self, joined: Vec<(String, Option<BoxObject>)>) {
        for (name, object) in joined {
            if self.box_objects.get(&name) == object.as_ref() {
                continue;
            }
            self.journal_binding(&name);
            if let Some(BoxObject::Attached(Some(BoxCallable::Package(_)))) =
                self.box_objects.get(&name)
            {
                self.function_aliases.remove(&name);
            }
            match object {
                Some(BoxObject::Attached(callable)) => self.set_box_attachment(&name, callable),
                Some(object) => {
                    self.box_objects.insert(name, object);
                }
                None => {
                    self.box_objects.remove(&name);
                }
            }
        }
    }
}

/// For each name with a box object on some path, the object every path
/// agrees on, or `OpaqueCall`. Binding types cannot tell two opaque module
/// objects apart. A `None` path is the pre-branch scope.
pub(crate) fn join_box_provenance(
    scope: &Scope,
    paths: &[Option<&BranchDelta>],
) -> Vec<(String, Option<BoxObject>)> {
    let mut names: HashSet<&str> = scope.box_objects.keys().map(String::as_str).collect();
    for delta in paths.iter().flatten() {
        names.extend(delta.box_object_names());
    }
    names
        .into_iter()
        .filter_map(|name| {
            let mut objects = paths.iter().map(|path| match path {
                Some(delta) => delta.box_object(scope, name),
                None => scope.box_objects.get(name),
            });
            let first = objects.next()?;
            let joined = if objects.all(|other| other == first) {
                first.cloned()
            } else {
                Some(BoxObject::OpaqueCall)
            };
            Some((name.to_string(), joined))
        })
        .collect()
}

/// `object$member` on a box object, with the member's decoded name.
pub(crate) fn box_member<'a>(
    expr: &'a Expr,
    scope: &Scope,
) -> Option<(&'a Expr, BoxObject, String)> {
    let Expr::Index {
        base,
        kind: IndexKind::Dollar,
        args,
        ..
    } = expr
    else {
        return None;
    };
    let object = match scope.box_objects.get(ident_name(base)?)? {
        object @ (BoxObject::Package(_) | BoxObject::Module(_)) => object.clone(),
        // Other attachments keep their value's ordinary `$` inference.
        _ => return None,
    };
    let member = args.first()?.name.clone()?;
    Some((base, object, member))
}

/// Read and parse an existing module file within the size limit.
fn read_module(path: &Path, identity: &Path) -> Option<SourceFile> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MODULE_BYTES {
        return None;
    }
    let decoded = ry_workspace::read_r_source_decoded(path).ok()?;
    let mut file = ry_core::RParser::new()
        .ok()?
        .parse(&path.to_string_lossy(), &decoded.text)
        .ok()?;
    decoded.attach_boundary_findings(&mut file);
    file.native_path = Some(identity.to_path_buf());
    Some(file)
}

impl Checker {
    fn box_caller(&self) -> &Path {
        self.native_path.as_deref().unwrap_or(Path::new(&self.path))
    }

    /// Embedded packages whose vendored `r-typeshed` inventories have been
    /// audited for complete live exports (including lazydata and load-time
    /// exports; `sims1253/r-typeshed#185`). Other embedded stubs remain open
    /// until they declare `"exports_complete": true` upstream.
    const AUDITED_COMPLETE_EMBEDDED_PACKAGES: &'static [&'static str] = &[
        "dplyr",
        "generics",
        "purrr",
        "recipes",
        "tidyr",
        "tidyverse",
    ];

    /// Build a package's export inventory for `box::use()` (#1063).
    ///
    /// Completeness (`complete: true`) requires a non-partial, non-degraded
    /// stub for a non-base package that either declares `"exports_complete": true`
    /// or is an audited complete embedded package. Unaudited embedded stubs
    /// (such as `stringr`, whose lazydata datasets are not yet listed) and
    /// installed `NAMESPACE` files alone stay open (`complete: false`) because
    /// lazydata and `.onLoad()` / `namespaceExport()` hooks are absent from
    /// literal `NAMESPACE` directives.
    fn box_package_inventory(&mut self, package: &str) -> Arc<BoxInventory> {
        let key = (self.box_caller().to_path_buf(), package.to_string());
        if let Some(inventory) = self.box_package_cache.get(&key) {
            return Arc::clone(inventory);
        }
        let mut exports = BTreeMap::new();
        let mut dataset_names = HashSet::new();
        let mut complete = false;
        if package != "base"
            && let Some(typeshed) = self.package_typeshed(package)
        {
            complete = !crate::resolve::BASE_DATABASE_PACKAGES.contains(&package)
                && !typeshed.partial
                && !typeshed.degraded
                && (typeshed.exports_complete
                    || (!ry_typeshed::has_user_stub(&self.user_stubs, package)
                        && Self::AUDITED_COMPLETE_EMBEDDED_PACKAGES.contains(&package)));
            for (name, sig) in &typeshed.functions {
                exports.insert(name.clone(), RType::scalar(Mode::Function));
                for alias in &sig.aliases {
                    exports.insert(alias.clone(), RType::scalar(Mode::Function));
                }
            }
            for (name, value) in &typeshed.datasets {
                dataset_names.insert(name.clone());
                exports.insert(name.clone(), infer::json_rtype_to_rtype(value));
            }
        } else if crate::resolve::BASE_DATABASE_PACKAGES.contains(&package) {
            let custom_base = package == "base" && self.user_stubs.contains_key(package);
            if let Some(typeshed) = self
                .user_stubs
                .get(package)
                .or_else(|| self.typeshed.custom_ref())
            {
                let ambient: HashSet<&str> = typeshed
                    .globals
                    .ambient_functions
                    .iter()
                    .map(String::as_str)
                    .collect();
                let mut names = typeshed.standard_package_exports(package);
                if custom_base && typeshed.standard_packages.is_empty() {
                    names.extend(
                        typeshed
                            .functions
                            .keys()
                            .chain(typeshed.datasets.keys())
                            .map(String::as_str)
                            .filter(|name| {
                                typeshed.standard_package_export_owner(name).is_none()
                                    && !crate::resolve::BASE_DATABASE_PACKAGES.iter().any(|pkg| {
                                        typeshed.standard_package_has_namespace_member(pkg, name)
                                    })
                            }),
                    );
                }
                for name in names {
                    if typeshed.functions.contains_key(name) || ambient.contains(name) {
                        exports.insert(name.to_string(), RType::scalar(Mode::Function));
                    } else if let Some(value) = typeshed.datasets.get(name) {
                        dataset_names.insert(name.to_string());
                        exports.insert(name.to_string(), infer::json_rtype_to_rtype(value));
                    } else {
                        exports.insert(name.to_string(), RType::unknown());
                    }
                }
            } else {
                for name in self.typeshed.standard_package_exports(package) {
                    if self.typeshed.has_function(name) || self.typeshed.has_ambient_function(name)
                    {
                        exports.insert(name.to_string(), RType::scalar(Mode::Function));
                    } else if let Some(value) = self.typeshed.dataset(name) {
                        dataset_names.insert(name.to_string());
                        exports.insert(name.to_string(), infer::json_rtype_to_rtype(value));
                    } else {
                        exports.insert(name.to_string(), RType::unknown());
                    }
                }
            }
        }
        if let Some(installed) = ry_workspace::installed_exports_for_file(package, &key.0) {
            exports.retain(|name, _| dataset_names.contains(name) || installed.contains(name));
            for name in installed {
                exports.entry(name).or_insert_with(RType::unknown);
            }
        }
        let exports = exports
            .into_iter()
            .map(|(name, value)| {
                let callable = (value.mode == Mode::Function)
                    .then(|| BoxCallable::Package(format!("{package}::{name}")));
                (name, BoxExport { value, callable })
            })
            .collect();
        let inventory = Arc::new(BoxInventory { exports, complete });
        self.box_package_cache.insert(key, Arc::clone(&inventory));
        inventory
    }

    fn box_module_inventory(
        &mut self,
        segments: &[String],
        span: Span,
    ) -> Option<Arc<BoxInventory>> {
        // The LSP keys non-file buffers by URI. They have no directory
        // against which we can resolve a relative module.
        if self.native_path.is_none()
            && self.box_caller().is_relative()
            && self.path.split('/').next()?.contains(':')
        {
            return None;
        }
        for candidate in module_candidates(self.box_caller(), segments)? {
            let identity = path_identity(&candidate)?;
            // A module that is still loading closes an import cycle.
            if self.box_loading.contains(&identity) {
                self.box_cycle = true;
                return None;
            }
            if let Some(inventory) = self.box_modules.inventories.lock().unwrap().get(&identity) {
                self.box_cycle |= inventory.is_none();
                return inventory.clone();
            }
            let mut file = match self.box_modules.sources.get(&identity) {
                Some(Some(source)) => Arc::clone(source),
                // An open buffer outside this check: its disk copy may be stale.
                Some(None) => return None,
                // Only an absent candidate permits the next spelling. An
                // existing but unsupported preferred `.r` is the module box
                // selects; `.R` would describe a different module.
                None => match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => Arc::new(read_module(&candidate, &identity)?),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => return None,
                },
            };
            if rejected_by_r(&file) {
                return None;
            }
            // box loads a module from its canonical path, so its own
            // relative imports resolve beside the symlink target.
            if file.native_path.as_deref() != Some(identity.as_path()) {
                let mut canonical = SourceFile::clone(&file);
                canonical.native_path = Some(identity.clone());
                file = Arc::new(canonical);
            }
            let (inventory, cycle) = self.analyze_box_module(&file, &identity);
            let inventory = (!cycle).then(|| Arc::new(inventory));
            self.box_cycle |= cycle;
            self.box_modules
                .inventories
                .lock()
                .unwrap()
                .insert(identity, inventory.clone());
            return inventory;
        }
        // Only NotFound advances to the next candidate. An unreadable
        // module, an open buffer or a cycle returns above.
        self.emit(
            Severity::Warning,
            span,
            "RY131",
            format!("box module `{}` not found", segments.join("/")),
        );
        None
    }

    /// The module's inventory, and whether its analysis met an import cycle.
    fn analyze_box_module(&self, file: &SourceFile, identity: &Path) -> (BoxInventory, bool) {
        let load = module_load(file);
        let stable_functions = load.stable_functions();
        let (exported, complete) = load.exports();
        let mut nested = Checker::new(&file.path);
        nested.box_modules = Arc::clone(&self.box_modules);
        nested.box_loading = self.box_loading.clone();
        nested.box_loading.push(identity.to_path_buf());
        nested.set_user_stubs(Arc::clone(&self.user_stubs));
        let (_, scope) = nested.check_with_scope(file);
        let mut inventory = BoxInventory {
            complete: complete && exported.iter().all(|name| scope.get(name).is_some()),
            ..BoxInventory::default()
        };
        for name in exported {
            let value = scope.get(&name);
            let written = load.counts.contains_key(&name);
            // An imported callable keeps its provenance only when nothing
            // at module load may replace it.
            let imported = !load.unmodeled_effects && !written;
            let alias = scope.function_alias(&name);
            let callable = match (scope.box_objects.get(&name), alias) {
                (Some(BoxObject::Attached(callable)), _) if imported => callable.clone(),
                (_, None)
                    if stable_functions.contains(name.as_str())
                        && value.is_some_and(|value| value.mode == Mode::Function) =>
                {
                    // Refinement starts from formals, without the module's
                    // lexical imports. It can borrow a base signature for a
                    // replaced name, so retain formals with an unknown return.
                    nested.fn_table.functions.live_named(&name).map(|function| {
                        let mut params = function.params.clone();
                        if nested.return_may_be_masked() {
                            for param in &mut params {
                                param.required = param.required_without_return;
                            }
                        }
                        BoxCallable::Function(Arc::new(BoxFunction {
                            params,
                            return_type: if load.imports {
                                RType::unknown()
                            } else {
                                nested.return_slots.get(function.return_slot)
                            },
                        }))
                    })
                }
                _ => None,
            };
            let stale_callable = value.is_some_and(|value| value.mode == Mode::Function)
                && written
                && !stable_functions.contains(name.as_str());
            let value = if load.unmodeled_effects
                || load.expression_names.contains(&name)
                || stale_callable
            {
                RType::unknown()
            } else {
                value.cloned().unwrap_or_else(RType::unknown)
            };
            inventory
                .exports
                .insert(name, BoxExport { value, callable });
        }
        (inventory, nested.box_cycle)
    }

    fn infer_box_use(&mut self, args: &[Arg], scope: &mut Scope) -> RType {
        for argument in args {
            let Some(import) = parse_import(argument) else {
                // A computed argument is outside the static model. box
                // quotes it, so evaluating it here would invent RY010s.
                if let Some(alias) = argument.name.clone() {
                    scope.insert(alias, RType::unknown());
                }
                continue;
            };
            let (inventory, object) = match import.target {
                Target::Package(package, path_span) => {
                    self.check_declared_package_dependency(&package, path_span);
                    (
                        Some(self.box_package_inventory(&package)),
                        Some(BoxObject::Package(package)),
                    )
                }
                Target::Module(segments, path_span) => {
                    let inventory = self.box_module_inventory(&segments, path_span);
                    let object = inventory.clone().map(BoxObject::Module);
                    (inventory, object)
                }
                Target::UnresolvedModule => (None, None),
            };
            if let Some(object_name) = import.object_name {
                // box module objects are environments, not lists. An opaque
                // type avoids inventing list schema or length facts.
                scope.insert(object_name.clone(), RType::unknown());
                if let Some(object) = &object {
                    scope.set_box_object(object_name, object.clone());
                }
            }
            let top_level = self.enclosing_formals.is_empty();
            let selections = import.selection.unwrap_or_default();
            for selection in &selections {
                let export = inventory
                    .as_ref()
                    .and_then(|inventory| inventory.exports.get(&selection.original));
                if export.is_none()
                    && inventory
                        .as_ref()
                        .is_some_and(|inventory| inventory.complete)
                {
                    let message = match &object {
                        Some(BoxObject::Package(package)) => {
                            format!(
                                "package `{package}` does not export `{}`",
                                selection.original
                            )
                        }
                        _ => format!("box module does not export `{}`", selection.original),
                    };
                    self.emit(Severity::Warning, selection.span, "RY118", message);
                }
                bind_attachment(scope, &selection.bound, export, top_level);
            }
            if import.wildcard {
                if let Some(inventory) = &inventory {
                    // Renaming an export removes its original spelling.
                    for (name, export) in &inventory.exports {
                        if !selections.iter().any(|selection| {
                            selection.original == *name && selection.bound != *name
                        }) {
                            bind_attachment(scope, name, Some(export), top_level);
                        }
                    }
                }
                scope.search_path_unknown |= !inventory.is_some_and(|inventory| inventory.complete);
            }
            scope.search_path_unknown |= import.selection_unknown;
        }
        RType::new(Mode::Null, Length::Zero)
    }

    /// Exact `$` lookup on a box object.
    pub(crate) fn infer_box_member(
        &mut self,
        object: &BoxObject,
        member: &str,
        span: Span,
    ) -> RType {
        let inventory = match object {
            BoxObject::Package(package) => self.box_package_inventory(package),
            BoxObject::Module(inventory) => Arc::clone(inventory),
            BoxObject::Attached(_) | BoxObject::OpaqueCall => return RType::unknown(),
        };
        if let Some(export) = inventory.exports.get(member) {
            return export.value.clone();
        }
        if inventory.complete {
            let message = match object {
                BoxObject::Package(package) => {
                    format!("package `{package}` does not export `{member}`")
                }
                _ => format!("box module does not export `{member}`"),
            };
            self.emit(Severity::Warning, span, "RY118", message);
        }
        RType::unknown()
    }

    /// Calls through box objects, imported functions, and `box::` itself.
    /// `None` leaves the call to the ordinary resolution path.
    pub(crate) fn infer_box_call(
        &mut self,
        func: &Expr,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
        environment_known_before_call: bool,
    ) -> Option<RType> {
        if let Some((_, object, member)) = box_member(func, scope) {
            let resolved = match object {
                BoxObject::Package(package) => {
                    self.infer(func, scope);
                    let exported = self
                        .box_package_inventory(&package)
                        .exports
                        .contains_key(&member);
                    Some((
                        exported.then(|| BoxCallable::Package(format!("{package}::{member}"))),
                        RType::unknown(),
                    ))
                }
                BoxObject::Module(inventory) => {
                    // Infer the member itself for its RY118.
                    let member_type = self.infer(func, scope);
                    let fallback = member_type
                        .fn_sig()
                        .map(|signature| (*signature.return_type).clone())
                        .unwrap_or_else(RType::unknown);
                    let callable = inventory
                        .exports
                        .get(&member)
                        .and_then(|export| export.callable.clone());
                    Some((callable, fallback))
                }
                BoxObject::Attached(_) | BoxObject::OpaqueCall => None,
            };
            if let Some((callable, fallback)) = resolved {
                if let Some(callable) = callable {
                    return Some(self.infer_box_callable(
                        &member,
                        &callable,
                        args,
                        scope,
                        span,
                        environment_known_before_call,
                    ));
                }
                self.infer_args_for_diagnostics(args, scope);
                return Some(fallback);
            }
        }
        let name = binding_name(func)?;
        let opaque = match scope.box_objects.get(name).cloned() {
            Some(BoxObject::Attached(Some(callable))) => {
                return Some(self.infer_box_callable(
                    name,
                    &callable,
                    args,
                    scope,
                    span,
                    environment_known_before_call,
                ));
            }
            Some(BoxObject::OpaqueCall) => true,
            // An opaque attachment may be a function, so base or project
            // signatures of the same name do not describe the call.
            Some(BoxObject::Attached(None)) => scope
                .get(name)
                .is_some_and(|value| value.mode.is_unknown_or_non_vector()),
            _ => false,
        };
        if opaque {
            self.infer_args_for_diagnostics(args, scope);
            return Some(RType::unknown());
        }
        (name == "box::use"
            && !self.qualified_name_bound_locally(name, scope)
            && !crate::infer::ops_chooser::operator_rebound(self, "::", scope))
        .then(|| {
            self.maybe_check_undeclared_namespace_access(name, infer::span_of(func), scope);
            self.infer_box_use(args, scope)
        })
    }

    fn infer_box_callable(
        &mut self,
        name: &str,
        callable: &BoxCallable,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
        environment_known_before_call: bool,
    ) -> RType {
        match callable {
            BoxCallable::Function(function) => {
                self.infer_box_function_call(name, function, args, scope, span)
            }
            BoxCallable::Package(target) => {
                let callee = Expr::Ident {
                    name: target.clone(),
                    span,
                };
                self.infer_call_inner(&callee, args, scope, span, environment_known_before_call)
            }
        }
    }

    fn infer_box_function_call(
        &mut self,
        name: &str,
        function: &BoxFunction,
        args: &[Arg],
        scope: &mut Scope,
        span: Span,
    ) -> RType {
        let names: Vec<&str> = function
            .params
            .iter()
            .map(|param| param.name.as_str())
            .collect();
        let matches = infer::match_arguments(&names, args);
        // Box members carry no call-site binding evidence.
        self.check_call_arity(name, &function.params, None, args, &matches, true, span);
        for (index, argument) in args.iter().enumerate() {
            let parameter = matches.param_for_arg[index]
                .or(matches.dots)
                .and_then(|index| function.params.get(index));
            if parameter
                .and_then(|parameter| {
                    let forced =
                        infer::omits_forcing_default(&function.params, &matches, args, parameter);
                    self.infer_user_param_arg(parameter, forced, &argument.value, scope)
                })
                .is_none()
            {
                self.infer(&argument.value, scope);
            }
        }
        function.return_type.clone()
    }
}
