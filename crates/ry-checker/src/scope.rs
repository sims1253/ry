//! The lexical [`Scope`] inference walks with, and its binding map.

use super::*;

/// The enclosing frame as it stood when a child frame was entered. The
/// persistent maps make this snapshot O(1), so a file with N top-level
/// functions does not rebuild an N-entry table for each body (issue #697).
#[derive(Debug)]
pub(crate) struct FunctionLookupFrame {
    bindings: Bindings,
    parameters: FxSet<String>,
    /// Exact literal bindings in this frame. A possible callable without an
    /// exact identity blocks searching more distant frames for a contract.
    definitions: PersistentMap<String, Span>,
    parent: Option<Arc<FunctionLookupFrame>>,
}

impl FunctionLookupFrame {
    /// Whether a binding whose semantic name is `name` may hold a function.
    fn possible_function(&self, name: &str) -> bool {
        let possible = |raw: &str| {
            self.bindings
                .get(raw)
                .is_some_and(|ty| self.parameters.contains(raw) || ty.mode.may_be_function())
        };
        if infer::semantic_argument_name(name) == name && possible(name) {
            return true;
        }
        if !self.bindings.has_quoted_names() {
            return false;
        }
        (*b"`\"'")
            .into_iter()
            .any(|quote| infer::with_quoted(quote, name, possible))
    }
}

/// Inference context for one `[` subscript argument: the receiver's
/// inferred type and the argument's effective `[.data.table` role. The
/// scope carries it only while subscript arguments are being inferred,
/// so the unary-operator diagnostics can recognize data.table select
/// forms (`dt[, -c("col")]` column drops, `dt[!"key"]` key exclusion,
/// `dt[!list()]` not-join) instead of reporting base-R operand errors
/// there (issue #367).
#[derive(Debug, Clone)]
pub(crate) struct SelectSubscript {
    /// Type of the `[` receiver.
    pub(crate) receiver: RType,
    /// Effective `[.data.table` role of the subscript argument being
    /// inferred.
    pub(crate) role: SelectSlotRole,
}

/// The `[.data.table` argument role a subscript argument plays, resolved
/// from the argument's name when given and from its positional slot
/// otherwise (0 = `i`, 1 = `j`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectSlotRole {
    /// Row-filter (`i`) argument: `!` is key exclusion / not-join.
    I,
    /// Column-selector (`j`) argument: `-` and `!` are column drops.
    J,
    /// `.SDcols` argument: `-` and `!` invert the column selection.
    Sdcols,
    /// Any other argument (`by`, `drop`, `on`, ...): negated character
    /// values have no data.table select meaning there.
    Other,
}

impl SelectSlotRole {
    /// Resolve the effective role for the argument at `slot`, honoring an
    /// explicit `i =` / `j =` / `.SDcols =` tag over the positional slot.
    /// A named argument that is not one of the selector formals can never
    /// be a selector, however early it appears: `dt[, drop = -c("a")]`
    /// passes `drop` (unused by data.table), not a column drop.
    pub(crate) fn resolve(slot: usize, name: Option<&str>) -> Self {
        match name {
            Some("i") => Self::I,
            Some("j") => Self::J,
            Some(".SDcols") => Self::Sdcols,
            Some(_) => Self::Other,
            None => match slot {
                0 => Self::I,
                1 => Self::J,
                _ => Self::Other,
            },
        }
    }
}

/// Name resolution inside a data mask (a dplyr-style verb argument or a
/// table `[` call). Every scope cloned from the masked one, including
/// function bodies defined there, still evaluates inside the mask.
#[derive(Debug, Clone)]
pub(crate) struct DataMaskFrame {
    /// Which mask entry this is. Copy-on-write keeps it, so a `return()`
    /// can tell a function defined in this mask from a later mask walk.
    /// Equality ignores it.
    pub(crate) id: u64,
    /// A bare value-position symbol is a column candidate before it is a
    /// scope function, because the schema cannot prove the name absent.
    pub(crate) columns_first: bool,
    /// Names overlaid as columns by this mask or an enclosing one.
    pub(crate) columns: FxSet<String>,
    /// The lexical bindings when the mask was entered. `.env$x` and
    /// `{{ x }}` bypass column shadowing and resolve here.
    pub(crate) env: Bindings,
    /// An unknown effect inside the mask may have rebound the enclosing
    /// environment, so `env` keeps its names but not their types.
    pub(crate) env_unknown: bool,
}

impl DataMaskFrame {
    pub(crate) fn next_id() -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }
}

impl PartialEq for DataMaskFrame {
    fn eq(&self, other: &Self) -> bool {
        self.columns_first == other.columns_first
            && self.columns == other.columns
            && self.env == other.env
            && self.env_unknown == other.env_unknown
    }
}

/// What unmodeled code on some path into the current point may have done.
/// A path joining another keeps the union of both paths' uncertainty.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Uncertainty {
    /// An unknown effect may install delayed bindings or change syntax itself.
    /// Later literal assignments cannot prove that those effects disappeared.
    pub(crate) ops_environment: bool,
    /// An unmodeled call may force promises that mutate this frame or install
    /// active bindings. Later expression inference cannot reuse caller facts.
    pub(crate) effects: bool,
    /// A call may have replaced a binding with an active binding or promise.
    /// A later read need not return the value an assertion just checked.
    pub(crate) dynamic_bindings: bool,
    pub(crate) literal_values: bool,
    /// A call no allowlist proves inert ran in this frame, or this walk
    /// models code that may run after later statements of its frame. Either
    /// may have rebound a name unseen, so a call site's exact lexical binding
    /// no longer proves which definition it reaches. Only a function body
    /// walk starts without it.
    pub(crate) unseen_rebinds: bool,
    /// Raw escaped slot names were supplied directly to a scope. This records
    /// possible masks, never absence of dynamically created bindings.
    pub(crate) escaped_slot_names: bool,
    /// Bitmask of base list-apply / namespace bindings (`REBIND_*`) that an
    /// earlier call or environment member write on this path may have rebound.
    pub(crate) prior_base_apply_rebinds: u8,
}

