//! Local type inference + diagnostics.
//!
//! v1 scope: single-file, inference-only, NSE-opaque. We walk statements
//! top-down, maintaining a per-scope binding table `name -> RType`.
//!
//! v2 additions: interprocedural function-return inference via a
//! module-level FnTable and a fixpoint loop. The first pass collects
//! function definitions; subsequent passes refine each function's inferred
//! return type until stable (or the depth cap is hit).

// Not vestigial: collapsible-if sites remain in infer/,
// higher_order.rs, and collect.rs.
#![allow(clippy::collapsible_if)]

mod box_imports;
mod collect;
mod declaration_check;
mod definitions;
pub mod diagnostics;
pub mod fixes;
mod fixpoint;
mod fn_table;
pub mod format;
pub mod frontend;
mod hash;
mod higher_order;
mod infer;
mod literal_values;
mod nse;
mod opacity;
pub use opacity::{CallOpacity, FileOpacity, FunctionOpacity, OpacityReason, OpacitySummary};
pub mod post_process;
pub mod project;
mod reference_facts;
mod resolve;
mod s7;
mod scope;
mod scope_journal;
pub use reference_facts::{
    DefinitionId, ReferenceBlocker, ReferenceDefinition, ReferenceDefinitionKind, ReferenceFacts,
    ReferenceRecord, ReferenceResolution,
};
pub mod rules;
mod scoped_policy;
pub use scoped_policy::ScopedRulePolicy;
pub mod script_entrypoint;
pub use script_entrypoint::{
    ScriptEntrypointOptions, ScriptEntrypointReport, SourceBudgets, SourceEvent,
    SourceFallbackReason,
};
pub mod semantic_lists;
mod subassign;
pub mod symbols;
pub use symbols::{
    FileSymbolFacts, SymbolDefinition, SymbolId, SymbolKind, SymbolLocation, SymbolReference,
};
mod use_facts;
pub use use_facts::{
    CallFact, CalleeOrigin, ReadFact, S3Dispatch, S3Method, TypeOrigin, UseFact, UseFacts,
};
pub mod typehint;
mod value_origin;

pub use declaration_check::append_diagnostics as append_declaration_diagnostics;
pub use declaration_check::{DeclarationFinding, DeclarationFindingKind};
pub(crate) use fn_table::*;
pub use hash::*;
pub use project::Project;
pub use scope::*;
use subassign::*;
// Re-export the diagnostic data types and suppression helpers at the
// crate root for back-compat (callers and tests reference
// `ry_checker::{Severity, Diagnostic, ...}` directly).
pub use diagnostics::{
    Confidence, Diagnostic, MAX_RELATED, Related, Severity, SeverityFilter, Suppression,
    SuppressionKind, SuppressionOrigin, apply_filter_to_diagnostics,
    filter_suppressed_with_comments, has_file_suppression_from_comments, is_suppressed,
    parse_suppressions_from_comments,
};
pub use fixes::{Applicability, Edit, Fix};
pub use post_process::PostProcess;

// These builders live here, not in ry-config, because ry-checker depends
// on ry-config and the reverse direction would be a cycle.

/// Build a [`SeverityFilter`] from the `error`, `warn`, and `ignore`
/// rule lists in a config.
pub fn build_filter(error: &[String], warn: &[String], ignore: &[String]) -> SeverityFilter {
    let mut f = SeverityFilter::default();
    for e in error {
        f.add_error(e);
    }
    for w in warn {
        f.add_warn(w);
    }
    for i in ignore {
        f.add_ignore(i);
    }
    f
}

/// Convenience: build a [`SeverityFilter`] directly from a config's
/// `error`, `warn`, `ignore`, `profile`, `select`, `extend_select`, and
/// `preview` fields.
pub fn filter_from_config(cfg: &ry_config::Config) -> SeverityFilter {
    let mut filter = build_filter(&cfg.error, &cfg.warn, &cfg.ignore);
    if let Some(profile) = cfg.profile {
        filter.set_profile(profile);
    }
    if cfg.preview {
        filter.enable_preview();
    }
    if let Some(select) = &cfg.select {
        filter.begin_selection();
        for rule in select {
            filter.add_select(rule);
        }
    }
    for rule in &cfg.extend_select {
        filter.add_extend_select(rule);
    }
    filter
}

use crate::definitions::{Callee, Definitions, FunctionId};
use crate::infer::semantic_argument_name;
use ry_core::Span;
use ry_core::ast::*;
use ry_core::types::{ClassVector, ColumnSchema, FunctionSignature, Length, Mode, RType};
use ry_typeshed::{
    AssertionProvenanceKind, AssertionSpec, AtomicMode, CallbackArg, ConditionalScopeEffect,
    DefaultCurrentScope, EvalMode, FunctionSig, HigherOrderResultKind, HigherOrderSpec,
    InjectionMode, JsonLength, JsonMode, JsonRType, ParamSpec, ReturnLengthSpec, ReturnModeSpec,
    ReturnSlot, ReturnSpec, SchemaEffect, ScopeEffect, Typeshed, is_known_package, known_packages,
    package_has_injects, package_has_s3_methods, package_has_schema_semantics, package_stub,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

fn string_literals(expr: &Expr) -> Vec<String> {
    match expr {
        Expr::String(value, _) => vec![value.clone()],
        Expr::Call { func, args, .. } if is_c_call_head(func) => args
            .iter()
            .flat_map(|arg| string_literals(&arg.value))
            .collect(),
        _ => Vec::new(),
    }
}

fn ident_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident { name, .. } => Some(name),
        _ => None,
    }
}

/// `c` or a namespace-qualified `base::c` in call position.
fn is_c_call_head(func: &Expr) -> bool {
    ident_name(func).is_some_and(|name| crate::semantic_lists::bare_name(name) == "c")
}

fn binding_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name),
        _ => None,
    }
}

fn is_na_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Na(_, _))
}

fn non_divisible_recycling(lhs: Length, rhs: Length) -> Option<(usize, usize)> {
    let known = |length| match length {
        Length::One => Some(1),
        Length::Known(n) => Some(n),
        Length::Zero | Length::Unknown | Length::Nonempty | Length::AtLeast(_) => None,
    };
    let (a, b) = (known(lhs)?, known(rhs)?);
    if a > 1 && b > 1 && a.max(b) % a.min(b) != 0 {
        Some((a, b))
    } else {
        None
    }
}

/// Base typeshed database handle for [`Checker`]: `None` queries the
/// compile-time-compiled embedded base tables directly with zero startup
/// materialization, while `Some(arc)` serves a custom/degraded/mutated base
/// [`Typeshed`].
#[derive(Clone, Default)]
pub(crate) struct BaseTypeshed(Option<Arc<Typeshed>>);

impl BaseTypeshed {
    #[inline]
    pub(crate) fn embedded() -> Self {
        Self(None)
    }

    #[inline]
    pub(crate) fn custom(typeshed: Arc<Typeshed>) -> Self {
        Self(Some(typeshed))
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_embedded(&self) -> bool {
        self.0.is_none()
    }

    #[inline]
    pub(crate) fn custom_ref(&self) -> Option<&Typeshed> {
        self.0.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn make_mut(&mut self) -> &mut Typeshed {
        let arc = self
            .0
            .get_or_insert_with(|| Arc::new(ry_typeshed::load_base().expect("typeshed must load")));
        Arc::make_mut(arc)
    }

    #[inline]
    pub(crate) fn standard_symbol_flags(&self, name: &str) -> ry_typeshed::StandardSymbolFlags {
        match &self.0 {
            None => ry_typeshed::embedded_base_standard_symbol_flags(name),
            Some(t) => t.standard_symbol_flags(name),
        }
    }

    #[inline]
    pub(crate) fn standard_package_has_export(&self, package: &str, symbol: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_standard_package_has_export(package, symbol),
            Some(t) => t.standard_package_has_export(package, symbol),
        }
    }

    #[inline]
    pub(crate) fn standard_package_has_namespace_member(
        &self,
        package: &str,
        symbol: &str,
    ) -> bool {
        match &self.0 {
            None => {
                ry_typeshed::embedded_base_standard_package_has_namespace_member(package, symbol)
            }
            Some(t) => t.standard_package_has_namespace_member(package, symbol),
        }
    }

    pub(crate) fn standard_package_exports(&self, package: &str) -> Vec<&str> {
        match &self.0 {
            None => ry_typeshed::embedded_base_standard_package_exports(package),
            Some(t) => t.standard_package_exports(package),
        }
    }

    #[inline]
    pub(crate) fn has_ambient(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_ambient(name),
            Some(t) => t.has_ambient(name),
        }
    }

