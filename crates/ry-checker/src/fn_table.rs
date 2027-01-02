//! The table of user-defined functions collected across a project.

use super::*;

/// A user-defined function recorded for interprocedural inference.
/// We store the AST nodes by index into a side-table the checker owns,
/// avoiding lifetime entanglement with the SourceFile.
#[derive(Debug, Clone)]
pub(crate) struct UserFn {
    pub(crate) params: Vec<UserParam>,
    /// The source formals, for the effect summary of an invoked helper.
    pub(crate) source_params: Arc<[Param]>,
    /// Definition identity, independent of a same-spelled binding elsewhere.
    pub(crate) source_path: String,
    pub(crate) source_package: Option<String>,
    pub(crate) definition_span: Span,
    /// Physical source identity for relative imports in functions defined
    /// by an on-disk file whose diagnostic path may be lossy.
    pub(crate) source_native_path: Option<PathBuf>,
    // The function body, shared via `Arc` so the per-fixpoint-iteration
    // clone in `refine_fn_return` is a cheap refcount bump rather than a
    // deep clone of every statement. The body is immutable after
    // `record_fn`, so sharing is safe. `Arc` (not `Rc`) so the
    // `FnTable` stays `Send` -- the LSP moves it across async tasks.
    pub(crate) body: Arc<[Stmt]>,
    /// Writes outside this function's frame. Shared clones compute the
    /// summary only if an opted-in declaration call needs it.
    pub(crate) outward_writes: Arc<OnceLock<collect::WriteSet>>,
    /// Cached summary of names bound in this function's own frame (formals,
    /// body assignments, frame-local `assign`/`delayedAssign`, and `box::use`)
    /// plus whether the body has a bare `return(...)` call.
    pub(crate) bound_names: Arc<OnceLock<collect::force_flow::BodyBoundNames>>,
    /// What a call learns from a one-operation body (#646).
    pub(crate) contract: Option<infer::CallContract>,
    /// Whether `return` may be masked in this function's own definition
    /// environment (formals, body writes, default writes, namespace imports,
    /// or file-level `box::use`).
    pub(crate) local_return_masked: bool,
    // Currently-inferred return type. Starts as UNKNOWN, refined by
    // each fixpoint iteration. Stored as a slot index so all calls
    // observe the latest refinement without rebuilding the table.
    pub(crate) return_slot: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UserParam {
    pub(crate) name: String,
    pub(crate) type_: RType,
    pub(crate) required: bool,
    /// Whether omitting this formal still errors when bare `return(...)` may
    /// be masked by an enclosing project or namespace binding (#1007).
    pub(crate) required_without_return: bool,
    pub(crate) defaulted: bool,
    pub(crate) defused: bool,
    /// Sibling formals whose default forces this defused argument first: a
    /// call that omits one evaluates the actual (#790).
    pub(crate) forcing_defaults: Vec<String>,
    /// Whether the function captures this argument as an unevaluated
    /// expression (for example through `substitute(x)`).
    pub(crate) quoting: bool,
    /// Whether no evaluation of the body can force this argument, so a
    /// call to this exact definition never evaluates the actual.
    pub(crate) unforced: bool,
    /// Whether the body and defaults use this argument only through
    /// `missing()` or promise capture, as a `check_not_missing(x)` validator
    /// does, so a call never forces the actual.
    pub(crate) missing_only: bool,
    pub(crate) injection: Option<InjectionMode>,
}

/// The complete portion of a user-defined function signature that can affect
/// how a caller is analyzed. Keep this snapshot separate from return slots:
/// callers depend on argument matching, evaluation semantics, frame effects,
/// divergence, and interprocedural force propagation even when a function's
/// inferred return type is unchanged.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CallerVisibleSignature {
    pub(crate) parameters: Vec<UserParam>,
    pub(crate) contract: Option<infer::CallContract>,
    /// Whether `return` may be masked in the function's own definition
    /// environment (#1084).
    pub(crate) local_return_masked: bool,
    /// Writes outside the function's frame, read by `call_effect`.
    pub(crate) outward_writes: collect::WriteSet,
    /// Local writes made by parameter defaults, read by force-flow and divergence.
    pub(crate) default_local_writes: collect::WriteSet,
    /// Direct outward rebind mask and callee names (`infer/call.rs`).
    pub(crate) outward_rebind_mask: u8,
    pub(crate) outward_rebind_callees: std::collections::BTreeSet<String>,
    /// Whether the body provably diverges under `DivergenceView::ReturnBlind`.
    pub(crate) diverges_return_blind: bool,
    /// Per-formal 4-bit interprocedural force-propagation summary across
    /// unmasked/masked `return` and depth 0 / depth > 0 (#1084).
    pub(crate) force_summary: Vec<u8>,
}