pub(crate) const REBIND_LAPPLY: u8 = 1 << 0;
pub(crate) const REBIND_SAPPLY: u8 = 1 << 1;
pub(crate) const REBIND_VAPPLY: u8 = 1 << 2;
pub(crate) const REBIND_COLON2: u8 = 1 << 3;
pub(crate) const REBIND_COLON3: u8 = 1 << 4;
pub(crate) const REBIND_OPAQUE: u8 = 1 << 5;

pub(crate) fn base_apply_rebind_bit(name: &str) -> u8 {
    match crate::infer::semantic_argument_name(name) {
        "lapply" => REBIND_LAPPLY,
        "sapply" => REBIND_SAPPLY,
        "vapply" => REBIND_VAPPLY,
        "::" => REBIND_COLON2,
        ":::" => REBIND_COLON3,
        _ => 0,
    }
}

impl Uncertainty {
    /// What an `if` arm passes to the continuation. A diverging arm's
    /// replaced bindings cannot be read there; its effects stay sticky.
    pub(crate) fn continuing(mut self, diverges: bool) -> Self {
        self.dynamic_bindings &= !diverges;
        self
    }
}

impl std::ops::BitOr for Uncertainty {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self {
            ops_environment: self.ops_environment || other.ops_environment,
            effects: self.effects || other.effects,
            dynamic_bindings: self.dynamic_bindings || other.dynamic_bindings,
            literal_values: self.literal_values || other.literal_values,
            unseen_rebinds: self.unseen_rebinds || other.unseen_rebinds,
            escaped_slot_names: self.escaped_slot_names || other.escaped_slot_names,
            prior_base_apply_rebinds: self.prior_base_apply_rebinds
                | other.prior_base_apply_rebinds,
        }
    }
}