    #[inline]
    pub(crate) fn has_ambient_function(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_ambient_function(name),
            Some(t) => t.has_ambient_function(name),
        }
    }

    #[inline]
    pub(crate) fn has_s3_generic(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_s3_generic(name),
            Some(t) => t.has_s3_generic(name),
        }
    }

    #[inline]
    pub(crate) fn has_s3_split_denylist(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_s3_split_denylist(name),
            Some(t) => t.globals.s3_split_denylist.iter().any(|d| d == name),
        }
    }

    #[inline]
    pub(crate) fn has_schema_semantics_fn(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_schema_semantics_fn(name),
            Some(t) => t.has_schema_semantics_fn(name),
        }
    }

    #[inline]
    pub(crate) fn has_function(&self, name: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_function(name),
            Some(t) => t.functions.contains_key(name),
        }
    }

    #[inline]
    pub(crate) fn function(&self, name: &str) -> Option<&FunctionSig> {
        match &self.0 {
            None => ry_typeshed::embedded_base_function(name),
            Some(t) => t.functions.get(name),
        }
    }

    #[inline]
    pub(crate) fn dataset(&self, name: &str) -> Option<&JsonRType> {
        match &self.0 {
            None => ry_typeshed::embedded_base_dataset(name),
            Some(t) => t.datasets.get(name),
        }
    }

    #[inline]
    pub(crate) fn has_s3_method(&self, generic: &str, class: &str) -> bool {
        match &self.0 {
            None => ry_typeshed::embedded_base_has_s3_method(generic, class),
            Some(t) => t
                .s3_methods
                .contains_key(&(generic.to_owned(), class.to_owned())),
        }
    }

    #[inline]
    pub(crate) fn s3_method(&self, generic: &str, class: &str) -> Option<crate::resolve::StubSig> {
        match &self.0 {
            None => ry_typeshed::embedded_base_s3_method(generic, class)
                .map(crate::resolve::StubSig::Static),
            Some(t) => t
                .s3_methods
                .get(&(generic.to_owned(), class.to_owned()))
                .map(|sig| crate::resolve::StubSig::Owned(Box::new(sig.clone()))),
        }
    }

    /// Returns `Some((generic, class))` if `name` matches the S3 method
    /// naming convention `<generic>.<class>` and `<generic>` is in the
    /// curated stub-data or group-member generic tables. Longest match wins
    /// (handles rare multi-segment cases).
    pub(crate) fn split_s3_method_name(&self, name: &str) -> Option<(String, String)> {
        if self.has_s3_split_denylist(name) {
            return None;
        }
        let mut best: Option<(String, String)> = None;
        let mut consider = |generic: &str| {
            if let Some(class) = name
                .strip_prefix(generic)
                .and_then(|rest| rest.strip_prefix('.'))
                && !class.is_empty()
                && best.as_ref().is_none_or(|(g, _)| g.len() < generic.len())
            {
                best = Some((generic.to_string(), class.to_string()));
            }
        };
        match &self.0 {
            None => {
                for &generic in ry_typeshed::embedded_base_s3_generics() {
                    consider(generic);
                }
            }
            Some(t) => {
                for generic in &t.globals.s3_generics {
                    consider(generic.as_str());
                }
            }
        }
        for &generic in semantic_lists::S3_MATH_GENERICS
            .iter()
            .chain(semantic_lists::S3_SUMMARY_GENERICS.iter())
        {
            consider(generic);
        }
        best
    }
}

/// Return the dispatch name of a generic whose last statement is
/// `UseMethod("<generic>")`. Statements before it, such as argument
/// validation, leave the method the caller's argument promises (#774).
fn usemethod_generic_name(body: &[Stmt]) -> Option<String> {
    let Some(Stmt::Expr(Expr::Call { func, args, .. })) = body.last() else {
        return None;
    };
    let Expr::Ident { name, .. } = func.as_ref() else {
        return None;
    };
    if name != "UseMethod" {
        return None;
    }
    match args.first().map(|argument| &argument.value) {
        Some(Expr::String(generic, _)) => Some(generic.clone()),
        _ => None,
    }
}

/// Split operator-specific S3 methods such as `+.widget`. These cannot use
/// the dotted-generic helper because the generic itself is punctuation.
fn split_s3_operator_method_name(name: &str) -> Option<(&'static str, String)> {
    use crate::semantic_lists::OPERATORS;
    OPERATORS.iter().find_map(|operator| {
        name.strip_prefix(operator)
            .and_then(|rest| rest.strip_prefix('.'))
            .filter(|class| !class.is_empty())
            .map(|class| (*operator, class.to_string()))
    })
}

/// Whether a file is plausibly sourced into a Shiny application server.
/// This is ry's one built-in ambient-environment extension; user-defined
/// profiles (named, path-glob-triggered) come from `ry.toml`
/// `[[environments]]` and are threaded through the CLI config instead.
fn is_shiny_app_fragment_path(path: &str) -> bool {
    use std::path::Path;

    let path = Path::new(path);
    if path.components().any(|component| {
        component.as_os_str().to_str().is_some_and(|name| {
            name.eq_ignore_ascii_case("shiny") || name.eq_ignore_ascii_case("shinyapp")
        })
    }) {
        return true;
    }

    path.parent().is_some_and(|parent| {
        parent.ancestors().any(|directory| {
            ["app.R", "server.R", "ui.R"]
                .iter()
                .any(|entry| directory.join(entry).is_file())
        })
    })
}

/// Built-in runtime names supplied to this file by path-based host detection.
/// Consumers of analysis snapshots can include this effective environment in
/// cache identities. Detection reads Shiny marker files but never executes R.
pub fn builtin_environment_bindings(path: &str) -> &'static [&'static str] {
    if is_shiny_app_fragment_path(path) {
        crate::semantic_lists::BUILTIN_ENVIRONMENT_BINDINGS
    } else {
        &[]
    }
}

/// Maximum refinement rounds before retaining the current inferred types.
pub(crate) const MAX_FIXPOINT_DEPTH: usize = 8;

/// Maximum nesting depth for closure inference. Deeper closures retain
/// function mode without an inferred signature.
pub(crate) const MAX_CLOSURE_DEPTH: usize = 3;

#[derive(Clone)]
pub(crate) struct EnclosingFormals {
    pub(crate) names: FxSet<String>,
    pub(crate) has_dots: bool,
    /// Every formal has no default or a literal one, so forcing a formal
    /// cannot run code that rebinds another name in this frame.
    pub(crate) literal_defaults_only: bool,
    /// A forced default may install one of these names in this frame at
    /// runtime; a same-named outward declaration is then not certain.
    pub(crate) possible_default_writes: collect::WriteSet,
    /// The function's own span, keying [`Checker::formal_reads`] for
    /// RY111's dead-formal gate.
    pub(crate) function_span: Span,
    /// Each defaulted formal's authored default type, inferred in
    /// the default scope at body entry. Independent evidence about
    /// the no-argument call path (like `authored_default` for
    /// declarations): the binding's own type must also cover
    /// supplied arguments, so it cannot carry this. Read by the
    /// `switch` selector check (#323); empty for injected
    /// literals, whose formals were never authored here.
    pub(crate) authored_defaults: FxMap<String, RType>,
    /// Names this frame's body may write (the `frame_writes`
    /// entry pushed with it, cloned at body entry so the two
    /// stacks cannot drift apart at injected-literal frames).
    /// The switch default check scopes its write guard to the
    /// frames from the read through the formal's owner.
    pub(crate) body_writes: collect::WriteSet,
    /// Names this frame may bind outside the body's statement flow: a
    /// forced default, an installer, or a frame-reflective call (#972).
    pub(crate) untracked_writes: collect::WriteSet,
    /// Whether a binding installer can reach this function's frame (#978).
    pub(crate) has_installer_write: bool,
    /// Whether this frame belongs to an inline higher-order callback that runs
    /// eagerly at its call site (e.g. `lapply(xs, function(x) ...)`). Lexical
    /// formal checks (`hasArg()`, formal shadowing) still inspect it, while
    /// execution-timing checks (load-time RY124, `runs_eagerly`, S7 ordering)
    /// look through it to the enclosing deferred frame.
    pub(crate) eager_callback: bool,
}

/// Which condition an assertion wrapper proves about its probe
/// argument (#344): an error it catches, or a warning it expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    Error,
    Warning,
}

impl ProbeKind {
    /// Whether this assertion catches errors from its probe, so even
    /// error-severity findings inside it are the asserted behavior.
    pub(crate) fn catches_errors(self) -> bool {
        self == ProbeKind::Error
    }

    /// Whether a finding of `severity` inside this probe demotes:
    /// an error-catching probe demotes everything; a
    /// warning-assertion probe demotes only non-error findings.
    pub(crate) fn demotes(self, severity: Severity) -> bool {
        self.catches_errors() || severity != Severity::Error
    }
}

/// Per-file search-path state swapped into `Project`'s pass-2 refiner when
/// inferring a function's return type in its definition file.
#[derive(Debug, Default, Clone)]
pub(crate) struct FileSearchPath {
    pub(crate) bare_loaded: Arc<HashSet<String>>,
    pub(crate) bare_selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    pub(crate) attach_order: Vec<String>,
    pub(crate) eager_attachments: HashSet<String>,
    pub(crate) namespace_imports: Option<BTreeMap<String, BTreeSet<String>>>,
    pub(crate) pre_attached: BTreeSet<String>,
    pub(crate) pre_attached_selections: BTreeMap<String, ry_workspace::AttachmentSelection>,
    pub(crate) imported_from: HashMap<String, String>,
}

/// Package attachments harvested from a single file during pass 1.
#[derive(Debug, Default)]
pub(crate) struct FileAttachments {
    pub(crate) all_attached: HashSet<String>,
    pub(crate) attachment_selections: HashMap<String, ry_workspace::AttachmentSelection>,
    pub(crate) attach_order: Vec<String>,
    pub(crate) eager_attachments: HashSet<String>,
}