impl UserFn {
    pub(crate) fn outward_writes(&self) -> &collect::WriteSet {
        self.outward_writes
            .get_or_init(|| collect::function_outward_writes(&self.source_params, &self.body))
    }

    #[inline]
    pub(crate) fn bound_names(&self) -> &collect::force_flow::BodyBoundNames {
        self.bound_names.get_or_init(|| {
            collect::force_flow::BodyBoundNames::compute(&self.source_params, &self.body)
        })
    }

    /// Same formal names, order, and requiredness: the facts RY090/RY091
    /// read from a definition.
    pub(crate) fn formals_agree(&self, other: &UserFn) -> bool {
        self.params.len() == other.params.len()
            && self
                .params
                .iter()
                .zip(&other.params)
                .all(|(left, right)| left.name == right.name && left.required == right.required)
    }

    /// Returns whether the seed wrote any parameter metadata.
    pub(crate) fn seed_caller_visible_signature(
        &mut self,
        signature: &CallerVisibleSignature,
    ) -> bool {
        // A function outside the incremental fixpoint scope has an unchanged
        // definition. Still guard the identity shape so a bad scope can never
        // copy metadata onto different formals.
        if self.params.len() != signature.parameters.len()
            || self
                .params
                .iter()
                .zip(&signature.parameters)
                .any(|(current, previous)| current.name != previous.name)
        {
            return false;
        }
        for (current, previous) in self.params.iter_mut().zip(&signature.parameters) {
            *current = previous.clone();
        }
        true
    }
}

/// Side-table of inferred return types, indexed by `UserFn::return_slot`.
/// Stored separately so we can clone the table cheaply when entering a
/// nested inference pass without deep-cloning the function bodies.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReturnSlots(pub(crate) Vec<RType>);

impl ReturnSlots {
    pub(crate) fn get(&self, i: usize) -> RType {
        self.0.get(i).cloned().unwrap_or(RType::unknown())
    }
    pub(crate) fn set(&mut self, i: usize, t: RType) {
        if i >= self.0.len() {
            self.0.resize(i + 1, RType::unknown());
        }
        self.0[i] = t;
    }
}

