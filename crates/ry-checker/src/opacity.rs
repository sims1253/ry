//! Opacity statistics (#809): how many call results the diagnostic walk
//! inferred to an opaque type, and why, where ry knows the reason. These
//! are reported by `ry check --statistics` and `ry dump-facts --opacity`,
//! never as diagnostics. Capture is off by default, so a plain check pays
//! nothing.

use std::collections::BTreeMap;
use std::ops::ControlFlow;

use ry_core::Span;
use ry_core::ast::{Arg, Expr, Stmt};
use ry_core::types::RType;
use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmts};

use crate::infer::semantic_argument_name;
use crate::{Checker, Scope};

/// Why a call result is opaque. Only reasons ry attributes at the exact
/// point the result is decided are listed; every other opaque result is
/// unattributed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpacityReason {
    /// The callee is no local binding, project function, or stub.
    NoStub,
    /// The callee is a `NAMESPACE` import that no stub covers.
    ImportWithoutStub,
    /// An S3 generic dispatches on a value of unknown class.
    S3UnknownClass,
    /// S4 method selection cannot decide between candidates.
    S4Uncertain,
}

impl OpacityReason {
    pub const ALL: [OpacityReason; 4] = [
        OpacityReason::NoStub,
        OpacityReason::ImportWithoutStub,
        OpacityReason::S3UnknownClass,
        OpacityReason::S4Uncertain,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            OpacityReason::NoStub => "no-stub",
            OpacityReason::ImportWithoutStub => "import-without-stub",
            OpacityReason::S3UnknownClass => "s3-unknown-class",
            OpacityReason::S4Uncertain => "s4-uncertain",
        }
    }
}

/// One call site the diagnostic walk inferred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOpacity {
    pub span: Span,
    pub opaque: bool,
    /// Set only on an opaque call whose reason is attributed.
    pub reason: Option<OpacityReason>,
    /// The callee as the report names it: `pkg::name` when the package is
    /// known, else the bare name. Set only with `reason`.
    pub callee: Option<String>,
    /// Index into [`FileOpacity::functions`] of the innermost function
    /// containing the call; `None` at top level.
    pub function: Option<usize>,
}

/// A function body the diagnostic walk entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionOpacity {
    pub name: Option<String>,
    pub span: Span,
}

/// One file's call observations, sorted by source position.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileOpacity {
    pub calls: Vec<CallOpacity>,
    pub functions: Vec<FunctionOpacity>,
}

impl FileOpacity {
    pub fn summary(&self) -> OpacitySummary {
        let mut summary = OpacitySummary::default();
        for call in &self.calls {
            summary.add_call(call);
        }
        summary
    }

    /// Per function body, the summary of the calls directly inside it
    /// (not inside nested functions), in source order. One pass over the
    /// calls.
    pub fn function_summaries(&self) -> Vec<(&FunctionOpacity, OpacitySummary)> {
        let mut summaries = vec![OpacitySummary::default(); self.functions.len()];
        for call in &self.calls {
            if let Some(summary) = call.function.and_then(|index| summaries.get_mut(index)) {
                summary.add_call(call);
            }
        }
        self.functions.iter().zip(summaries).collect()
    }
}

/// Counts over any set of call observations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpacitySummary {
    pub calls: usize,
    pub opaque: usize,
    /// Attributed opaque calls per reason; `opaque` minus their sum is
    /// unattributed.
    pub reasons: BTreeMap<OpacityReason, usize>,
    /// Call sites per callee with an attributed missing stub
    /// (`no-stub` or `import-without-stub`).
    pub unstubbed: BTreeMap<String, usize>,
}

impl OpacitySummary {
    fn add_call(&mut self, call: &CallOpacity) {
        self.calls += 1;
        if !call.opaque {
            return;
        }
        self.opaque += 1;
        let Some(reason) = call.reason else { return };
        *self.reasons.entry(reason).or_default() += 1;
        if matches!(
            reason,
            OpacityReason::NoStub | OpacityReason::ImportWithoutStub
        ) && let Some(callee) = &call.callee
        {
            match self.unstubbed.get_mut(callee) {
                Some(count) => *count += 1,
                None => {
                    self.unstubbed.insert(callee.clone(), 1);
                }
            }
        }
    }