pub struct Checker {
    journal_delta_cache: scope_journal::BranchChanges,
    /// See [`infer::HeldCast`].
    pub(crate) held_cast: Option<infer::HeldCast>,
    /// Depth inside a base `tryCatch` `expr` guarded by an `error`
    /// handler: failed-namespace accesses there are deliberate probes
    /// (RY123 stays silent), including guards installed inside `expr`.
    pub(crate) caught_namespace_probe_depth: usize,
    #[cfg(test)]
    journal_branches: bool,
    pub(crate) loop_frames: Vec<infer::loops::LoopExitFrame>,
    typeshed: BaseTypeshed,
    user_stubs: Arc<BTreeMap<String, Typeshed>>,
    user_stubs_have_network_call: bool,
    user_stubs_have_format_template: bool,
    box_modules: Arc<box_imports::BoxModules>,
    box_package_cache: HashMap<(PathBuf, String), Arc<box_imports::BoxInventory>>,
    /// Identities of the modules whose loading led to this check; empty
    /// for a file checked in its own right.
    box_loading: Vec<PathBuf>,
    /// This check imported a module that was still loading, directly or
    /// through a nested module.
    box_cycle: bool,
    pub(crate) diagnostics: Vec<Diagnostic>,
    /// Explicitly adopted structured records. Empty unless a caller opts in.
    pub(crate) declarations: Arc<declaration_check::DeclarationSet>,
    pub(crate) declaration_findings: Vec<DeclarationFinding>,
    pub(crate) path: String,
    /// Native path of the file currently being inferred or emitted. Keep
    /// diagnostics on `path`, but resolve relative box modules from this.
    pub(crate) native_path: Option<PathBuf>,
    /// Source text corresponding to `path`, set at every production check seam.
    /// Messages that quote source spelling slice this exact text by parser
    /// spans.
    pub(crate) source: String,
    escaped_operator_bindings: bool,
    escaped_slot_bindings: bool,
    /// Some external or imported name keeps an escaped (`\`) spelling.
    escaped_external_bindings: bool,
    // When true, `emit` is a no-op. Set during pass-2 (fixpoint) return-
    // type refinement and closure-signature building so the single
    // inference engine can be used for both the pure and the diagnostic
    // walk: pass 2 runs the identical `infer` with `discarding = true`,
    // pass 3 with `false`.
    discarding: bool,
    // When true, `emit` is a no-op while the walk itself is unchanged:
    // set while walking the arm a literal `if (TRUE)` / `if (FALSE)`
    // never takes (issue #703). Unlike `discarding`, it keeps reference
    // and scope capture, so navigation over dead code is unaffected.
    in_dead_arm: bool,
    // Active closure-signature recursion depth during `walk_body_returns` so
    // trailing `Stmt::FunctionDef` values build full signatures in-place.
    closure_signature_depth: usize,
    // Names mentioned by enclosing `if` narrowings, and the subset that
    // still carried `NULL` at the tail unseen call of the just-evaluated
    // statement/expression (#971, #1000). Empty outside guarded `if` arms.
    guarded_null_names: Vec<String>,
    tail_unseen_exit_nulls: Vec<String>,
    // Call-head spans whose bare callee was shadowed by a local binding at
    // call-head evaluation time, so divergence checks never treat them as
    // reaching an unshadowed `stop()` or diverging project helper (#1000).
    shadowed_diverging_call_heads: FxSet<Span>,
    // Spans of error-assertion probe arguments currently being inferred
    // (`expect_error(<probe>)`, `try(<probe>)`, ...; issue #344). A
    // diagnostic whose span lies inside one is demoted one confidence
    // tier at emit time, the same down-weight non-source paths receive
    // in post-processing. Demotion is once per diagnostic, however
    // many probes nest around its span. A warning-assertion probe
    // (`expect_warning`) demotes only non-error findings: it does not
    // catch errors, so a proven error inside it is a genuine defect.
    // Balanced by `infer_call`; empty between calls.
    assertion_probe_spans: Vec<(Span, ProbeKind)>,
    // User-defined functions collected in pass 1. Stored behind an `Arc`
    // so the multi-file `Project` can share the refined tables across
    // per-file pass-3 emitters without deep-cloning them.
    // Mutation goes through `Arc::make_mut` (a copy-on-write clone when
    // the refcount is >1); passes 1/2 own their tables uniquely, and pass
    // 3 only reads, so the COW clone never actually fires in practice.
    pub(crate) fn_table: Arc<FnTable>,
    /// Top-level bindings that may suppress RY010 for the file being
    /// emitted. Project checking installs either a package R/ pool or the
    /// current script's own bindings.
    known_vars: Arc<HashSet<String>>,
    /// `<<-` targets of a package's `R/` files, replacing
    /// `fn_table.superassigned` when the file being emitted is one of them.
    namespace_superassigned: Option<Arc<HashSet<String>>>,
    /// Package names whose `R/` namespace binds `return`, installed by
    /// `Project` so cross-namespace calls check the callee's own namespace
    /// rather than the caller's (#1007).
    return_masked_packages: Option<Arc<HashSet<String>>>,
    /// Whether the file currently being collected attaches `return` via a
    /// top-level `box::use(...)` call (#1007).
    file_box_masks_return: bool,
    // Inferred return types, refined by the fixpoint loop. Same Arc-shared
    // story as `fn_table`.
    pub(crate) return_slots: Arc<ReturnSlots>,
    // Slot reads during one refinement, including signature-only dependencies.
    refinement_reads: std::cell::RefCell<Option<Vec<usize>>>,
    // Return slots the running fixpoint has not computed yet (bottom).
    // Empty outside the fixpoint, so diagnostics never observe bottom.
    uncomputed_returns: FxSet<usize>,
    // Optional named dependencies for the next incremental project check.
    refinement_dependencies: Option<HashMap<String, HashSet<String>>>,
    // Statement blocks walked, so tests can bound the work per nesting
    // level (#893).
    #[cfg(test)]
    block_walks: usize,
    // Stack of function names currently being inferred (cycle detection).
    pub(crate) inferring: Vec<String>,
    // Closure-nesting depth of the literal whose body `walk_literal_returns`
    // is walking: 0 outside any signature walk. A literal met there is one
    // level deeper, so `MAX_CLOSURE_DEPTH` bounds nested signature and
    // callback-return inference (#893).
    closure_depth: usize,
    // Packages attached via `library(pkg)` / `require(pkg)`, plus any
    // declared in `ry.toml`'s `packages` key (threaded in via
    // `set_loaded`), each with the packages it attaches in turn. The dplyr
    // NSE verbs are gated on `dplyr` being present here,
    // so a bare `filter(df, ...)` only gets dplyr NSE treatment when
    // dplyr is in scope; otherwise it falls through to regular
    // resolution. Pass-3 emitters share the project-wide set by Arc; the
    // single-file library/require path uses copy-on-write mutation.
    pub(crate) loaded: Arc<HashSet<String>>,
    /// Project-wide export selections for packages in `loaded`. Absent entries
    /// mean `AttachmentSelection::All`.
    pub(crate) loaded_selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    /// Packages that may supply ordinary bare names in this file.  This is
    /// deliberately narrower than `loaded`: Project keeps the latter as a
    /// union for dplyr NSE gating, while R's search path is file-local.
    pub(crate) bare_loaded: Arc<HashSet<String>>,
    /// Precomputed search-path order for `bare_loaded` (most recently attached
    /// first, then remaining known/user-stub packages in fixed order), so hot
    /// stub lookups iterate only the attached packages instead of scanning all
    /// embedded packages with SipHash.
    pub(crate) bare_search_path: Vec<String>,
    /// Precomputed search-path order for `loaded` (schema lookup).
    pub(crate) loaded_search_path: Vec<String>,
    /// Whether any package in `loaded_search_path` may declare schema semantics
    /// (`schema_effect`, `data_mask`, or `tidy_select`).
    pub(crate) loaded_has_schema_semantics_package: bool,
    /// Whether any package in `bare_loaded` may declare `format_template`.
    pub(crate) bare_has_format_template_package: bool,
    /// Monotonic counter incremented whenever search path, imports, stubs, or
    /// selections change, used to validate `fn_diverges_cache`.
    pub(crate) search_path_epoch: u64,
    /// Per-package export selections on this file's search path. Absent
    /// entries mean `AttachmentSelection::All`.
    pub(crate) bare_selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    /// This file's `library()` / `require()` attachments in source order,
    /// oldest first. A later attachment masks an earlier one on R's search
    /// path; see [`Self::search_path`].
    pub(crate) attach_order: Vec<String>,
    /// The `attach_order` packages with a `library()` call outside every
    /// function body, whose position on the search path ry can see. Only
    /// these mask base in a script; see [`Self::open_stubs`].
    pub(crate) eager_attachments: HashSet<String>,
    /// Packages whose `library()` / `require()` call has definitely executed
    /// along the current control-flow path, mapped to the selection that took
    /// effect. Repeat calls for an already-executed package are no-ops in R.
    pub(crate) executed_attachments: HashMap<String, ry_workspace::AttachmentSelection>,
    /// Specific binding names introduced by dynamic-package `include.only`
    /// calls (`library(pkg_var, character.only = TRUE, include.only = "foo")`)
    /// without opening the entire search path.
    pub(crate) selective_attached_bindings: FxSet<String>,
    /// Per-file search-path state used by `Project`'s pass-2 refiner when
    /// switching files inside [`Self::infer_definition_return`]. Empty on
    /// single-file checkers and pass-3 emitters.
    pub(crate) file_search_paths: Arc<HashMap<String, FileSearchPath>>,
    // Opaque names proven to exist by metadata for the current source file.
    // Kept separate from the project-wide FnTable so imports from one R
    // package cannot suppress RY010 in an unrelated package checked in the
    // same invocation.
    external_bindings: HashSet<String>,
    pub(crate) package_facts: ry_workspace::PackageFacts,
    /// The package whose `R/` code is being walked: the emitted file's, or
    /// during refinement the definition's. Its bare calls select only that
    /// package's definitions; tests and scripts (`None`) select from the
    /// whole project.
    namespace: Option<String>,
    imported_from: HashMap<String, String>,
    external_s3_methods: HashSet<(String, String)>,
    external_s3_method_functions: HashMap<(String, String), String>,
    /// Method screens derived from the collected and imported tables. They
    /// cannot change during inference; collection and the setters reset it.
    method_screens: std::sync::OnceLock<infer::binop::MethodScreens>,
    load_bindings: HashMap<usize, HashSet<String>>,
    // Names assigned anywhere in enclosing function bodies. They are added
    // only when checking a nested closure, matching R's deferred lexical
    // capture without making a direct read-before-assignment valid. The
    // current body's set also models expressions deferred by `on.exit()`.
    deferred_captures: Vec<HashSet<String>>,
    // Per enclosing body (the file, then each function body): the `<<-`
    // targets its code may write, collected before the body is walked
    // (issue #706). A closure body runs when called, possibly after a
    // writer defined later in the source, so it starts with the innermost
    // set unknown-typed.
    superassigned_captures: Vec<HashSet<String>>,
    // Lexical function context used by call-site rules such as RY096.
    // A stack is required because nested functions replace, rather than
    // inherit, the set of formals relevant to `hasArg()`.
    /// Count of active return-walk / callback frames whose own evaluation
    /// environment is tainted by a binding installer (used by `r6_instance`
    /// where `enclosing_formals` is intentionally not pushed).
    installer_tainted_frames: usize,
    enclosing_formals: Vec<EnclosingFormals>,
    // Per enclosing function frame, from before its defaults run: names its
    // own code (body or defaults) may bind at any time.
    frame_writes: Vec<collect::WriteSet>,
    // Values already inferred before a pipe is desugared into a call. This
    // cache is populated only for the duration of that rewritten call, so it
    // never crosses a scope-changing inference boundary.
    pipe_argument_types: HashMap<Span, RType>,
    /// Whether the pipe chain rooted at a span starts at magrittr's `.`.
    /// The AST is immutable during a check, so this is safe to cache and
    /// keeps a long pipeline from re-walking its whole left spine at every
    /// stage (#842).
    leading_dot_chains: HashMap<Span, bool>,
    // True while inferring the LHS of a leading-dot magrittr chain
    // (`. %>% f`), so the recursive inner pipe walk treats the already
    // bound `.` as data instead of re-entering the lambda arm.
    in_leading_dot_chain: bool,
    /// Span of the expression currently being coerced to a scalar logical
    /// value by `if`, `&&`, or `||`. Call-site idiom checks use this exact
    /// span so a proven boolean operand is distinguished from a value nested
    /// inside another expression.
    boolean_context_span: Option<Span>,
    // When true, the pass-3 walk snapshots every completed lexical scope
    // into `scope_records`. Off by default so ordinary checks (and the
    // LSP) pay nothing; `dump-types` opts in. Recording is additionally
    // suppressed while `discarding`, which keeps the fixpoint and
    // signature-building walks (the same walker in discarding mode) from
    // double-capturing a body.
    capture_scopes: bool,
    capture_references: bool,
    // Opacity statistics (#809), recorded only when `Some`.
    opacity: Option<Box<opacity::OpacityCapture>>,
    reference_capture: Option<Box<reference_facts::ReferenceCapture>>,
    scope_records: Vec<ScopeRecord>,
    // One frame per function body walked while `capture_scopes` is set:
    // the body's execution frame and the joined states of the paths that
    // left it through `return()`. Only scope recording reads them, so
    // diagnostics cannot move.
    /// Per function body being recorded: the frame it runs in (lookup frame
    /// and data mask) and the join of its `return()` states.
    scope_exit_paths: Vec<(ExitFrame, Option<Box<Scope>>)>,
    // Assignment-site types for editor hints, captured only on request.
    assignment_types: Option<HashMap<Span, RType>>,
    // Per-use facts for editor hover, captured only on request.
    use_capture: Option<use_facts::UseCapture>,
    // Resolved symbol identity facts for cross-file navigation, captured only on request.
    symbol_capture: Option<Box<symbols::SymbolCapture>>,
    // Armed vacuous-all guards (RY110), installed by the pass-3 walk at
    // `if`/`stopifnot` guard sites and consumed at stub-declared call
    // arguments on the accepted path. Cleared per check run.
    vacuous_guards: Vec<infer::vacuous::VacuousGuard>,
    // Guard-helpers (RY110, issue #479): single-formal functions the
    // checked file defines whose body is (or returns) the recognized
    // vacuous-all chain. Indexed from the file's own statements once per
    // pass-3 run (file-local, so no cross-file spans); both clear per run.
    vacuous_helpers: FxMap<String, infer::vacuous::VacuousHelper>,
    // Elementwise-validation provenance (RY110, issue #479): locals
    // bound by a `map`-family call applying a guard-helper
    // (`valid <- map_lgl(args, is_numeric_or_na)`), consumed by the
    // `if`/`stopifnot` hooks when the result is reduced with `all()`.
    // Rebinding drops the entry, like a guard rebind. Cleared per run.
    vacuous_map_results: FxMap<String, infer::vacuous::VacuousMapProvenance>,
    // For every statement, the byte range of the statements following it
    // in its enclosing list: the accepted path of a rejecting guard
    // (`if (!(G)) stop(...)`, `stopifnot(G)`). Indexed once per check run
    // by `emit_diagnostics`.
    stmt_continuations: HashMap<Span, Span>,
    // Every function literal or definition's formal names with the
    // function's span: the binding-identity shadow set RY110's demand
    // check consults, so a demand on a closure parameter does not
    // consume an enclosing function's same-named guard.
    formal_shadows: Vec<(String, Span)>,
    // RY111's dead-formal gate, indexed once per pass-3 run by
    // `emit_diagnostics`: for every function the file defines, the set
    // of its own formals that its body reads anywhere (nested closure
    // bodies included). A call site hardcoding a constant for an
    // enclosing formal fires only when NO read exists -- a body that
    // branches on, forwards, or validates the formal demonstrates the
    // caller's value is handled, making per-site constants chosen
    // child semantics rather than the shadowing mistake (the corpus
    // idioms: dbplyr's sql_render methods forward `subquery` at their
    // own wrapper, stringr's detect guards `if (ignore_case)` before
    // its fixed `regex(...)`, tibble's set_tidy_names forwards
    // `quiet = quiet` at the user-facing call).
    formal_reads: FxMap<Span, FxSet<String>>,
    // Spans of function literals that are dynamic-construction
    // placeholders: `x <- function(...)` followed, before any rebind of
    // `x`, by `formals(x) <- ...` / `body(x) <- ...` in the same lexical
    // scope (issue #380), mapped to the strongest replacement in force.
    // Indexed once per pass-3 run by `emit_diagnostics`;
    // `enter_function_body` drops the placeholder-invalidated rules
    // (RY010; RY080 only under body<-) from such a literal's internals.
    // Literals whose closure later receives `environment(x) <-` (issue
    // #716) are walked without the defining frame's bindings.
    dynamic_closure_literals: infer::dynamic_closure::DynamicClosures,
    // RY124: `deferred_frame_depth` of the `.onLoad`/`.onAttach`
    // bodies currently being walked, so a call directly in a load hook
    // (or in an eager callback invoked by it) counts as load-time
    // execution while a deferred closure nested in the hook does not.
    load_hook_frames: Vec<usize>,
    // RY124: source ranges an `interactive()`/`getOption()`/`Sys.getenv()`
    // condition guards, indexed once per pass-3 run from the file's own
    // syntax (`infer::network::index_guarded_spans`).
    network_guarded_spans: Vec<Span>,
    // RY124: whether this file's top level is load-time execution,
    // computed once per pass-3 run (`infer::network::load_context_file`)
    // rather than re-derived from the path at every call.
    network_load_context_file: bool,
    // RY124: per-pass memo of wrapper-body scans, keyed by the wrapper
    // definition's span; cleared with `network_guarded_spans`.
    network_wrapper_cache: HashMap<Span, bool>,
    // RY124: depth inside lazily forced parameter defaults, where
    // evaluation at load cannot be assumed. (`delayedAssign` values
    // need no depth: `infer_local_delayed_assign_call` never walks
    // the value expression, so no diagnostic can fire inside one.)
    lazy_context_depth: usize,
    /// Active state while checking a script entrypoint in execution order.
    script_entrypoint: Option<script_entrypoint::ScriptEntrypointState>,
    /// Per-`Arc<FnTable>` memo for `project_fn_outward_rebind_mask`
    /// (`infer/call.rs`). Cleared on `fn_table` replacement in `run_passes`
    /// and validated by `Arc` pointer identity; entries depend only on
    /// `source_params`, `body`, and live-set membership, which are immutable
    /// after collection.
    fn_rebind_cache: FnRebindCache,
    /// Per-`(FnTable, search_path_epoch, namespace)` memo for return-blind
    /// project function divergence (`infer/divergence.rs`).
    fn_diverges_cache: std::cell::RefCell<FnDivergesCache>,
    /// Current recursion depth across `walk_stmt`/`infer`/`infer_stmt_value`
    /// for depth-gated `stack::grow_depth`.
    walk_depth: usize,
    /// Spans of top-level `f <- function(...)` definitions whose lexical
    /// binding's `fn_sig` is provably unread during the current pass-3 walk.
    dead_fn_sig_spans: FxSet<Span>,
}