/// Interprocedural facts collected from every project file. `functions`
/// owns which definition a name denotes (see `definitions`).
///
/// S3 method dispatch is modeled separately: assignments named
/// `<generic>.<class>` (e.g. `print.foo`) are also recorded in
/// `s3_methods` keyed by `(generic, class)`. The method body shares
/// `return_slots` with regular functions so the fixpoint loop refines
/// it the same way.
#[derive(Debug, Clone, Default)]
pub(crate) struct FnTable {
    pub(crate) functions: Definitions,
    /// Global-frame direct literal bindings addressable by declaration
    /// source identity. Kept by binding name for cross-file invalidation;
    /// nested local literals cannot be changed by another file's global
    /// write. Unlike a live binding, this retains earlier same-name definitions.
    pub(crate) capture_literal_bindings: FxMap<String, FxSet<(String, usize, usize)>>,
    /// A closure captures an environment, not a frozen binding value. If a
    /// later assignment in that environment can replace a literal, its
    /// captured identity cannot prove a deferred call contract.
    pub(crate) rebound_after_capture: FxSet<(String, usize, usize)>,
    /// Writes that may reach the global frame: ordinary writes there
    /// (including expressions, control tests, and `for` binders) and
    /// outward writes from any depth. Nested local writes are excluded.
    pub(crate) capture_writes: collect::WriteSet,
    /// Some file's top-level code may run code whose binding effects are
    /// unknown (any call, operator, index, or non-literal read). A deferred
    /// body then cannot prove that a captured global literal is still the
    /// binding when it runs.
    pub(crate) unproven_top_level: bool,
    /// Byte spans `(start, end)` of top-level statements per file whose
    /// evaluation may have effects (including invoking an earlier function
    /// before a later same-file definition runs).
    pub(crate) opaque_top_level_spans: FxMap<String, Vec<(usize, usize)>>,
    // Collected once so conservative syntax checks do not rescan all functions.
    pub(crate) has_escaped_binding_names: bool,
    // Operator lookup also checks formals/nested names during source-less
    // project refinement, without broadening other syntax proof guards.
    pub(crate) has_escaped_operator_names: bool,
    pub(crate) has_escaped_slot_names: bool,
    // Whether `known_vars` or `functions` contains any binding whose raw name
    // starts with a non-identifier byte (quoted names or punctuation operators).
    // When false, operator/quoted shadow probes skip table lookups in O(1).
    pub(crate) has_non_ident_start_names: bool,
    // Some project code names a binding installer (`load`, `source`,
    // `list2env`, `eval`, ...), which may replace any binding anywhere:
    // call contracts (#646) are then off project-wide.
    pub(crate) may_install_bindings: bool,
    // `(generic, class)` -> return slot index. Mirrors the same
    // `return_slots` storage as `fns`; lookups during dispatch consult
    // this map for an S3 method before falling back to the generic.
    pub(crate) s3_methods: FxMap<(String, String), usize>,
    pub(crate) s7_operators: crate::s7::S7Operators,
    // Names an unconditional top-level `registerS3method()`/`.S3method()`
    // registers as S3 methods, whatever their spelling (#348).
    pub(crate) registered_s3_methods: FxSet<String>,
    // Names a global-frame literal binds where the definition collector
    // does not record it (braces, `local()`, expression position), so
    // `capture_literal_bindings` misses that definition.
    pub(crate) unrecorded_global_literals: FxSet<String>,
    // Names of all top-level variable assignments across all files in
    // the project. Used to suppress RY010 for cross-file references:
    // when an identifier is not in the current scope but IS in this
    // set, we know it's defined in another file (or later in this
    // same file) and return opaque instead of flagging it as unbound.
    pub(crate) known_vars: FxSet<String>,
    // Names any project file's code may `<<-` into the shared top-level
    // frame (issue #706). Function bodies run after the whole namespace
    // has loaded, so they read these as unknown whatever the file order.
    pub(crate) superassigned: FxSet<String>,
    // Names bound to callable objects that are not ordinary R functions.
    // S7 class and generic objects implement `()` themselves, so call-position
    // lookup must treat them as candidates even though their inferred value is
    // otherwise opaque.
    pub(crate) callable_vars: FxSet<String>,
    // Syntactic call sites used only for conservative internal-helper
    // default selection, keyed by the unqualified member name.
    pub(crate) call_sites: FxMap<String, Vec<CallSite>>,
    // Calls that forward an enclosing formal directly into another
    // function. Used to propagate evidence that a caller's default can reach
    // a callee parameter without treating every callee default as exhaustive.
    pub(crate) forwarded_calls: Vec<ForwardedCall>,
    /// R6 generators and the project-wide uses of every name (#648).
    pub(crate) r6: collect::R6Inventory,
}

/// Mark the literals a write set may rebind as no longer captured.
fn rebind_captured(
    rebound: &mut FxSet<(String, usize, usize)>,
    writes: &collect::WriteSet,
    literals: &FxMap<String, FxSet<(String, usize, usize)>>,
) {
    for (name, definitions) in literals {
        if writes.may_write(name) {
            rebound.extend(definitions.iter().cloned());
        }
    }
}

impl FnTable {
    /// What other files' R6 member and S4 slot diagnostics depend on; the
    /// snapshot and the staleness check both use it.
    pub(crate) fn member_fingerprint(&self) -> crate::collect::MemberFingerprint {
        self.r6.fingerprint(self.functions.s4())
    }