impl std::ops::BitOrAssign for Uncertainty {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

/// A single scope's binding table.
#[derive(Debug, Default, Clone)]
pub struct Scope {
    // Enclosing-frame evidence survives assignments in the current frame.
    pub(crate) outward_functions: Option<Arc<FunctionLookupFrame>>,
    pub(crate) uncertainty: Uncertainty,
    pub(crate) journal: scope_journal::Journal,
    /// Active loop in this execution frame; independent function scopes clear it.
    pub(crate) loop_frame: Option<usize>,
    /// Closed class-only vector construction, lost on writes and control-flow merges.
    pub(crate) plain_ops_vectors: FxSet<String>,
    pub(crate) known_strings: FxMap<String, Arc<str>>,
    /// Locals bound to a guard predicate (`has_x <- !is.null(x)`), keyed by
    /// the local. See `Scope::set_condition_alias`.
    pub(crate) condition_aliases: FxMap<String, Arc<literal_values::ConditionAlias>>,
    pub(crate) literal_functions: FxMap<String, Arc<infer::ops_chooser::LiteralFunction>>,
    pub(crate) reference_provenance: Option<Box<reference_facts::ScopeProvenance>>,
    pub bindings: Bindings,
    /// Names whose current binding was installed by flow narrowing rather
    /// than by an R assignment. `insert` clears this marker, so branch merging
    /// can distinguish a temporary refinement from a rebinding.
    pub(crate) narrowed_bindings: FxSet<String>,
    /// Bindings that still refer directly to function parameters. Assigning
    /// to the name clears this marker; flow narrowing preserves it.
    pub parameter_bindings: FxSet<String>,
    /// Current bindings whose successful assertion established that the value
    /// is NULL or has length one. This is narrower than changing RType's
    /// length: the NULL alternative must remain visible to other rules.
    pub(crate) scalar_asserted_bindings: FxSet<String>,
    /// A path into the current loop carries an unclassed vector of proven
    /// length greater than one. This existential fact survives type joins
    /// that collapse a vector/scalar alternative to unknown length.
    pub(crate) loop_vector_bindings: FxSet<String>,
    /// Bindings derived from list-valued expressions even when later subset
    /// inference loses the concrete mode. Used by container-shape rules.
    pub list_origin_bindings: FxSet<String>,
    /// Bindings whose current type came from a function parameter default.
    /// A default is one call shape, not a complete declaration of the
    /// parameter's runtime type, so an explicit `is.*()` guard may replace
    /// an otherwise incompatible default-derived type in its true branch.
    pub default_parameter_bindings: FxSet<String>,
    /// Non-inferred provenance for bindings whose type came from an adopted
    /// declaration (or a join involving one). Absent means `TypeOrigin::Inferred`.
    pub(crate) binding_origins: FxMap<String, crate::use_facts::TypeOrigin>,
    /// Proven value/schema origin locations for diagnostic `related` notes (#581).
    /// Cleared on reassignment, invalidation, and fresh execution frames;
    /// preserved on narrowing and kept across branch merges only when equal.
    pub(crate) value_origins: PersistentMap<String, crate::value_origin::ValueOrigin>,
    /// Bare-identifier function aliases, keyed by the local binding name.
    /// The value is the ultimate semantic callee name used by call inference.
    pub function_aliases: FxMap<String, String>,
    /// Module/package objects introduced by a lexical `box::use()` call.
    /// The binding journal restores these with the value on branch exit.
    pub(crate) box_objects: FxMap<String, box_imports::BoxObject>,
    /// Function literals defined in a nested lexical environment. These must
    /// not be resolved through the project-wide, name-only function table.
    pub(crate) lexical_functions: FxSet<String>,
    /// Exact source identity for a directly bound nested function. A name
    /// alone cannot select among same-spelled functions in different frames.
    pub(crate) lexical_definitions: PersistentMap<String, Span>,
    /// Conservative flag set whenever any quoted key is recorded into
    /// `lexical_functions` or `lexical_definitions`. When false alongside
    /// `!bindings.has_quoted_names()`, alternate-spelling checks need not
    /// probe quoted keys.
    pub(crate) quoted_lexical_keys: bool,
    /// Names a block whose evaluating verb is unproven (`local()`,
    /// `test_that()`) may have written into this frame. Such a binding is
    /// only possible, so a call head of that name keeps its stub (#722).
    /// Monotone: a stale entry only restores the stub fallback.
    pub(crate) possible_block_writes: FxSet<String>,
    /// Literal packages whose `base::requireNamespace(pkg)`
    /// returned `FALSE` on the branch dominating this point (RY123). A
    /// branch-local fact: journal snapshots restore it, unknown calls and
    /// fresh execution frames clear it.
    pub(crate) failed_namespaces: FxSet<String>,
    pub data_mask_unknown: bool,
    pub(crate) data_mask: Option<Arc<DataMaskFrame>>,
    pub(crate) tidy_injection: Option<InjectionMode>,
    /// The `[` subscript argument currently being inferred, if any.
    /// See [`SelectSubscript`].
    pub(crate) select_subscript: Option<SelectSubscript>,
    /// Inferring an argument of a callee ry has no signature for (#969).
    /// Such a callee may quote the argument (a data mask, tidyselect), so
    /// a bare name may be a column shadowing a search-path function and
    /// `-"col"` may be a selection.
    pub(crate) unseen_callee_argument: bool,
    pub search_path_unknown: bool,
    /// Attached or imported package uses a partial typeshed stub without an
    /// installed export inventory: unlisted names stay open (#926) without
    /// treating the partial import itself as unknown binding effects (#945).
    pub(crate) partial_stub_open: bool,
    /// Execution cannot continue in this block because a preceding operation
    /// is known to throw. Cloned scopes keep this fact local to that path.
    pub(crate) unreachable: bool,
    /// Names assigned a non-function value on only one continuing arm of an
    /// `if` in the current block without a prior local binding, where the
    /// unassigned path falls through to a base/ambient function (#360, e.g.
    /// duckplyr `rel_try`'s `message`). Cleared upon reassignment and inside
    /// nested control-flow arms so correlated guards stay silent.
    pub(crate) branch_only_base_shadow: FxSet<String>,
    /// Positional argument types for the nearest `...` frame (currently
    /// populated by purrr one-sided formula callbacks). Cleared whenever a
    /// nested frame binds its own `...` formal so `..1` reads the nearest
    /// variadic frame rather than leaking outer formula bindings.
    pub(crate) numbered_dots: Option<Arc<[RType]>>,
}

/// The frame a `return()` leaves. A data mask without a column schema shares
/// its caller's lookup frame, so the mask is part of the identity: every mask
/// gets its own `DataMaskFrame` id, while a function body defined inside one
/// inherits it.
#[derive(Clone)]
pub(crate) struct ExitFrame(Option<Arc<FunctionLookupFrame>>, Option<u64>);

impl ExitFrame {
    pub(crate) fn of(scope: &Scope) -> Self {
        Self(
            scope.outward_functions.clone(),
            scope.data_mask.as_ref().map(|mask| mask.id),
        )
    }