#[derive(Default)]
struct FnDivergesCache {
    fn_table_ptr: usize,
    search_path_epoch: u64,
    namespace: Option<String>,
    /// True when eager top-level attachments exist and the current check runs
    /// eagerly (before those attachments mask `base`).
    eager_attachments_pending: bool,
    /// Functions whose reachable call subgraph has no cycle; safe to reuse
    /// regardless of the caller's `visited` set.
    acyclic: FxMap<usize, bool>,
    /// Functions checked from an empty `visited` set (including cyclic
    /// subgraphs); safe to reuse whenever `visited.is_empty()`.
    root: FxMap<usize, bool>,
}

impl FnDivergesCache {
    fn clear(&mut self) {
        self.fn_table_ptr = 0;
        self.acyclic.clear();
        self.root.clear();
    }

    fn sync(
        &mut self,
        fn_table_ptr: usize,
        search_path_epoch: u64,
        namespace: Option<&str>,
        eager_attachments_pending: bool,
    ) {
        if self.fn_table_ptr != fn_table_ptr
            || self.search_path_epoch != search_path_epoch
            || self.namespace.as_deref() != namespace
            || self.eager_attachments_pending != eager_attachments_pending
        {
            self.fn_table_ptr = fn_table_ptr;
            self.search_path_epoch = search_path_epoch;
            self.namespace = namespace.map(str::to_owned);
            self.eager_attachments_pending = eager_attachments_pending;
            self.acyclic.clear();
            self.root.clear();
        }
    }
}

#[derive(Clone)]
struct DirectRebind {
    mask: u8,
    callees: Vec<String>,
}

#[derive(Default)]
struct FnRebindCache {
    fn_table_ptr: usize,
    direct: FxMap<String, DirectRebind>,
    transitive: FxMap<String, u8>,
}

impl FnRebindCache {
    fn clear(&mut self) {
        self.fn_table_ptr = 0;
        self.direct.clear();
        self.transitive.clear();
    }

    fn sync_table(&mut self, table_ptr: usize) {
        if self.fn_table_ptr != table_ptr {
            self.clear();
            self.fn_table_ptr = table_ptr;
        }
    }
}

impl Checker {
    pub fn new(path: &str) -> Self {
        Self::with_shared_tables(
            path,
            Arc::new(FnTable::default()),
            Arc::new(ReturnSlots::default()),
        )
    }

    pub fn check(&mut self, file: &SourceFile) -> &[Diagnostic] {
        // Passes 1-2 (collect + fixpoint) reset every derived table first,
        // so a second `check` on the same instance starts fresh rather
        // than accumulating the previous run's functions, known-vars, and
        // diagnostics.
        self.run_passes(file);

        // Pass 3: final walk, emitting all diagnostics. Function calls
        // now resolve against the refined FnTable.
        self.emit_diagnostics(file);
        &self.diagnostics
    }

    // Check a file and return both diagnostics and the final top-level
    // scope. This snapshot describes scope exit, not individual assignments.
    pub fn check_with_scope(&mut self, file: &SourceFile) -> (Vec<Diagnostic>, Scope) {
        self.run_passes(file);
        // Emit parse errors after the collection/refinement passes (both
        // run with emission suppressed), so RY000s lead the diagnostic
        // vector rather than being wiped or buried by it.
        let scope = self.emit_diagnostics_with_scope(file);
        (std::mem::take(&mut self.diagnostics), scope)
    }