    /// The argument names of each call that can reach a project function
    /// `name` defined in `package`'s sources: `pkg::name` reaches it only
    /// when `pkg` is that package.
    pub(crate) fn project_call_sites<'a>(
        &'a self,
        name: &str,
        package: Option<&'a str>,
    ) -> impl Iterator<Item = &'a [Option<String>]> {
        self.call_sites
            .get(name)
            .into_iter()
            .flatten()
            .filter(move |site| site.package.is_none() || site.package.as_deref() == package)
            .map(|site| site.arguments.as_slice())
    }

    pub(crate) fn was_rebound_after_capture(&self, path: &str, span: Span) -> bool {
        self.rebound_after_capture
            .contains(&(path.to_string(), span.start, span.end))
    }

    /// Note a bound name for the conservative escaped-spelling and
    /// operator-rebind guards.
    pub(crate) fn note_bound_name(&mut self, name: &str) {
        self.has_escaped_binding_names |= name.contains('\\');
        self.has_escaped_operator_names |=
            infer::custom_operator::escaped_name_may_mask_operator(name);
        self.has_escaped_slot_names |= infer::custom_operator::escaped_name_may_mask_slot(name);
        self.has_non_ident_start_names |= starts_with_non_ident_byte(name);
    }

    pub(crate) fn append_collected(
        &mut self,
        collected: &FnTable,
        return_slots: &mut ReturnSlots,
        collected_slots: &ReturnSlots,
    ) {
        let slot_offset = return_slots.0.len();
        return_slots.0.extend_from_slice(&collected_slots.0);

        // Project files share a global environment, but the inventory does
        // not prove execution order. Broader syntactic writes come from the
        // scope-aware mutation scan, not `known_vars` (which deliberately
        // omits expression-position assignments and loop binders).
        rebind_captured(
            &mut self.rebound_after_capture,
            &collected.capture_writes,
            &self.capture_literal_bindings,
        );
        rebind_captured(
            &mut self.rebound_after_capture,
            &self.capture_writes,
            &collected.capture_literal_bindings,
        );

        let replaced: FxSet<_> = collected
            .functions
            .names()
            .filter(|name| self.functions.binds(name))
            .collect();
        if !replaced.is_empty() {
            self.forwarded_calls
                .retain(|call| !replaced.contains(&call.caller));
        }
        self.has_escaped_binding_names |= collected.has_escaped_binding_names;
        self.has_non_ident_start_names |= collected.has_non_ident_start_names;
        self.unproven_top_level |= collected.unproven_top_level;
        for (path, spans) in &collected.opaque_top_level_spans {
            self.opaque_top_level_spans
                .entry(path.clone())
                .or_default()
                .extend(spans.iter().copied());
        }
        self.has_escaped_operator_names |= collected.has_escaped_operator_names;
        self.has_escaped_slot_names |= collected.has_escaped_slot_names;
        self.may_install_bindings |= collected.may_install_bindings;
        self.functions.append(&collected.functions, slot_offset);
        for (name, definitions) in &collected.capture_literal_bindings {
            self.capture_literal_bindings
                .entry(name.clone())
                .or_default()
                .extend(definitions.iter().cloned());
        }
        self.rebound_after_capture
            .extend(collected.rebound_after_capture.iter().cloned());
        self.capture_writes.extend(collected.capture_writes.clone());
        self.s3_methods.extend(
            collected
                .s3_methods
                .iter()
                .map(|(k, &slot)| (k.clone(), slot + slot_offset)),
        );
        self.registered_s3_methods
            .extend(collected.registered_s3_methods.iter().cloned());
        self.s7_operators.extend(&collected.s7_operators);
        self.unrecorded_global_literals
            .extend(collected.unrecorded_global_literals.iter().cloned());
        self.known_vars.extend(collected.known_vars.iter().cloned());
        self.superassigned
            .extend(collected.superassigned.iter().cloned());
        self.callable_vars
            .extend(collected.callable_vars.iter().cloned());
        for (name, sites) in &collected.call_sites {
            self.call_sites
                .entry(name.clone())
                .or_default()
                .extend(sites.iter().cloned());
        }
        self.forwarded_calls
            .extend(collected.forwarded_calls.iter().cloned());
        self.r6.extend(&collected.r6);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CallSite {
    /// The syntactic `pkg::` or `pkg:::` qualifier, if any.
    pub(crate) package: Option<String>,
    /// Each argument's optional exact name.
    pub(crate) arguments: Vec<Option<String>>,
}

#[derive(Debug, Clone)]
pub(crate) struct ForwardedCall {
    pub(crate) caller: String,
    pub(crate) callee: String,
    /// Original syntactic callee name, retaining a package qualifier for
    /// typeshed resolution (`dbplyr::translate_sql`, for example).
    pub(crate) stub_callee: String,
    pub(crate) caller_params: Vec<Param>,
    pub(crate) arguments: Vec<(Option<String>, Option<String>)>,
    pub(crate) call_start: usize,
}