    pub(crate) fn same(&self, scope: &Scope) -> bool {
        self.0.as_ref().map(Arc::as_ptr) == scope.outward_functions.as_ref().map(Arc::as_ptr)
            && self.1 == scope.data_mask.as_ref().map(|mask| mask.id)
    }
}

impl Scope {
    /// Start a function, deferred expression, or speculative walk without
    /// inheriting transfers from the caller's active loop.
    pub(crate) fn independent_execution_scope(&self) -> Self {
        // Construct field-by-field so the seven cleared tables (notably
        // `value_origins`, `known_strings`, `condition_aliases`) are never
        // cloned only to be cleared immediately.
        let mut uncertainty = self.uncertainty;
        // Code here may run after the caller's binding changes, so it gets
        // no scalar facts; it may prove its own.
        uncertainty.dynamic_bindings = false;
        uncertainty.unseen_rebinds = true;
        Self {
            outward_functions: self.outward_functions.clone(),
            uncertainty,
            journal: scope_journal::Journal::default(),
            loop_frame: None,
            plain_ops_vectors: self.plain_ops_vectors.clone(),
            known_strings: FxMap::default(),
            condition_aliases: FxMap::default(),
            literal_functions: self.literal_functions.clone(),
            reference_provenance: self.reference_provenance.clone(),
            bindings: self.bindings.clone(),
            narrowed_bindings: self.narrowed_bindings.clone(),
            parameter_bindings: self.parameter_bindings.clone(),
            scalar_asserted_bindings: FxSet::default(),
            loop_vector_bindings: FxSet::default(),
            list_origin_bindings: self.list_origin_bindings.clone(),
            default_parameter_bindings: self.default_parameter_bindings.clone(),
            binding_origins: self.binding_origins.clone(),
            value_origins: PersistentMap::default(),
            function_aliases: self.function_aliases.clone(),
            box_objects: self.box_objects.clone(),
            lexical_functions: self.lexical_functions.clone(),
            lexical_definitions: self.lexical_definitions.clone(),
            quoted_lexical_keys: self.quoted_lexical_keys,
            possible_block_writes: self.possible_block_writes.clone(),
            // A closure may run after the namespace loads, so a failed-load
            // branch fact from the defining frame proves nothing inside it.
            failed_namespaces: FxSet::default(),
            data_mask_unknown: self.data_mask_unknown,
            data_mask: self.data_mask.clone(),
            tidy_injection: self.tidy_injection,
            // The new frame's code is never the syntactic operand of the
            // caller's in-flight `[` argument, so data.table select forms
            // (issue #367) do not apply inside it — neither for function
            // bodies nor for deferred bodies reached through the foreach or
            // dplyr-mask walks.
            select_subscript: None,
            unseen_callee_argument: false,
            search_path_unknown: self.search_path_unknown,
            partial_stub_open: self.partial_stub_open,
            unreachable: false,
            branch_only_base_shadow: FxSet::default(),
            numbered_dots: self.numbered_dots.clone(),
        }
    }

    /// Enter a fresh execution frame while retaining outward call-head evidence.
    pub(crate) fn function_execution_scope(&self) -> Self {
        let mut scope = self.independent_execution_scope();
        scope.outward_functions = Some(Arc::new(FunctionLookupFrame {
            bindings: self.bindings.clone(),
            parameters: self.parameter_bindings.clone(),
            definitions: self.lexical_definitions.clone(),
            parent: self.outward_functions.clone(),
        }));
        scope
    }

    /// Whether this is the file's own frame. Every child frame -- a function
    /// body, or a block a callee evaluates in a fresh environment (`local()`,
    /// testthat blocks, injected `R6Class()` members) -- is entered through
    /// `function_execution_scope`, which records the outward frame. Speculative
    /// same-frame walks via `independent_execution_scope` clone the parent and
    /// intentionally keep the caller's frame identity.
    pub(crate) fn is_file_frame(&self) -> bool {
        self.outward_functions.is_none()
    }

    pub(crate) fn has_possible_outward_function(&self, name: &str) -> bool {
        let name = infer::semantic_argument_name(name);
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.possible_function(name) {
                return true;
            }
            frame = current.parent.as_deref();
        }
        false
    }