    pub fn merge(&mut self, other: &OpacitySummary) {
        self.calls += other.calls;
        self.opaque += other.opaque;
        for (reason, count) in &other.reasons {
            *self.reasons.entry(*reason).or_default() += count;
        }
        for (callee, count) in &other.unstubbed {
            *self.unstubbed.entry(callee.clone()).or_default() += count;
        }
    }

    pub fn unattributed(&self) -> usize {
        self.opaque - self.reasons.values().sum::<usize>()
    }

    /// Unstubbed callees by call sites, most first, ties by name.
    pub fn top_unstubbed(&self, limit: usize) -> Vec<(&str, usize)> {
        let mut rows: Vec<_> = self
            .unstubbed
            .iter()
            .map(|(callee, count)| (callee.as_str(), *count))
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rows.truncate(limit);
        rows
    }
}

/// Why a call is opaque, and the callee to stub.
type Origin = (OpacityReason, String);

/// What the diagnostic walk records while capture is on. Keyed by span, so
/// a call the walk visits twice keeps its last observation.
#[derive(Debug, Default)]
pub(crate) struct OpacityCapture {
    /// Per call: its span, whether the result is opaque, and the reason
    /// recorded while inferring that same visit.
    calls: BTreeMap<(usize, usize), (Span, bool, Option<Origin>)>,
    /// Reasons noted by the call being inferred, consumed when the call's
    /// result is observed.
    /// `None` marks a call whose head R never resolves (RY123), which
    /// records no reason at all.
    pending: BTreeMap<(usize, usize), Option<Origin>>,
}

fn key(span: Span) -> (usize, usize) {
    (span.start, span.end)
}

/// Every function literal in `stmts`, sorted by position, named after the
/// identifier it is assigned to, the argument it is passed as
/// (`list(f = function() ...)`), or the formal whose default it is.
fn function_bodies(stmts: &[Stmt]) -> Vec<FunctionOpacity> {
    let mut inventory = FunctionInventory::default();
    let _ = walk_stmts(stmts, Walk::ALL, |node, _| inventory.visit(node));
    let FunctionInventory { names, mut spans } = inventory;
    spans.sort_by_key(|span| key(*span));
    spans.dedup_by_key(|span| key(*span));
    spans
        .into_iter()
        .map(|span| FunctionOpacity {
            name: names.get(&key(span)).cloned(),
            span,
        })
        .collect()
}

#[derive(Default)]
struct FunctionInventory {
    names: BTreeMap<(usize, usize), String>,
    spans: Vec<Span>,
}

impl FunctionInventory {
    fn name(&mut self, value: &Expr, name: &str) {
        if let Expr::Function { span, .. } = value {
            self.names
                .insert(key(*span), semantic_argument_name(name).to_string());
        }
    }

    fn visit(&mut self, node: AstNode<'_>) -> ControlFlow<(), Descend> {
        match node {
            AstNode::Stmt(Stmt::Assign {
                target: Expr::Ident { name: target, .. },
                value,
                ..
            }) => self.name(value, target),
            AstNode::Expr(Expr::Call { args, .. }) => {
                for arg in args {
                    if let Some(tag) = &arg.name {
                        self.name(&arg.value, tag);
                    }
                }
            }
            AstNode::Expr(Expr::Function { params, span, .. })
            | AstNode::Stmt(Stmt::FunctionDef { params, span, .. }) => {
                self.spans.push(*span);
                // The walker skips formals, but the diagnostic walk infers
                // their defaults, so functions defined there count too.
                for param in params {
                    if let Some(default) = &param.default {
                        self.name(default, &param.name);
                        let _ = walk_expr(default, Walk::ALL, |node, _| self.visit(node));
                    }
                }
            }
            _ => {}
        }
        ControlFlow::Continue(Descend::Into)
    }
}