    /// The shared prologue of [`check`](Self::check) and
    /// [`check_with_scope`](Self::check_with_scope): set the source seams,
    /// clear the previous run's diagnostics and derived tables, run pass 1
    /// (collection) and pass 2 (the return-type fixpoint), and refresh
    /// `known_vars` from the refined table. Emits nothing: collection is
    /// silent by design and the fixpoint forces discarding mode.
    fn run_passes(&mut self, file: &SourceFile) {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source.clone_from(&file.source);
        // A file checked in its own right rereads its modules; a nested
        // module shares its importer's run.
        if self.box_loading.is_empty() {
            self.box_modules.forget_inventories();
        }
        self.box_package_cache.clear();
        self.reset_attachments(&file.stmts);
        self.diagnostics.clear();
        // Spans are per-file, so a cached pipe-chain verdict from a
        // previous file must not answer for this one.
        self.leading_dot_chains.clear();
        self.fn_table = Arc::new(FnTable::default());
        self.clear_fn_table_caches();
        self.return_slots = Arc::new(ReturnSlots::default());
        self.vacuous_guards.clear();
        self.vacuous_helpers.clear();
        self.vacuous_map_results.clear();
        self.stmt_continuations.clear();
        self.formal_shadows.clear();

        // Pass 1: collect function definitions into the FnTable. We don't
        // emit diagnostics yet - the body's `return` types depend on the
        // table being fully populated.
        self.collect_fns(&file.stmts);

        // Pass 2 (fixpoint): refine each function's inferred return type
        // until the table stabilizes or we hit MAX_FIXPOINT_DEPTH.
        self.run_fixpoint();
        // The fixpoint walks functions from other files, so its last body's
        // span-keyed pipe-chain verdicts must not answer for this file's
        // top level in pass 3.
        self.leading_dot_chains.clear();
        self.known_vars = Arc::new(self.fn_table.known_vars.clone());
    }

    // Construct a checker that uses pre-populated function tables.
    // Used by `Project` for passes 1 and 2, where a single throwaway
    // checker owns the (mutable) tables and hands them back via
    // [`into_tables`]. The fresh checker starts with an empty
    // diagnostics vec and an empty `inferring` stack.
    //
    // [`into_tables`]: Checker::into_tables
    pub(crate) fn with_tables(path: &str, fn_table: FnTable, return_slots: ReturnSlots) -> Self {
        Self::with_shared_tables(path, Arc::new(fn_table), Arc::new(return_slots))
    }

    // Construct a checker that SHARES the given tables by `Arc` handle
    // (no deep clone). Used by `Project` pass 3, which is read-only on
    // the tables (every mutation site lives in passes 1/2). This is the
    // Sharing optimization: per-file diagnostic emission clones
    // only the refcounted handle, not the tables themselves.
    pub(crate) fn with_shared_tables(
        path: &str,
        fn_table: Arc<FnTable>,
        return_slots: Arc<ReturnSlots>,
    ) -> Self {
        Self {
            typeshed: BaseTypeshed::embedded(),
            user_stubs: Arc::new(BTreeMap::new()),
            user_stubs_have_network_call: false,
            user_stubs_have_format_template: false,
            box_modules: Arc::default(),
            box_package_cache: HashMap::new(),
            box_loading: Vec::new(),
            box_cycle: false,
            diagnostics: Vec::new(),
            declarations: Arc::new(declaration_check::DeclarationSet::default()),
            declaration_findings: Vec::new(),
            path: path.to_string(),
            native_path: None,
            source: String::new(),
            escaped_operator_bindings: false,
            escaped_slot_bindings: false,
            escaped_external_bindings: false,
            discarding: false,
            in_dead_arm: false,
            closure_signature_depth: 0,
            guarded_null_names: Vec::new(),
            tail_unseen_exit_nulls: Vec::new(),
            fn_rebind_cache: FnRebindCache::default(),
            fn_diverges_cache: std::cell::RefCell::new(FnDivergesCache::default()),
            walk_depth: 0,
            dead_fn_sig_spans: FxSet::default(),
            script_entrypoint: None,
            shadowed_diverging_call_heads: FxSet::default(),
            assertion_probe_spans: Vec::new(),
            fn_table,
            known_vars: Arc::new(HashSet::new()),
            namespace_superassigned: None,
            return_masked_packages: None,
            file_box_masks_return: false,
            return_slots,
            refinement_reads: std::cell::RefCell::new(None),
            uncomputed_returns: FxSet::default(),
            refinement_dependencies: None,
            #[cfg(test)]
            block_walks: 0,
            inferring: Vec::new(),
            closure_depth: 0,
            loaded: Arc::new(HashSet::new()),
            loaded_selections: Arc::new(HashMap::new()),
            bare_loaded: Arc::new(HashSet::new()),
            bare_search_path: Vec::new(),
            loaded_search_path: Vec::new(),
            loaded_has_schema_semantics_package: false,
            bare_has_format_template_package: false,
            search_path_epoch: 0,
            bare_selections: Arc::new(HashMap::new()),
            attach_order: Vec::new(),
            eager_attachments: HashSet::new(),
            executed_attachments: HashMap::new(),
            selective_attached_bindings: FxSet::default(),
            file_search_paths: Arc::new(HashMap::new()),
            external_bindings: HashSet::new(),
            package_facts: Default::default(),
            namespace: None,
            imported_from: HashMap::new(),
            external_s3_methods: HashSet::new(),
            external_s3_method_functions: HashMap::new(),
            method_screens: std::sync::OnceLock::new(),
            load_bindings: HashMap::new(),
            deferred_captures: Vec::new(),
            superassigned_captures: Vec::new(),
            installer_tainted_frames: 0,
            enclosing_formals: Vec::new(),
            frame_writes: Vec::new(),
            loop_frames: Vec::new(),
            journal_delta_cache: scope_journal::BranchChanges::default(),
            held_cast: None,
            caught_namespace_probe_depth: 0,
            #[cfg(test)]
            journal_branches: true,
            pipe_argument_types: HashMap::new(),
            leading_dot_chains: HashMap::new(),
            in_leading_dot_chain: false,
            boolean_context_span: None,
            capture_scopes: false,
            capture_references: false,
            opacity: None,
            reference_capture: None,
            scope_records: Vec::new(),
            scope_exit_paths: Vec::new(),
            assignment_types: None,
            use_capture: None,
            symbol_capture: None,
            vacuous_guards: Vec::new(),
            vacuous_helpers: FxMap::default(),
            vacuous_map_results: FxMap::default(),
            stmt_continuations: HashMap::new(),
            formal_shadows: Vec::new(),
            formal_reads: FxMap::default(),
            dynamic_closure_literals: Default::default(),
            load_hook_frames: Vec::new(),
            network_guarded_spans: Vec::new(),
            network_load_context_file: false,
            network_wrapper_cache: HashMap::new(),
            lazy_context_depth: 0,
        }
    }

    // Take ownership of this checker's tables. Used by `Project` to
    // move a populated `FnTable`/`ReturnSlots` out of a throwaway
    // checker and into a shared `Project`.
    pub(crate) fn into_tables(self) -> (FnTable, ReturnSlots) {
        // `Arc::unwrap_or_clone` avoids a deep clone when the checker is
        // the sole owner (always true for the pass-1/2 throwaway checkers
        // `Project` uses); falls back to a clone if shared.
        (
            Arc::unwrap_or_clone(self.fn_table),
            Arc::unwrap_or_clone(self.return_slots),
        )
    }

    // Pass 1: collect this file's function definitions into the shared
    // `FnTable` and harvest its `library()`/`require()` attachments in
    // the same walk — one collection pass instead of a fn-collection
    // walk plus a discarding inference walk (issue #178). Does NOT emit
    // diagnostics; returns all attached packages for `Project::check` to
    // union across files, plus the file's search-path order and eager
    // attachments for pass-2 return inference.
    pub(crate) fn collect_file_fns(&mut self, file: &SourceFile) -> FileAttachments {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source = file.source.clone();
        self.collect_fns(&file.stmts);
        let (every, eager, selections) = self.collect_raw_attachments(&file.stmts);
        // `eager` is walked with `fn_bodies: false` and the same callback as
        // `every` (`Walk::ALL`), so `every` already contains every eager entry.
        let all_attached = every.iter().cloned().collect();
        let (attach_order, eager_attachments) = self.order_attached_packages(every, eager);
        FileAttachments {
            all_attached,
            attachment_selections: selections,
            attach_order,
            eager_attachments,
        }
    }

    /// Read this file's attachments before inferring it; none has run yet.
    fn reset_attachments(&mut self, stmts: &[Stmt]) {
        let (every, eager, mut selections) = self.collect_raw_attachments(stmts);
        let (order, eager_set) = self.order_attached_packages(every, eager);
        for (package, selection) in &self.package_facts.pre_attached_selections {
            selections
                .entry(package.clone())
                .or_insert_with(|| selection.clone());
        }
        // Preserve any inherited selections (e.g. direct `Project` fallback to
        // `loaded_selections` when `bare_loaded` was not explicitly installed)
        // for packages this file did not itself attach.
        for (package, selection) in self.bare_selections.as_ref() {
            selections
                .entry(package.clone())
                .or_insert_with(|| selection.clone());
        }
        self.attach_order = order;
        self.eager_attachments = eager_set;
        self.bare_selections = Arc::new(selections);
        self.executed_attachments.clear();
        self.selective_attached_bindings.clear();
        self.refresh_search_paths();
    }

    /// The file's in-file attachments in search-path source order (excluding
    /// packages already pre-attached before the file runs, since re-attaching
    /// them is a no-op in R), and the subset attached outside every function
    /// body.
    #[cfg(test)]
    fn harvest_attached_packages(&self, stmts: &[Stmt]) -> (Vec<String>, HashSet<String>) {
        let (every, eager, _) = self.collect_raw_attachments(stmts);
        self.order_attached_packages(every, eager)
    }