    /// Whether an enclosing function frame binds `name`: a closure reading
    /// it may run after that binding changed.
    pub(crate) fn has_outward_binding(&self, name: &str) -> bool {
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.bindings.get(name).is_some() || current.parameters.contains(name) {
                return true;
            }
            frame = current.parent.as_deref();
        }
        false
    }

    /// Whether `name` is a formal parameter of the current or any enclosing
    /// function frame.
    pub(crate) fn is_lexical_parameter(&self, name: &str) -> bool {
        if self.is_parameter(name) {
            return true;
        }
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.parameters.contains(name) {
                return true;
            }
            frame = current.parent.as_deref();
        }
        false
    }

    /// `None`: no enclosing candidate; `Some(None)`: an enclosing candidate
    /// whose identity is unknown; `Some(Some(span))`: an exact literal in the
    /// nearest candidate frame. A nonfunction local is skipped by R's
    /// function-position lookup before this search begins.
    pub(crate) fn outward_function_definition(&self, name: &str) -> Option<Option<Span>> {
        let name = infer::semantic_argument_name(name);
        let mut frame = self.outward_functions.as_deref();
        while let Some(current) = frame {
            if current.possible_function(name) {
                return Some(current.definitions.get(name).copied());
            }
            frame = current.parent.as_deref();
        }
        None
    }

    /// Unknown code may mutate values or install active bindings. Keep names,
    /// but make value uncertainty persist across writes.
    pub(crate) fn invalidate_unknown_effects(&mut self) {
        self.clear_known_strings();
        self.clear_condition_aliases();
        if self.journal.depth > 0 {
            let names: HashSet<_> = self
                .bindings
                .keys()
                .chain(self.narrowed_bindings.iter())
                .chain(self.parameter_bindings.iter())
                .chain(self.scalar_asserted_bindings.iter())
                .chain(self.loop_vector_bindings.iter())
                .chain(self.default_parameter_bindings.iter())
                .chain(self.binding_origins.keys())
                .chain(self.value_origins.keys())
                .chain(self.list_origin_bindings.iter())
                .chain(self.lexical_functions.iter())
                .chain(self.lexical_definitions.keys())
                .chain(self.function_aliases.keys())
                .chain(self.box_objects.keys())
                .cloned()
                .collect();
            for name in names {
                self.journal_binding(&name);
            }
        }
        self.failed_namespaces.clear();
        self.branch_only_base_shadow.clear();
        self.clear_reference_bindings();
        for (_, ty) in self.bindings.iter_mut() {
            *ty = RType::unknown();
        }
        self.narrowed_bindings.clear();
        self.parameter_bindings.clear();
        self.scalar_asserted_bindings.clear();
        self.loop_vector_bindings.clear();
        self.list_origin_bindings.clear();
        self.default_parameter_bindings.clear();
        self.binding_origins.clear();
        self.value_origins.clear();
        self.function_aliases.clear();
        self.keep_box_calls_after_writes();
        self.lexical_functions.clear();
        self.lexical_definitions.clear();
        self.quoted_lexical_keys = false;
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate_all();
        }
        self.uncertainty.effects = true;
        self.data_mask_unknown = true;
        self.invalidate_data_mask_env();
        self.search_path_unknown = true;
        self.invalidate_ops_environment();
    }

    pub(crate) fn data_mask_env_unknown(&self) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.env_unknown)
    }

    /// Unknown types are absorbing, so a path that lost the mask's
    /// environment types keeps them lost through every later join.
    pub(crate) fn invalidate_data_mask_env(&mut self) {
        if let Some(frame) = self.data_mask.as_mut()
            && !frame.env_unknown
        {
            Arc::make_mut(frame).env_unknown = true;
        }
    }

    /// Whether the mask shadows a lexical binding that existed when the
    /// mask was entered and was not overlaid as a column since.
    pub(crate) fn data_mask_shadows_entry_binding(&self, name: &str) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.env.contains_key(name) && !frame.columns.contains(name))
    }

    pub(crate) fn mark_data_mask_column(&mut self, name: &str) {
        if let Some(frame) = self.data_mask.as_mut() {
            Arc::make_mut(frame).columns.insert(name.to_string());
        }
    }

    pub(crate) fn data_mask_columns_first(&self) -> bool {
        self.data_mask
            .as_ref()
            .is_some_and(|frame| frame.columns_first)
    }

    /// `.env$name` or `.env[["name"]]` inside a data mask, for the binding
    /// name R looks up (already unquoted, never unquoted again here): `None`
    /// when the name was unbound when the mask was entered.
    pub(crate) fn data_mask_env_binding(&self, name: &str) -> Option<RType> {
        let frame = self.data_mask.as_ref()?;
        // The env keeps each binding under its target spelling: `x <- 1`
        // and `"x" <- 1` (the parser decodes string targets) as `x`, but
        // `` `x` <- 1 `` as `` `x` ``. R binds all of them as `x`, so look
        // `name` up plain and backticked. When both are bound, ry cannot tell
        // which assignment came last, so the value is unknown.
        let plain = frame.env.get(name);
        let backticked = frame
            .env
            .has_quoted_names()
            .then(|| infer::with_quoted(b'`', name, |q| frame.env.get(q)))
            .flatten();
        match (plain, backticked) {
            (None, None) => None,
            (Some(_), Some(_)) => Some(RType::unknown()),
            (Some(ty), None) | (None, Some(ty)) => Some(if frame.env_unknown {
                RType::unknown()
            } else {
                ty.clone()
            }),
        }
    }

    pub(crate) fn invalidate_ops_environment(&mut self) {
        if self.uncertainty.ops_environment
            && self.known_strings.is_empty()
            && self.literal_functions.is_empty()
            && self.plain_ops_vectors.is_empty()
        {
            return;
        }
        self.clear_known_strings();
        self.clear_ops_facts();
        self.uncertainty.ops_environment = true;
    }

    pub fn get(&self, name: &str) -> Option<&RType> {
        self.bindings.get(name)
    }

    pub fn insert(&mut self, name: impl Into<String>, t: RType) {
        let name = name.into();
        if self.box_call_after_write(&name, &t) {
            self.insert_value(name.clone(), t);
            self.set_box_object(name, box_imports::BoxObject::OpaqueCall);
        } else {
            self.insert_value(name, t);
        }
    }

    fn insert_value(&mut self, name: String, t: RType) {
        self.clear_known_string(&name);
        if !self.branch_only_base_shadow.is_empty() {
            self.branch_only_base_shadow.remove(&name);
        }
        let written = semantic_argument_name(&name);
        self.retain_condition_aliases(|read| read != written);
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        if self.journal.depth > 0 {
            self.insert_with_assignment_undo(name, t);
            return;
        }
        // Empty tables may retain capacity; avoid hashing absent names.
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut()
            && !provenance.bindings.is_empty()
        {
            provenance.invalidate(&name);
        }

        if !self.function_aliases.is_empty() {
            self.function_aliases.remove(&name);
        }
        if !self.box_objects.is_empty() {
            self.box_objects.remove(&name);
        }
        if !self.lexical_functions.is_empty() {
            self.lexical_functions.remove(&name);
        }
        if !self.lexical_definitions.is_empty() {
            self.lexical_definitions.remove(&name);
        }
        if !self.list_origin_bindings.is_empty() {
            self.list_origin_bindings.remove(&name);
        }
        if !self.parameter_bindings.is_empty() {
            self.parameter_bindings.remove(&name);
        }
        if !self.scalar_asserted_bindings.is_empty() {
            self.scalar_asserted_bindings.remove(&name);
        }
        if !self.loop_vector_bindings.is_empty() {
            self.loop_vector_bindings.remove(&name);
        }
        if !self.default_parameter_bindings.is_empty() {
            self.default_parameter_bindings.remove(&name);
        }
        if !self.binding_origins.is_empty() {
            self.binding_origins.remove(&name);
        }
        if !self.value_origins.is_empty() {
            self.value_origins.remove(&name);
        }
        if !self.narrowed_bindings.is_empty() {
            self.narrowed_bindings.remove(&name);
        }
        if self.numbered_dots.is_some() {
            let decoded = ry_core::parser::decode_r_quoted_name(&name);
            if decoded
                .as_deref()
                .unwrap_or_else(|| semantic_argument_name(&name))
                == "..."
            {
                self.numbered_dots = None;
            }
        }
        self.bindings.insert(name, t);
    }

    pub(crate) fn insert_narrowed(&mut self, name: impl Into<String>, t: RType) {
        // Preserve parameter, default-parameter, and list-origin markers;
        // clear function aliases and lexical-function markers, then mark narrowed.
        let name = name.into();
        let excludes_unclassed_vector =
            t.class().has_known_class() || matches!(t.length(), Length::Zero | Length::One);
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        let journal = self.begin_binding_change(&name);
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate(&name);
        }
        self.function_aliases.remove(&name);
        self.replace_box_call_after_write(&name, &t);
        self.lexical_functions.remove(&name);
        if excludes_unclassed_vector {
            self.loop_vector_bindings.remove(&name);
        }
        self.lexical_definitions.remove(&name);
        if let Some(origin) = self.binding_origins.get_mut(&name) {
            *origin = origin.join(crate::use_facts::TypeOrigin::Inferred);
        }
        let previous = self.bindings.insert(name.clone(), t);
        self.finish_binding_change(journal, previous);
        self.narrowed_bindings.insert(name);
    }

    pub(crate) fn insert_parameter(&mut self, name: impl Into<String>, t: RType) {
        let name = name.into();
        self.insert(name.clone(), t);
        let semantic = semantic_argument_name(&name);
        if semantic != name {
            self.forget_lexical_definition(semantic);
        }
        self.journal_marker(&name, scope_journal::MarkerKind::Parameter);
        self.parameter_bindings.insert(name);
    }

    pub(crate) fn insert_parameter_default(&mut self, name: impl Into<String>, t: RType) {
        // Preserve lexical-function and list-origin markers; clear function
        // aliases and narrowing, then set both parameter markers.
        let name = name.into();
        if !self.uncertainty.escaped_slot_names {
            self.uncertainty.escaped_slot_names =
                infer::custom_operator::escaped_name_may_mask_slot(&name);
        }
        let journal = self.begin_binding_change(&name);
        self.clear_ops_binding(&name);
        if let Some(provenance) = self.reference_provenance.as_mut() {
            provenance.invalidate(&name);
        }
        self.function_aliases.remove(&name);
        self.replace_box_call_after_write(&name, &t);
        self.narrowed_bindings.remove(&name);
        self.scalar_asserted_bindings.remove(&name);
        self.loop_vector_bindings.remove(&name);
        // A parameter default may install a different function value even
        // when the lexical-callable marker is deliberately retained.
        self.lexical_definitions.remove(&name);
        let semantic = semantic_argument_name(&name);
        if semantic != name {
            self.forget_lexical_definition(semantic);
        }
        if !self.binding_origins.is_empty() {
            self.binding_origins.remove(&name);
        }
        if !self.value_origins.is_empty() {
            self.value_origins.remove(&name);
        }
        let previous = self.bindings.insert(name.clone(), t);
        self.finish_binding_change(journal, previous);
        self.parameter_bindings.insert(name.clone());
        self.default_parameter_bindings.insert(name);
    }

    pub(crate) fn binding_origin(&self, name: &str) -> crate::use_facts::TypeOrigin {
        self.binding_origins
            .get(name)
            .copied()
            .unwrap_or(crate::use_facts::TypeOrigin::Inferred)
    }

    pub(crate) fn set_binding_origin(
        &mut self,
        name: impl Into<String>,
        origin: crate::use_facts::TypeOrigin,
    ) {
        let name = name.into();
        if self.binding_origin(&name) == origin {
            return;
        }
        self.journal_binding(&name);
        if origin == crate::use_facts::TypeOrigin::Inferred {
            self.binding_origins.remove(&name);
        } else {
            self.binding_origins.insert(name, origin);
        }
    }

    pub(crate) fn value_origin(&self, name: &str) -> Option<&crate::value_origin::ValueOrigin> {
        self.value_origins.get(name)
    }

    pub(crate) fn set_value_origin(
        &mut self,
        name: impl Into<String>,
        origin: crate::value_origin::ValueOrigin,
    ) {
        let name = name.into();
        if self.journal.depth == 0 {
            self.value_origins.insert(name, origin);
            return;
        }
        if self.value_origins.get(&name) == Some(&origin) {
            return;
        }
        self.journal_value_origin(&name);
        self.value_origins.insert(name, origin);
    }

    pub(crate) fn clear_value_origin(&mut self, name: &str) {
        if !self.value_origins.contains_key(name) {
            return;
        }
        self.journal_value_origin(name);
        self.value_origins.remove(name);
    }

    pub(crate) fn retain_value_origins(&mut self, keep: impl Fn(&str) -> bool) {
        if self.value_origins.is_empty() {
            return;
        }
        let lost: Vec<String> = self
            .value_origins
            .keys()
            .filter(|name| !keep(name))
            .cloned()
            .collect();
        for name in lost {
            self.clear_value_origin(&name);
        }
    }

    pub(crate) fn clear_value_origins(&mut self) {
        self.retain_value_origins(|_| false);
    }

    pub(crate) fn mark_list_origin(&mut self, name: impl Into<String>) {
        let name = name.into();
        self.journal_marker(&name, scope_journal::MarkerKind::ListOrigin);
        self.list_origin_bindings.insert(name);
    }

    pub(crate) fn has_list_origin(&self, name: &str) -> bool {
        self.list_origin_bindings.contains(name)
    }

    pub(crate) fn is_parameter(&self, name: &str) -> bool {
        self.parameter_bindings.contains(name)
    }

    pub(crate) fn mark_scalar_asserted(&mut self, name: &str) {
        if !self.scalar_asserted_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::ScalarAsserted);
            self.scalar_asserted_bindings.insert(name.to_string());
        }
    }

    /// A scalar fact counts only while no call may have swapped bindings.
    pub(crate) fn is_scalar_asserted(&self, name: &str) -> bool {
        !self.uncertainty.dynamic_bindings && self.scalar_asserted_bindings.contains(name)
    }

    pub(crate) fn clear_scalar_asserted(&mut self, name: &str) {
        if self.scalar_asserted_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::ScalarAsserted);
            self.scalar_asserted_bindings.remove(name);
        }
    }

    /// A call may have swapped a binding for an active binding or promise.
    /// Drop current scalar facts, and refuse new ones in this frame: a later
    /// assertion could read a value that the next read no longer returns.
    pub(crate) fn invalidate_scalar_assertions(&mut self) {
        self.uncertainty.dynamic_bindings = true;
        self.clear_scalar_assertions();
    }

    /// Drop current scalar facts while still allowing later assertions.
    pub(crate) fn clear_scalar_assertions(&mut self) {
        self.retain_scalar_assertions(|_| false);
    }

    /// Keep only the scalar facts `keep` accepts, journaling each removal.
    pub(crate) fn retain_scalar_assertions(&mut self, keep: impl Fn(&str) -> bool) {
        if self.scalar_asserted_bindings.is_empty() {
            return;
        }
        let lost: Vec<_> = self
            .scalar_asserted_bindings
            .iter()
            .filter(|name| !keep(name))
            .cloned()
            .collect();
        for binding in lost {
            self.clear_scalar_asserted(&binding);
        }
    }

    pub(crate) fn mark_loop_vector(&mut self, name: &str) {
        if !self.loop_vector_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::LoopVector);
            self.loop_vector_bindings.insert(name.to_string());
        }
    }

    pub(crate) fn clear_loop_vector(&mut self, name: &str) {
        if self.loop_vector_bindings.contains(name) {
            self.journal_marker(name, scope_journal::MarkerKind::LoopVector);
            self.loop_vector_bindings.remove(name);
        }
    }

    pub(crate) fn is_default_parameter(&self, name: &str) -> bool {
        self.default_parameter_bindings.contains(name)
    }

    pub(crate) fn set_function_alias(&mut self, name: impl Into<String>, target: String) {
        let name = name.into();
        self.journal_alias(&name);
        self.function_aliases.insert(name, target);
    }

    pub(crate) fn set_box_object(
        &mut self,
        name: impl Into<String>,
        object: box_imports::BoxObject,
    ) {
        let name = name.into();
        self.journal_binding(&name);
        self.box_objects.insert(name, object);
    }

    pub(crate) fn mark_lexical_function(&mut self, name: impl Into<String>, definition: Span) {
        let name = name.into();
        self.mark_lexical_callable(name.clone());
        self.mark_bound_function_definition(name, definition);
    }

    /// Keep the exact source identity of a direct literal binding without
    /// changing ordinary top-level function resolution through the table.
    pub(crate) fn mark_bound_function_definition(
        &mut self,
        name: impl Into<String>,
        definition: Span,
    ) {
        let name = name.into();
        if infer::is_quoted_name(&name) {
            self.quoted_lexical_keys = true;
        }
        self.journal_lexical_definition(&name);
        self.lexical_definitions.insert(name, definition);
    }

    /// Retain lexical shadowing after a join even when its exact source
    /// definition is no longer common to every reachable path.
    pub(crate) fn mark_lexical_callable(&mut self, name: impl Into<String>) {
        let name = name.into();
        if infer::is_quoted_name(&name) {
            self.quoted_lexical_keys = true;
        }
        self.journal_marker(&name, scope_journal::MarkerKind::Lexical);
        self.lexical_functions.insert(name);
    }

    /// Whether this scope may contain any quoted binding or lexical function key.
    #[inline]
    pub(crate) fn has_quoted_bindings(&self) -> bool {
        self.bindings.has_quoted_names() || self.quoted_lexical_keys
    }

    pub(crate) fn is_lexical_function(&self, name: &str) -> bool {
        self.lexical_functions.contains(name)
    }

    /// Whether this frame's binding of the bare call head `name` may be the
    /// function R calls, hiding a same-named stub: R's call lookup stops at a
    /// function or opaque value, or a union with a closure member (#700),
    /// and skips any other value. A write that may have escaped an unproven
    /// `local()`/`test_that()` block is only a possible binding (#722).
    pub(crate) fn binding_may_be_callee(&self, name: &str) -> bool {
        !self.possible_block_writes.contains(name)
            && self.get(name).is_some_and(|binding| {
                binding.mode == Mode::Function
                    || binding.mode.is_unknown()
                    || binding.members().is_some_and(|members| {
                        members.iter().any(|member| member.mode == Mode::Function)
                    })
            })
    }

    pub(crate) fn lexical_definition(&self, name: &str) -> Option<Span> {
        self.lexical_definitions.get(name).copied()
    }

    pub(crate) fn forget_lexical_definition(&mut self, name: &str) {
        self.journal_lexical_definition(name);
        self.lexical_definitions.remove(name);
    }

    pub(crate) fn function_alias(&self, name: &str) -> Option<&str> {
        self.function_aliases.get(name).map(String::as_str)
    }

    pub fn with_unknown_data_mask(mut self) -> Self {
        self.data_mask_unknown = true;
        self
    }

    pub fn mark_search_path_unknown(&mut self) {
        self.search_path_unknown = true;
    }

    pub fn mark_partial_stub_open(&mut self) {
        self.partial_stub_open = true;
    }

    /// Whether unlisted bindings may come from an unknown search path or a
    /// partial package stub.
    pub(crate) fn has_open_search_path(&self) -> bool {
        self.search_path_unknown || self.partial_stub_open
    }
}