/// The ranking key of a callee: `name`, or `pkg::member`. `None` for an
/// internal `pkg:::member` (stubs describe exports, and the decoded
/// spelling cannot tell it from a backticked member `` pkg::`:member` ``)
/// and for any other member that contains a colon.
fn callee_key(name: &str) -> Option<String> {
    let Some((package, member)) = name.split_once("::") else {
        return Some(name.to_string());
    };
    (!package.contains(':') && !member.contains(':')).then(|| name.to_string())
}

impl Checker {
    /// Record opacity statistics during the diagnostic walk. See
    /// [`FileOpacity`].
    pub fn enable_opacity_capture(&mut self) {
        self.opacity = Some(Box::default());
    }

    /// Take the opacity observations of the latest check of the file whose
    /// statements are `stmts`. `None` unless
    /// [`enable_opacity_capture`](Self::enable_opacity_capture) was called.
    pub fn take_opacity(&mut self, stmts: &[Stmt]) -> Option<FileOpacity> {
        let capture = std::mem::take(self.opacity.as_deref_mut()?);
        let functions = function_bodies(stmts);
        // Calls and functions are both sorted by start, and AST spans nest,
        // so one sweep with a stack of open functions finds each call's
        // innermost function.
        let mut open: Vec<usize> = Vec::new();
        let mut next = 0;
        let calls = capture
            .calls
            .into_values()
            .map(|(span, opaque, origin)| {
                while let Some(function) = functions.get(next)
                    && function.span.start <= span.start
                {
                    open.push(next);
                    next += 1;
                }
                while open
                    .last()
                    .is_some_and(|&index| functions[index].span.end < span.end)
                {
                    open.pop();
                }
                let origin = origin.filter(|_| opaque);
                CallOpacity {
                    span,
                    opaque,
                    reason: origin.as_ref().map(|(reason, _)| *reason),
                    callee: origin.map(|(_, callee)| callee),
                    function: open.last().copied(),
                }
            })
            .collect();
        Some(FileOpacity { calls, functions })
    }

    /// Drop every observation so far, keeping capture on.
    pub(crate) fn reset_opacity_capture(&mut self) {
        if let Some(capture) = self.opacity.as_deref_mut() {
            *capture = OpacityCapture::default();
        }
    }

    fn opacity_capture(&mut self) -> Option<&mut OpacityCapture> {
        if self.discarding {
            return None;
        }
        self.opacity.as_deref_mut()
    }

    /// The diagnostic walk inferred the call at `span` to `result`. The
    /// reason noted during this visit, if any, goes with it; a later visit
    /// replaces both. Returns the reason when the result is opaque and
    /// attributed.
    pub(crate) fn observe_call_opacity(
        &mut self,
        span: Span,
        result: &RType,
    ) -> Option<OpacityReason> {
        let capture = self.opacity_capture()?;
        let origin = capture.pending.remove(&key(span)).flatten();
        let opaque = result.mode.is_unknown();
        let reason = origin
            .as_ref()
            .filter(|_| opaque)
            .map(|(reason, _)| *reason);
        capture.calls.insert(key(span), (span, opaque, origin));
        reason
    }

    /// The call at `span` returns an opaque result for `reason`.
    pub(crate) fn note_opaque_call(&mut self, span: Span, reason: OpacityReason, callee: &str) {
        if let Some(capture) = self.opacity_capture()
            && let Some(callee) = callee_key(callee)
            && capture.pending.get(&key(span)) != Some(&None)
        {
            capture.pending.insert(key(span), Some((reason, callee)));
        }
    }

    /// The head `name` of the call at `span` is a qualified access into a
    /// namespace proven unloaded here (RY123): R fails before any stub or
    /// dispatch could matter. Checked before the arguments are inferred,
    /// since they may clear the fact.
    pub(crate) fn note_call_head_namespace(&mut self, span: Span, name: &str, scope: &Scope) {
        if self.opacity.is_none() || scope.failed_namespaces.is_empty() {
            return;
        }
        let unloaded = name.contains("::")
            && crate::resolve::split_qualified(name)
                .is_some_and(|(package, _)| scope.failed_namespaces.contains(package));
        if unloaded && let Some(capture) = self.opacity_capture() {
            capture.pending.insert(key(span), None);
        }
    }