    fn collect_raw_attachments(
        &self,
        stmts: &[Stmt],
    ) -> (
        Vec<String>,
        Vec<String>,
        HashMap<String, ry_workspace::AttachmentSelection>,
    ) {
        use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
        use std::ops::ControlFlow;

        // Source order of the attachments that run as the file is sourced
        // decides the search path. A package attached only inside a function
        // body has no known position, so it ranks oldest (lowest priority
        // among this file's attachments) instead of taking a position from
        // where its function happens to be defined.
        // Walk the AST once using `fn_depth == 0` to separate eager top-level
        // attachments from nested ones, and skip `stmts_attached_packages`
        // completely when the file contains no attachment calls at all.
        let mut eager = Vec::new();
        let mut every = Vec::new();
        let _ = walk_stmts(
            stmts,
            Walk::ALL,
            |node: AstNode<'_>, fn_depth: usize| -> ControlFlow<(), Descend> {
                if let AstNode::Expr(Expr::Call { func, args, .. }) = node
                    && let Some(call_name) = binding_name(func)
                    && let Some(parsed) = ry_workspace::parse_attach_call(call_name, args, |_| true)
                {
                    for (package, _) in parsed.attached_entries(&self.user_stubs) {
                        if !every.iter().any(|seen| seen == package) {
                            every.push(package.to_owned());
                        }
                        if fn_depth == 0 && !eager.iter().any(|seen| seen == package) {
                            eager.push(package.to_owned());
                        }
                    }
                }
                ControlFlow::Continue(Descend::Into)
            },
        );
        let selections: HashMap<String, ry_workspace::AttachmentSelection> = if every.is_empty() {
            HashMap::new()
        } else {
            let file_attached = ry_workspace::packages::stmts_attached_packages(
                stmts,
                &self.user_stubs,
                &self.package_facts.pre_attached,
            );
            file_attached.selections.into_iter().collect()
        };
        (every, eager, selections)
    }

    fn order_attached_packages(
        &self,
        mut every: Vec<String>,
        mut eager: Vec<String>,
    ) -> (Vec<String>, HashSet<String>) {
        // Keep top-level `library()` calls in `eager_attachments` so a
        // pre-attached package still masks `base` in scripts, while omitting
        // pre-attached packages from `attach_order` because a repeat
        // `library()` call in R does not promote an already-attached package
        // ahead of newer in-file attachments.
        let eager_set = eager.iter().cloned().collect();
        eager.retain(|package| !self.package_facts.pre_attached.contains(package));
        every.retain(|package| !eager.contains(package));
        every.extend(eager);
        every.retain(|package| !self.package_facts.pre_attached.contains(package));
        (every, eager_set)
    }

    /// Overlay previously-refined return types onto the current return slots.
    ///
    /// Called before [`run_fixpoint`](Self::run_fixpoint) to seed the fixpoint
    /// with the previous solution. Functions whose definition
    /// has not changed and whose callees' return types are unchanged will
    /// keep their seeded value, reducing the number of fixpoint iterations
    /// needed to re-stabilise.
    ///
    /// Only functions that exist in both the current table and the seed map
    /// are updated. Functions new to the table (or absent from the seed)
    /// keep their pass-1 collection value. Affected functions also start fresh:
    /// an old seed can otherwise sustain a newly introduced recursive cycle.
    pub(crate) fn seed_return_types(
        &mut self,
        seed: &HashMap<String, ry_core::RType>,
        scope: &HashSet<String>,
    ) {
        for (name, uf) in self.fn_table.functions.live() {
            if scope.contains(name) {
                continue;
            }
            if let Some(t) = seed.get(name) {
                Arc::make_mut(&mut self.return_slots).set(uf.return_slot, t.clone());
            }
        }
    }

    /// Compute the complete caller-visible signature summary for `function`
    /// against the current project tables without recording refinement reads.
    pub(crate) fn caller_visible_signature(&mut self, function: &UserFn) -> CallerVisibleSignature {
        let saved_reads = self.refinement_reads.get_mut().take();
        let saved_namespace =
            std::mem::replace(&mut self.namespace, function.source_package.clone());
        let outward_writes = function.outward_writes().clone();
        let default_local_writes = if function.source_params.iter().any(|p| p.default.is_some()) {
            crate::collect::default_local_writes(&function.source_params)
        } else {
            crate::collect::WriteSet::default()
        };
        let (outward_rebind_mask, outward_rebind_callees) =
            self.user_fn_outward_rebind_summary(function);
        let diverges_return_blind = self.user_fn_diverges_return_blind(function);
        let force_summary = self.user_fn_force_summary(function);
        self.namespace = saved_namespace;
        *self.refinement_reads.get_mut() = saved_reads;
        CallerVisibleSignature {
            parameters: function.params.clone(),
            contract: function.contract,
            local_return_masked: function.local_return_masked,
            outward_writes,
            default_local_writes,
            outward_rebind_mask,
            outward_rebind_callees,
            diverges_return_blind,
            force_summary,
        }
    }

    /// Restore propagated caller-visible metadata for functions outside the
    /// current fixpoint scope. Pass-1 caches contain definition-local flags;
    /// without this seed, an unrelated incremental edit would silently drop
    /// quoting/defusing propagated from another function.
    pub(crate) fn seed_caller_visible_signatures(
        &mut self,
        seed: &HashMap<String, CallerVisibleSignature>,
        scope: &HashSet<String>,
    ) {
        if seed.is_empty() {
            return;
        }
        let table = Arc::make_mut(&mut self.fn_table);
        for (name, signature) in seed {
            if scope.contains(name) {
                continue;
            }
            if let Some(function) = table.functions.live_mut(name) {
                function.seed_caller_visible_signature(signature);
            }
        }
    }

    /// Clear all `FnTable`-derived caches after an in-place or wholesale
    /// `fn_table` mutation (such as `record_fn`, `remove_script_live_def`, or
    /// table resets).
    pub(crate) fn clear_fn_table_caches(&mut self) {
        self.fn_rebind_cache.clear();
        self.fn_diverges_cache.borrow_mut().clear();
    }

    /// Whether `self.typeshed` still uses the compile-time embedded base
    /// database (enabling zero-clone `'static` `StubSig` borrows).
    #[cfg(test)]
    #[inline]
    pub(crate) fn typeshed_is_embedded_base(&self) -> bool {
        self.typeshed.is_embedded()
    }

    // Pass 3: emit diagnostics for this file using the refined tables.
    // Diagnostics are appended to `self.diagnostics`; clear that vec
    // first if you want only this file's diagnostics.
    pub(crate) fn emit_diagnostics(&mut self, file: &SourceFile) {
        let _ = self.emit_diagnostics_inner(file, false);
    }

    // Pass 3 returning the final top-level scope (used by `check_with_scope`).
    pub(crate) fn emit_diagnostics_with_scope(&mut self, file: &SourceFile) -> Scope {
        self.emit_diagnostics_inner(file, true)
    }

    fn index_dead_fn_sig_spans(&mut self, stmts: &[Stmt]) {
        use ry_core::walk::{AstNode, Descend, Walk, walk_expr, walk_stmts};
        use std::ops::ControlFlow;

        let has_top_level_fn = stmts.iter().any(|stmt| {
            matches!(
                stmt,
                Stmt::Assign {
                    target: Expr::Ident { .. },
                    value: Expr::Function { .. },
                    ..
                }
            )
        });
        if !has_top_level_fn {
            return;
        }
        let policy = Walk {
            dollar_args: false,
            ..Walk::ALL
        };
        let mut referenced: FxSet<&str> = FxSet::default();
        fn record_ident<'a>(name: &'a str, referenced: &mut FxSet<&'a str>) {
            referenced.insert(name);
            let sem = infer::semantic_argument_name(name);
            referenced.insert(sem);
            referenced.insert(semantic_lists::bare_name(sem));
        }
        fn visit_node<'a>(
            node: AstNode<'a>,
            policy: Walk,
            referenced: &mut FxSet<&'a str>,
        ) -> ControlFlow<(), Descend> {
            match node {
                AstNode::Stmt(Stmt::Assign {
                    target: Expr::Ident { .. },
                    value,
                    ..
                }) => {
                    let _ = walk_expr(value, policy, |child, _| {
                        visit_node(child, policy, referenced)
                    });
                    return ControlFlow::Continue(Descend::Skip);
                }
                AstNode::Expr(Expr::Function { params, .. })
                | AstNode::Stmt(Stmt::FunctionDef { params, .. }) => {
                    for formal in params {
                        if let Some(default) = &formal.default {
                            let _ = walk_expr(default, policy, |child, _| {
                                visit_node(child, policy, referenced)
                            });
                        }
                    }
                }
                AstNode::Expr(Expr::Ident { name, .. }) => {
                    record_ident(name.as_str(), referenced);
                }
                AstNode::Expr(Expr::Call { func, .. }) => {
                    if let Expr::String(name, _) = func.as_ref() {
                        record_ident(name.as_str(), referenced);
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        }
        let _ = walk_stmts(stmts, policy, |node, _| {
            visit_node(node, policy, &mut referenced)
        });
        for stmt in stmts {
            if let Stmt::Assign {
                target: Expr::Ident { name, .. },
                value: Expr::Function { span, .. },
                ..
            } = stmt
            {
                let sem = infer::semantic_argument_name(name);
                if !referenced.contains(name.as_str())
                    && !referenced.contains(sem)
                    && self.fn_table.functions.binds(sem)
                {
                    self.dead_fn_sig_spans.insert(*span);
                }
            }
        }
    }

    /// Shared pre-walk setup for `emit_diagnostics_inner` and
    /// `emit_script_entrypoint`: resets per-file state, rebuilds file indexes,
    /// emits encoding/parse errors, and constructs the top-level scope.
    pub(crate) fn begin_file_emit(
        &mut self,
        file: &SourceFile,
        network_load_context_file: bool,
    ) -> (bool, usize, Scope) {
        self.path = file.path.clone();
        self.native_path.clone_from(&file.native_path);
        self.source.clone_from(&file.source);
        self.declaration_findings.clear();
        self.reset_attachments(&file.stmts);
        if let Some(types) = &mut self.assignment_types {
            types.clear();
        }
        if let Some(capture) = &mut self.use_capture {
            capture.clear();
        }
        // Opacity statistics describe only the latest check (#809).
        self.reset_opacity_capture();
        self.rebuild_file_indexes(&file.stmts);
        // Push/pop-balanced per file today; reset anyway so an early
        // unwind can never leak load-time framing into the next file.
        self.load_hook_frames.clear();
        self.lazy_context_depth = 0;
        self.closure_depth = 0;
        self.network_load_context_file = network_load_context_file;

        // Encoding problems come first: an undecodable or BOM-prefixed
        // file is the most fundamental way input can be malformed, and
        // R's parser rejects it before any syntax consideration.
        let encoding_flagged = self.emit_encoding_diagnostics(file);
        self.emit_parse_errors(file);
        let misparsed =
            !file.parse_errors.is_empty() || file.syntax_violations.iter().any(|v| v.misparsed);
        let invalid_source = encoding_flagged || misparsed;
        if !invalid_source {
            self.declaration_findings
                .extend(self.declarations.reports_for(&file.path));
        }
        // A recovered tree is partly invented by parser repair: the
        // statements, calls, and identifiers the checker walks can be
        // artifacts that exist nowhere in the source. Semantic rules
        // fired over them are noise on top of the actionable signal --
        // the RY000 parse failure itself (issue #380: corpus files with
        // RY000 also reported RY010 `variable `` is not bound`). The
        // walk below still runs so captures (scopes, references,
        // assignment types) stay available to editor features on files
        // that are merely mid-edit; only its diagnostics are dropped.
        // A file flagged for non-UTF-8 source or a leading BOM is
        // suppressed the same way (#376, #474): its tree is a faithful
        // parse of a lossy Latin-1 transcoding (or of text R's parser
        // refuses at 1:1), and R rejects the whole file regardless. So is
        // an error-free tree that misreads a region R stops at (#841:
        // `fjkdsfa 2` as two expressions, a dangling `else` or a stray
        // `_` placeholder as a symbol).
        let semantic_start = self.diagnostics.len();
        let mut scope = self.top_level_scope();
        if self.capture_references {
            self.reference_capture = Some(Box::new(reference_facts::ReferenceCapture::new(file)));
            self.start_reference_scope(&mut scope, whole_file_span(&file.source));
        }
        (invalid_source, semantic_start, scope)
    }

    /// Shared post-walk teardown for `emit_diagnostics_inner` and
    /// `emit_script_entrypoint`: truncates semantic diagnostics on invalid
    /// sources or appends invalid-suppression diagnostics, and records the
    /// top-level scope snapshot when enabled.
    pub(crate) fn finish_file_emit(
        &mut self,
        file: &SourceFile,
        invalid_source: bool,
        semantic_start: usize,
        scope: &Scope,
    ) {
        if invalid_source {
            self.diagnostics.truncate(semantic_start);
            // Declarations are semantic claims too. A repaired AST cannot
            // establish their attachment or a call/return mismatch.
            self.declaration_findings.clear();
            // So are opacity statistics: calls in a repaired tree may not
            // exist in the source.
            self.reset_opacity_capture();
        } else {
            self.diagnostics
                .extend(diagnostics::invalid_suppression_diagnostics(
                    &file.comments,
                    &file.source,
                    &self.path,
                ));
        }
        // The top level is itself a lexical scope in R; record it after
        // the walk so the snapshot reflects every top-level assignment.
        if self.capture_scopes {
            let record = ScopeRecord {
                kind: ScopeRecordKind::Top,
                name: None,
                span: whole_file_span(&self.source),
                params: Vec::new(),
                scope: scope.clone(),
            };
            self.scope_records.push(record);
        }
    }

    fn emit_diagnostics_inner(&mut self, file: &SourceFile, keep_final_scope: bool) -> Scope {
        self.dead_fn_sig_spans.clear();
        if !keep_final_scope
            && !self.capture_scopes
            && self.assignment_types.is_none()
            && self.use_capture.is_none()
        {
            self.index_dead_fn_sig_spans(&file.stmts);
        }
        let network_load_context_file = infer::network::load_context_file(
            &file.path,
            self.package_facts.source_package.is_some(),
        );
        let (invalid_source, semantic_start, mut scope) =
            self.begin_file_emit(file, network_load_context_file);
        let superassigned = self
            .namespace_superassigned
            .as_deref()
            .unwrap_or(&self.fn_table.superassigned)
            .clone();
        self.superassigned_captures.push(superassigned);
        self.walk_block(&file.stmts, &mut scope, None);
        self.superassigned_captures.pop();
        self.finish_file_emit(file, invalid_source, semantic_start, &scope);
        scope
    }

    /// Opt this checker into snapshotting every completed lexical scope
    /// during the diagnostic walk. See [`ScopeRecord`].
    pub fn enable_scope_capture(&mut self) {
        self.capture_scopes = true;
    }

    /// Take the scopes recorded since the last call. Empty unless
    /// [`enable_scope_capture`](Self::enable_scope_capture) was called.
    pub fn take_scope_records(&mut self) -> Vec<ScopeRecord> {
        std::mem::take(&mut self.scope_records)
    }

    /// Capture inferred types at identifier assignments during the diagnostic
    /// walk. Types describe the assigned value, not the scope's final state.
    /// Coverage follows that walk; unknown types and unvisited code can be absent.
    pub fn enable_assignment_capture(&mut self) {
        self.assignment_types = Some(HashMap::new());
    }

    /// Take assignment types from the latest check, sorted by source position.
    /// Repeated observations of one source site are joined. This is inference
    /// evidence, not a guarantee about execution or symbol identity.
    pub fn take_assignment_types(&mut self) -> Vec<(Span, RType)> {
        let mut records: Vec<_> = self
            .assignment_types
            .as_mut()
            .map(|types| types.drain().collect())
            .unwrap_or_default();
        records.sort_by_key(|(span, _)| (span.start, span.end));
        records
    }

    /// Open a frame for the `return()` paths of the function body about to
    /// be walked in `body`. Pair with [`Self::end_exit_paths`].
    pub(crate) fn begin_exit_paths(&mut self, body: &Scope) {
        if self.capture_scopes {
            self.scope_exit_paths.push((ExitFrame::of(body), None));
        }
    }

    pub(crate) fn end_exit_paths(&mut self) -> Option<Box<Scope>> {
        if self.capture_scopes {
            self.scope_exit_paths.pop().and_then(|(_, paths)| paths)
        } else {
            None
        }
    }

    // Snapshot one completed function-body scope. Called at the end of
    // `walk_stmt`'s two function-definition arms; `discarding` guards the
    // fixpoint / signature-building re-walks of the same body. A call can
    // leave through `return()` as well as by falling through, so the
    // snapshot joins `returned` (those paths) into the final state.
    pub(crate) fn record_scope(
        &mut self,
        name: Option<&str>,
        span: Span,
        params: &[Param],
        scope: &Scope,
        returned: Option<Box<Scope>>,
    ) {
        if !self.capture_scopes || self.discarding {
            return;
        }
        let mut exit = Some(Box::new(scope.clone()));
        if let Some(returned) = returned {
            infer::loops::join_path(&mut exit, &returned);
        }
        let scope = *exit.expect("scope exit state");
        self.scope_records.push(ScopeRecord {
            kind: ScopeRecordKind::Function,
            name: name.map(str::to_string),
            span,
            params: params.iter().map(|p| (p.name.clone(), p.span)).collect(),
            scope,
        });
    }

    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Install explicit structured source records for the next check.
    /// Recognition alone is not adoption: only records whose evidence use is
    /// `AdoptedContract` can affect body assumptions or produce mismatches.
    /// Callers re-install records after annotation-only source edits.
    pub fn set_declaration_records(
        &mut self,
        records: Vec<ry_core::declarations::DeclarationRecord>,
    ) {
        self.declarations = Arc::new(declaration_check::DeclarationSet::new(records));
        self.declaration_findings.clear();
    }

    pub(crate) fn set_shared_declarations(
        &mut self,
        declarations: Arc<declaration_check::DeclarationSet>,
    ) {
        self.declarations = declarations;
    }

    /// Original records, including unadopted and unsupported entries, for
    /// the adapter/export layer. This does not imply successful checking.
    pub fn declaration_records(&self) -> &[ry_core::declarations::DeclarationRecord] {
        self.declarations.records()
    }

    /// Findings from the latest check, separate from existing R diagnostics.
    /// The first public provider adapter maps these to rule codes.
    pub fn declaration_findings(&self) -> &[DeclarationFinding] {
        &self.declaration_findings
    }

    pub fn take_declaration_findings(&mut self) -> Vec<DeclarationFinding> {
        std::mem::take(&mut self.declaration_findings)
    }

    /// Build the outermost scope for a checked file. Shiny app fragments are
    /// sourced inside a server function, where these names are supplied by
    /// Shiny rather than assigned in the fragment itself.
    fn top_level_scope(&self) -> Scope {
        let mut scope = Scope::default();
        if self
            .external_bindings
            .contains(ry_core::SERIALIZED_BINDINGS_UNENUMERABLE)
        {
            scope.mark_search_path_unknown();
        }
        if self
            .external_bindings
            .contains(ry_core::PARTIAL_STUB_BINDINGS_OPEN)
        {
            scope.mark_partial_stub_open();
        }
        for name in builtin_environment_bindings(&self.path) {
            scope.insert(*name, RType::unknown());
        }
        scope
    }

    // Seed the loaded-packages set. Called by `Project` (with the
    // union of `ry.toml` `packages` and every file's `library`/
    // `require` calls) before pass-3 emission, and
    // by the CLI for single-file `Checker` paths. The dplyr NSE verbs
    // consult this set to decide whether to apply dplyr semantics.
    pub fn set_loaded(&mut self, loaded: HashSet<String>) {
        self.bare_loaded = Arc::new(loaded.clone());
        self.loaded = Arc::new(loaded);
        self.refresh_search_paths();
    }

    pub(crate) fn set_shared_loaded(&mut self, loaded: Arc<HashSet<String>>) {
        self.loaded = loaded;
        self.refresh_loaded_search_path();
    }

    pub(crate) fn set_shared_loaded_selections(
        &mut self,
        selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    ) {
        self.loaded_selections = selections;
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    pub(crate) fn set_bare_loaded(&mut self, loaded: HashSet<String>) {
        self.bare_loaded = Arc::new(loaded);
        self.refresh_bare_search_path();
    }

    #[cfg(test)]
    pub(crate) fn set_attach_order(&mut self, order: Vec<String>) {
        self.attach_order = order;
        self.refresh_search_paths();
    }

    pub(crate) fn refresh_search_paths(&mut self) {
        self.refresh_bare_search_path();
        self.refresh_loaded_search_path();
    }

    pub(crate) fn refresh_bare_search_path(&mut self) {
        self.bare_search_path = self.compute_search_path(&self.bare_loaded);
        self.bare_has_format_template_package = self
            .bare_loaded
            .iter()
            .any(|pkg| ry_typeshed::package_has_format_template(pkg));
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    pub(crate) fn refresh_loaded_search_path(&mut self) {
        self.loaded_search_path = self.compute_search_path(&self.loaded);
        self.loaded_has_schema_semantics_package = self
            .loaded_search_path
            .iter()
            .any(|pkg| self.package_may_have_schema_semantics(pkg));
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    pub(crate) fn compute_search_path(&self, attached: &HashSet<String>) -> Vec<String> {
        if attached.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(attached.len());
        for package in self.attach_order.iter().rev() {
            if attached.contains(package) {
                out.push(package.clone());
            }
        }
        let in_file_len = out.len();
        let in_file =
            |package: &str, out: &[String]| out[..in_file_len].iter().any(|seen| seen == package);
        if attached.len() <= 16 {
            // Collect matching embedded packages and sort them in byte order,
            // matching `known_packages()`, then append non-known user stubs in
            // BTreeMap order without scanning all embedded packages.
            let mut known: Vec<&str> = Vec::new();
            let mut custom: Vec<&str> = Vec::new();
            for package in attached {
                let pkg = package.as_str();
                if in_file(pkg, &out) {
                    continue;
                }
                if is_known_package(pkg) {
                    known.push(pkg);
                } else if pkg != "base" && self.user_stubs.contains_key(pkg) {
                    custom.push(pkg);
                }
            }
            known.sort_unstable();
            custom.sort_unstable();
            out.extend(known.into_iter().map(str::to_owned));
            out.extend(custom.into_iter().map(str::to_owned));
        } else {
            for package in self.available_package_names() {
                if attached.contains(package) && !in_file(package, &out) {
                    out.push(package.to_owned());
                }
            }
        }
        out
    }

    pub(crate) fn set_bare_selections(
        &mut self,
        selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    ) {
        self.bare_selections = selections;
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    pub(crate) fn set_file_search_paths(&mut self, paths: Arc<HashMap<String, FileSearchPath>>) {
        self.file_search_paths = paths;
    }

    pub(crate) fn set_shared_known_vars(&mut self, known_vars: Arc<HashSet<String>>) {
        self.known_vars = known_vars;
    }

    /// `None` falls back to `fn_table.superassigned`.
    pub(crate) fn set_namespace_superassigned(
        &mut self,
        superassigned: Option<Arc<HashSet<String>>>,
    ) {
        self.namespace_superassigned = superassigned;
    }

    pub(crate) fn set_return_masked_packages(&mut self, packages: Arc<HashSet<String>>) {
        self.return_masked_packages = Some(packages);
    }

    /// Install runtime stubs for this checker. A matching package replaces
    /// the embedded package wholesale; `base` replaces the embedded base
    /// database for every lookup made by this checker.
    pub fn set_user_stubs(&mut self, stubs: Arc<BTreeMap<String, Typeshed>>) {
        self.typeshed = stubs
            .get("base")
            .cloned()
            .map(Arc::new)
            .map(BaseTypeshed::custom)
            .unwrap_or_else(BaseTypeshed::embedded);
        self.user_stubs_have_network_call = stubs
            .values()
            .any(|stub| stub.functions.values().any(|sig| sig.network_call));
        self.user_stubs_have_format_template = stubs.values().any(|stub| {
            stub.functions
                .values()
                .any(|sig| sig.format_template.is_some())
        });
        self.user_stubs = stubs;
        self.refresh_search_paths();
    }

    pub(crate) fn set_box_modules(&mut self, modules: Arc<box_imports::BoxModules>) {
        self.box_modules = modules;
        self.box_package_cache.clear();
    }

    pub(crate) fn package_typeshed(&self, package: &str) -> Option<&Typeshed> {
        package_stub(&self.user_stubs, package)
    }

    /// Fast per-function lookup for `package` (user override or embedded
    /// on-demand decode) without materializing embedded package stubs.
    #[inline]
    pub(crate) fn package_function(&self, package: &str, name: &str) -> Option<&FunctionSig> {
        ry_typeshed::package_function(&self.user_stubs, package, name)
    }

    /// Fast function-existence check for `package` without decoding embedded
    /// signatures.
    #[inline]
    pub(crate) fn package_has_function(&self, package: &str, name: &str) -> bool {
        match self.user_stubs.get(package) {
            Some(stub) => stub.functions.contains_key(name),
            None => ry_typeshed::embedded_package_has_function(package, name),
        }
    }

    /// Fast dataset lookup for `package` without materializing embedded
    /// package stubs.
    #[inline]
    pub(crate) fn package_dataset(&self, package: &str, name: &str) -> Option<&JsonRType> {
        match self.user_stubs.get(package) {
            Some(stub) => stub.datasets.get(name),
            None => ry_typeshed::embedded_package_dataset(package, name),
        }
    }

    /// Whether `package` may mask `symbol` on the search path: returns `true`
    /// for unknown or partial packages, and checks function/dataset presence
    /// without materializing embedded stubs for complete packages.
    #[inline]
    pub(crate) fn package_may_mask_symbol(&self, package: &str, symbol: &str) -> bool {
        match self.user_stubs.get(package) {
            Some(stub) if !stub.partial => {
                stub.functions.contains_key(symbol) || stub.datasets.contains_key(symbol)
            }
            Some(_) => true,
            None => {
                if !is_known_package(package)
                    || ry_typeshed::package_is_partial(&self.user_stubs, package)
                {
                    true
                } else {
                    ry_typeshed::embedded_package_has_function(package, symbol)
                        || ry_typeshed::embedded_package_has_dataset(package, symbol)
                }
            }
        }
    }

    /// Conservative gate for cross-package injection scans (see
    /// `infer_injected_call`): an embedded stub that declares no
    /// `injects` cannot contribute a signature, and skipping it keeps
    /// the package from being parsed at all. User stubs shadow
    /// embedded data and are always scanned.
    pub(crate) fn package_may_inject(&self, package: &str) -> bool {
        ry_typeshed::has_user_stub(&self.user_stubs, package) || package_has_injects(package)
    }

    /// Conservative gate for cross-package S3 method scans (see
    /// `s3_lookup_method` and `s3_dispatch_miss`): an embedded stub
    /// that ships no S3 methods cannot contribute, and skipping it
    /// keeps the package from being parsed at all. User stubs shadow
    /// embedded data and are always scanned.
    pub(crate) fn package_may_declare_s3(&self, package: &str) -> bool {
        ry_typeshed::has_user_stub(&self.user_stubs, package) || package_has_s3_methods(package)
    }

    pub(crate) fn package_may_have_schema_semantics(&self, package: &str) -> bool {
        self.user_stubs.contains_key(package) || package_has_schema_semantics(package)
    }

    pub(crate) fn package_is_known(&self, package: &str) -> bool {
        ry_typeshed::has_user_stub(&self.user_stubs, package) || is_known_package(package)
    }

    pub(crate) fn package_is_partial(&self, package: &str) -> bool {
        ry_typeshed::package_is_partial(&self.user_stubs, package)
    }

    pub(crate) fn package_has_complete_exports(&self, package: &str) -> bool {
        ry_typeshed::package_has_complete_exports(&self.user_stubs, package)
    }

    /// All package names with typeshed signatures, in a fixed order: the
    /// embedded known packages, then user-stub packages that do not shadow
    /// a known one. Lookups that model R's search path use
    /// [`Self::search_path`] instead. Each name appears once. The
    /// iterator chains over static data and the stub map directly, so
    /// no per-call `Vec` is allocated (callers iterate inside nested
    /// loops over loaded packages).
    pub(crate) fn available_package_names<'a>(&'a self) -> impl Iterator<Item = &'a str> + 'a {
        known_packages().map(|package| package as &'a str).chain(
            self.user_stubs
                .keys()
                .map(String::as_str)
                .filter(|package| *package != "base" && !is_known_package(package)),
        )
    }

    // Seed opaque bindings established by metadata for this source file.
    pub fn set_external_bindings(&mut self, bindings: HashSet<String>) {
        self.external_bindings = bindings;
        self.method_screens = std::sync::OnceLock::new();
        self.refresh_escaped_bindings();
    }

    pub fn set_package_facts(&mut self, facts: ry_workspace::PackageFacts) {
        self.namespace = facts.source_package.clone();
        self.package_facts = facts;
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    fn refresh_escaped_bindings(&mut self) {
        self.escaped_operator_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_operator(name));
        self.escaped_slot_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| infer::custom_operator::escaped_name_may_mask_slot(name));
        self.escaped_external_bindings = self
            .external_bindings
            .iter()
            .chain(self.imported_from.keys())
            .any(|name| name.contains('\\'));
    }

    pub fn set_imported_from(&mut self, imports: HashMap<String, String>) {
        self.imported_from = imports;
        self.method_screens = std::sync::OnceLock::new();
        self.refresh_escaped_bindings();
        self.search_path_epoch = self.search_path_epoch.wrapping_add(1);
    }

    pub fn set_external_s3_methods(&mut self, methods: HashSet<(String, String)>) {
        self.external_s3_methods = methods;
        self.method_screens = std::sync::OnceLock::new();
    }

    pub fn set_external_s3_method_functions(
        &mut self,
        functions: HashMap<(String, String), String>,
    ) {
        self.external_s3_method_functions = functions;
        self.method_screens = std::sync::OnceLock::new();
    }

    pub fn set_load_bindings(&mut self, bindings: HashMap<usize, HashSet<String>>) {
        self.load_bindings = bindings;
    }
}

/// Span covering the entire file, used as the top-level scope record's
/// extent so position queries anywhere in the file resolve to it.
fn whole_file_span(source: &str) -> Span {
    let line = source.matches('\n').count();
    let col = source
        .rsplit_once('\n')
        .map(|(_, last)| last.len())
        .unwrap_or(source.len());
    Span::new(0, source.len(), line, col)
}

#[cfg(test)]
mod tests;