/// Which lexical scope a [`ScopeRecord`] snapshot came from.
///
/// R has exactly two lexical scope kinds: the top level of a source file
/// and function bodies. Braced blocks, `if` branches, and loop bodies all
/// assign into the enclosing function's environment, so no other kinds
/// exist to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeRecordKind {
    Top,
    Function,
}

/// One lexical scope's binding table, snapshotted when the checker's
/// diagnostic walk finishes that scope's body.
///
/// The snapshot is the FINAL state of the table (after the body's last
/// statement), matching what a reader at the closing brace would observe;
/// consumers that need "in scope at line N" semantics can use each
/// binding's definition position, which the dump layer derives from the
/// AST. Only the pass-3 (diagnostic-emitting) walk records scopes: the
/// fixpoint and signature-building walks reuse the same walker but run
/// in discarding mode, so no scope is captured twice.
#[derive(Debug, Clone)]
pub struct ScopeRecord {
    pub kind: ScopeRecordKind,
    /// The bound name for `f <- function(...)` definitions; `None` for
    /// anonymous statement-position literals and the top level.
    pub name: Option<String>,
    /// Span of the function literal; the whole file for the top level.
    pub span: Span,
    /// `(name, span)` for every formal parameter. Parameters are also
    /// present in `scope.bindings` (marked in `parameter_bindings`), but
    /// the source spans live only here because `Scope` is a plain
    /// name-to-type table.
    pub params: Vec<(String, Span)>,
    /// The final binding table of the scope.
    pub scope: Scope,
}