    /// S3 dispatch of `generic` found no method for the unknown class of
    /// the first actual, at a call whose head selected the stub named
    /// `callee`. Claimed only when that stub is the core entry the S3
    /// generic list describes (`pkgz::print` with its own `print` stub is
    /// not proven to dispatch), and dispatch surely inspects the first
    /// actual: it is positional, and no tag can match the dispatch formal
    /// exactly or partially (`print(d, x = 1L)` dispatches on `x`). When
    /// the generic's formals are unknown, any tag may.
    pub(crate) fn note_s3_unknown_class(
        &mut self,
        span: Span,
        callee: &str,
        generic: &str,
        args: &[Arg],
    ) {
        if self.opacity.is_none() {
            return;
        }
        let core_generic = match (
            self.resolve_typeshed_sig_ref(callee),
            self.typeshed.functions.get(generic),
        ) {
            (Some(selected), Some(core)) => std::ptr::eq(selected, core),
            _ => false,
        };
        if core_generic && self.first_actual_dispatches(generic, args) {
            self.note_opaque_call(span, OpacityReason::S3UnknownClass, generic);
        }
    }

    fn first_actual_dispatches(&self, generic: &str, args: &[Arg]) -> bool {
        if args.first().is_none_or(|argument| argument.name.is_some()) {
            return false;
        }
        let formal = self
            .typeshed
            .functions
            .get(generic)
            .and_then(|signature| signature.params.first())
            .map(|formal| formal.name.as_str());
        args.iter()
            .filter_map(|argument| argument.name.as_deref())
            .all(|tag| {
                formal.is_some_and(|formal| {
                    formal == "..." || !formal.starts_with(semantic_argument_name(tag))
                })
            })
    }

    /// No local binding, project function, or stub selects the callee of
    /// the call at `span`. A bare `NAMESPACE` import names its package.
    /// Nothing is attributed when the name may still be bound elsewhere:
    /// lexically, through a data mask or a search path a loader such as
    /// `source()` opened, or by another project file, all of which shadow
    /// an import; nor when an external binding other than an import may
    /// supply it.
    pub(crate) fn note_missing_stub(
        &mut self,
        span: Span,
        semantic_name: &str,
        lookup_name: &str,
        scope: &Scope,
    ) {
        if self.opacity.is_none() {
            return;
        }
        if semantic_name.contains("::") {
            self.note_opaque_call(span, OpacityReason::NoStub, semantic_name);
            return;
        }
        // As for an unresolved identifier (`infer_identifier`): a quoted or
        // operator spelling names nothing a stub could cover, and a
        // `loadModule(module, TRUE)` binds names ry cannot list.
        if lookup_name.starts_with('`')
            || lookup_name.contains('%')
            || crate::infer::is_operator_symbol(lookup_name)
            || self
                .known_vars
                .contains(ry_core::SERIALIZED_BINDINGS_UNENUMERABLE)
        {
            return;
        }
        // An earlier call in this frame with an unknown or opaque write
        // effect, such as `assign(name, f)`, may have bound the name.
        let may_be_bound = scope.uncertainty.dynamic_bindings
            || scope.has_open_search_path()
            || scope.data_mask_unknown
            || scope.get(lookup_name).is_some()
            || scope.has_possible_outward_function(lookup_name)
            || self.fn_table.functions.binds(lookup_name)
            || self.fn_table.known_vars.contains(lookup_name)
            || self.known_vars.contains(lookup_name);
        if may_be_bound {
            return;
        }
        // External bindings include the imports themselves.
        if let Some(package) = self.imported_from.get(lookup_name) {
            let callee = format!("{package}::{lookup_name}");
            self.note_opaque_call(span, OpacityReason::ImportWithoutStub, &callee);
        } else if !self.external_bindings.contains(lookup_name) {
            self.note_opaque_call(span, OpacityReason::NoStub, semantic_name);
        }
    }
}