/// Whether `name` begins with a byte outside ordinary R identifier characters
/// (`[A-Za-z0-9._]`). Every quoted binding (`` `x` ``, `'x'`, `"x"`) and every
/// punctuation operator (`<-`, `=`, `(`, `{`, `::`, `+`, `-`, etc.) satisfies
/// this check, while ordinary bindings and internal mangled names (`f$g`,
/// `__s4__...`) do not.
#[inline]
pub(crate) fn starts_with_non_ident_byte(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(|&b| !(b.is_ascii_alphanumeric() || b == b'.' || b == b'_'))
}

/// A scope's bindings. The map is persistent, and the number of escaped
/// (`\`), quoted (`` ` ``, `'`, `"`), and non-identifier-start names is kept
/// up to date, so the escaped-, alternate-spelling, and operator-rebind guards
/// need not scan or hash names on each lookup (issue #697).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bindings {
    map: PersistentMap<String, RType>,
    escaped_names: usize,
    quoted_names: usize,
    non_ident_start_names: usize,
}

impl std::ops::Deref for Bindings {
    type Target = PersistentMap<String, RType>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Bindings {
    pub fn insert(&mut self, name: String, ty: RType) -> Option<RType> {
        let escaped = name.contains('\\');
        let quoted = infer::is_quoted_name(&name);
        let non_ident_start = starts_with_non_ident_byte(&name);
        let previous = self.map.insert(name, ty);
        if previous.is_none() {
            if escaped {
                self.escaped_names += 1;
            }
            if quoted {
                self.quoted_names += 1;
            }
            if non_ident_start {
                self.non_ident_start_names += 1;
            }
        }
        previous
    }

    pub fn remove(&mut self, name: &str) -> Option<RType> {
        let previous = self.map.remove(name);
        if previous.is_some() {
            if name.contains('\\') {
                self.escaped_names -= 1;
            }
            if infer::is_quoted_name(name) {
                self.quoted_names -= 1;
            }
            if starts_with_non_ident_byte(name) {
                self.non_ident_start_names -= 1;
            }
        }
        previous
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.escaped_names = 0;
        self.quoted_names = 0;
        self.non_ident_start_names = 0;
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut RType> {
        self.map.get_mut(name)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut RType)> {
        self.map.iter_mut()
    }

    #[inline]
    pub(crate) fn has_escaped_names(&self) -> bool {
        self.escaped_names > 0
    }

    #[inline]
    pub(crate) fn has_quoted_names(&self) -> bool {
        self.quoted_names > 0
    }

    #[inline]
    pub(crate) fn has_non_ident_start_names(&self) -> bool {
        self.non_ident_start_names > 0
    }
}

impl FromIterator<(String, RType)> for Bindings {
    fn from_iter<I: IntoIterator<Item = (String, RType)>>(iter: I) -> Self {
        let mut bindings = Self::default();
        for (name, ty) in iter {
            bindings.insert(name, ty);
        }
        bindings
    }
}

impl IntoIterator for Bindings {
    type Item = (String, RType);
    type IntoIter = <PersistentMap<String, RType> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.map.into_iter()
    }
}

impl<'a> IntoIterator for &'a Bindings {
    type Item = (&'a String, &'a RType);
    type IntoIter = imbl::hashmap::Iter<'a, String, RType, imbl::shared_ptr::DefaultSharedPtr>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}
