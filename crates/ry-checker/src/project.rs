//! Project-level checking over one `FnTable` shared by every file.
//!
//! 1. Pass 1 collects function definitions from every file.
//! 2. Pass 2 runs the fixpoint over the shared table, so cross-file
//!    return types converge.
//! 3. Pass 3 emits each file's diagnostics against the refined table.

use crate::declaration_check::DeclarationSet;
use crate::definitions::Callee;
use crate::{
    CallerVisibleSignature, Checker, DeclarationFinding, Diagnostic, FnTable, FxSet, ReturnSlots,
};
use rayon::prelude::*;
use ry_core::SourceFile;
use ry_typeshed::Typeshed;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod audit;
mod collect;
mod refinement;
struct FileEmission {
    index: usize,
    path: String,
    diagnostics: Vec<Diagnostic>,
    declaration_findings: Vec<DeclarationFinding>,
    scopes: Vec<crate::ScopeRecord>,
    references: crate::ReferenceFacts,
    opacity: Option<crate::FileOpacity>,
    read_fns: HashSet<String>,
}

/// What an editor reads from one file's capturing pass.
#[derive(Clone, Debug, Default)]
pub struct EditorFacts {
    /// Assignment-site types, as [`crate::Checker::take_assignment_types`].
    pub assignments: Vec<(ry_core::Span, ry_core::types::RType)>,
    /// Per-use facts, as [`crate::Checker::take_use_facts`].
    pub uses: crate::UseFacts,
}

/// A multi-file R project. Functions defined in any file are visible
/// to all other files. If two files define a top-level function with the
/// same name, the file added later wins, as with R's `source()` order.
#[derive(Default)]
pub struct Project {
    /// Shared function table, collected by pass 1 and refined by pass 2.
    fn_table: FnTable,
    /// Shared inferred return types, refined by pass 2's fixpoint loop.
    return_slots: ReturnSlots,
    files: Vec<(String, Arc<SourceFile>)>,
    /// Per-file diagnostics from the last check, reused for files outside
    /// the dirty set.
    diagnostics: Vec<(String, Vec<Diagnostic>)>,
    /// Opt-in authored records and their latest per-file findings. The
    /// original records remain available to the adapter/export layer.
    declarations: Arc<DeclarationSet>,
    declaration_findings: Vec<(String, Vec<DeclarationFinding>)>,
    /// Declared packages unioned with every file's `library`/`require`
    /// attachments. The dplyr NSE gating reads this project-wide view.
    loaded: std::collections::HashSet<String>,
    /// Project-wide export selections for packages in `loaded`. Absent entries
    /// attach all exports.
    loaded_selections: HashMap<String, ry_workspace::AttachmentSelection>,
    /// Packages explicitly configured by the caller. Kept separate from
    /// `loaded`, which also contains packages discovered in source files,
    /// so removing a `library()` call during an incremental edit removes
    /// that package from the next project-wide union.
    declared_loaded: HashSet<String>,
    /// Non-`All` export selections explicitly supplied with `declared_loaded`
    /// (from `WorkspaceContext::attached_selections`).
    declared_loaded_selections: HashMap<String, ry_workspace::AttachmentSelection>,
    /// Per-file bare-name search paths, kept apart from `loaded`.
    bare_loaded: HashMap<String, HashSet<String>>,
    /// Names bound by project metadata such as `NAMESPACE` imports:
    /// `importFrom(shiny, tags)` binds `tags` in every package source file.
    /// They resolve to opaque values.
    external_bindings: HashMap<String, HashSet<String>>,
    package_facts: HashMap<String, ry_workspace::PackageFacts>,
    imported_from: HashMap<String, HashMap<String, String>>,
    external_s3_methods: HashMap<String, HashSet<(String, String)>>,
    external_s3_method_functions: HashMap<String, HashMap<(String, String), String>>,
    load_bindings: HashMap<String, HashMap<usize, HashSet<String>>>,
    /// The stubs every pass consults: `configured_stubs`, plus a degraded
    /// copy of each embedded package in `degraded_stubs` (#811).
    user_stubs: Arc<BTreeMap<String, Typeshed>>,
    /// Runtime stubs as installed by [`Project::set_user_stubs`].
    configured_stubs: Arc<BTreeMap<String, Typeshed>>,
    /// Embedded packages whose installed release drifted from the audited
    /// one, so only their names and formals are trusted.
    degraded_stubs: BTreeSet<String>,
    /// Minimum provenance tier required to trust embedded stub type claims
    /// (#994). `None` trusts all embedded stubs regardless of provenance.
    typeshed_trust: Option<ry_typeshed::ProvenanceTier>,
    /// Set by any read of a degraded signature's mark since the effective
    /// stubs were last rebuilt. While unset, every finding matches the
    /// audited stubs exactly, so no cross-check is needed.
    degraded_use: Arc<AtomicBool>,
    /// Lazily-created incremental twin over `configured_stubs` alone, kept in
    /// sync with mutations so `check_incremental` cross-checks degraded findings
    /// incrementally instead of running a cold workspace check on every edit (#1011).
    audit_twin: Option<Box<Project>>,
    /// When set on `audit_twin`, Pass 3 emits only paths present in this set
    /// (the files that currently have degraded findings to cross-check),
    /// bounding audit-twin work when broad stubs such as `base` are degraded (#994).
    audit_emit_filter: Option<HashSet<String>>,
    /// Paths that needed emission in `audit_twin` on an earlier turn but were
    /// skipped because they were not in `audit_emit_filter`. Re-included in
    /// `must_emit` as soon as they appear in a later `audit_emit_filter`.
    audit_stale_paths: HashSet<String>,
    /// Paths open in an editor. A box module at such a path that this
    /// project does not check is opaque: its disk copy may be stale.
    open_buffer_paths: HashSet<String>,
    /// Pass-1 output per source path.
    collected_files: HashMap<String, CollectedFile>,
    /// Top-level bindings per file, pooled for emission.
    file_known_vars: HashMap<String, HashSet<String>>,
    /// Paths whose content changed since the last emit.
    dirty_paths: HashSet<String>,
    /// Function names from invalidated pass-1 entries, so the reverse call
    /// graph still reaches callers of a removed or renamed function.
    invalidated_fns: HashSet<String>,
    /// The `loaded` set from the previous emit. A change re-emits every file.
    prev_loaded: Option<HashSet<String>>,
    /// The `loaded_selections` map from the previous emit. Changing a file's
    /// `include.only` / `exclude` without changing the package name set must
    /// still invalidate fixpoint refinement and re-emit dependent files.
    prev_loaded_selections: Option<HashMap<String, ry_workspace::AttachmentSelection>>,
    /// Whether `refine_and_emit` has completed at least once.
    has_prev_emit: bool,
    /// A reorder since the last check may change which definition wins
    /// without dirtying a file; the next check's table comparison decides.
    reordered: bool,
    /// Function names each file calls (from `call_sites`).
    file_called_fns: HashMap<String, HashSet<String>>,
    /// Actual callable reads during emission include callbacks and aliases
    /// absent from syntactic call sites. Names survive return-slot renumbering.
    file_read_fns: HashMap<String, HashSet<String>>,
    /// Actual per-function reads from completed refinement rounds. These only
    /// limit refinement. File emission keeps its conservative dependencies.
    refinement_dependencies: HashMap<String, HashSet<String>>,
    /// Alias-based attachments are absent from collection and can affect any body.
    refinement_discovered_attachments: bool,
    /// Refined return types from the previous run, keyed by function name.
    /// They seed the next fixpoint.
    prev_fn_returns: HashMap<String, ry_core::RType>,
    /// Previous caller-visible parameter signatures, keyed by function name.
    /// Return slots alone are insufficient: argument names, order, required
    /// status, evaluation semantics, and parameter types all affect callers.
    prev_fn_signatures: HashMap<String, CallerVisibleSignature>,
    /// Project-wide table facts from the previous emit.
    prev_tables: TableSnapshot,
    /// When true, pass-3 emitters snapshot each file's lexical scopes.
    /// Off by default. See [`Checker::enable_scope_capture`].
    capture_scopes: bool,
    capture_references: bool,
    reference_facts: Vec<(String, crate::ReferenceFacts)>,
    capture_opacity: bool,
    opacity: Vec<(String, crate::FileOpacity)>,
    /// Scope records from the last emission, one entry per re-emitted
    /// file. Only a cold `check()` emits every file.
    scope_records: Vec<(String, Vec<crate::ScopeRecord>)>,
    /// Opt-in script-entrypoint mode for non-package scripts (#586).
    script_entrypoint: Option<crate::ScriptEntrypointOptions>,
    /// Per-file script-entrypoint reports from the last check.
    script_entrypoint_reports: HashMap<String, crate::ScriptEntrypointReport>,
    /// Cached `(sources, source_graph)` for script-entrypoint mode, cleared
    /// whenever files, open buffers, stubs, or mode options change.
    #[allow(clippy::type_complexity)]
    script_source_cache: Option<(
        Arc<crate::script_entrypoint::ScriptSources>,
        Arc<crate::script_entrypoint::ScriptSourceGraph>,
    )>,
    /// Exact `SourceFile` snapshots captured during symbol navigation queries
    /// (used so LSP range conversion reads the exact text that produced
    /// sourced-file spans without re-reading disk).
    last_symbol_sources: HashMap<String, Arc<SourceFile>>,
    /// Cached per-file [`crate::FileSymbolFacts`] for the current project
    /// state, invalidated on any project mutation.
    symbol_facts_cache: HashMap<String, crate::FileSymbolFacts>,
    /// Cached [`crate::symbols::ProjectSymbols`] shared across symbol queries
    /// in pooled/package mode, invalidated alongside `symbol_facts_cache`.
    cached_project_symbols: Option<Arc<crate::symbols::ProjectSymbols>>,
    /// How many files the last `refine_and_emit` emitted rather than
    /// served from cache. Tests assert on it.
    #[doc(hidden)]
    pub emit_count: usize,
}

struct SharedEmitterContext {
    fn_table: Arc<FnTable>,
    return_slots: Arc<ReturnSlots>,
    loaded: Arc<HashSet<String>>,
    loaded_selections: Arc<HashMap<String, ry_workspace::AttachmentSelection>>,
    package_known_vars: Arc<HashSet<String>>,
    namespaces: HashMap<String, SharedNamespacePool>,
    return_masked_packages: Arc<HashSet<String>>,
    file_search_paths: Arc<HashMap<String, crate::FileSearchPath>>,
    box_modules: Arc<crate::box_imports::BoxModules>,
}

#[derive(Clone)]
pub(crate) struct CollectedFile {
    pub(crate) fn_table: FnTable,
    pub(crate) return_slots: ReturnSlots,
    pub(crate) loaded: HashSet<String>,
    pub(crate) attachment_selections: HashMap<String, ry_workspace::AttachmentSelection>,
    pub(crate) attach_order: Vec<String>,
    pub(crate) eager_attachments: HashSet<String>,
}

/// A package namespace's share of the project-wide binding pools, built from
/// its `R/` files only. R builds a namespace from `R/`, while tests and
/// scripts run in their own environments, so neither their top-level
/// assignments nor their `<<-` writes bind names for package code.
#[derive(Default, PartialEq)]
struct NamespacePool {
    known_vars: HashSet<String>,
    superassigned: HashSet<String>,
    /// Whether any `R/` file in this package binds `return` (including via
    /// `for` binders, control tests, or `<<-`).
    masks_return: bool,
}

/// A namespace pool shared with pass-3 emitters: (known_vars, superassigned).
type SharedNamespacePool = (Arc<HashSet<String>>, Arc<HashSet<String>>);

/// Project-wide table facts that can change any file's diagnostics without
/// changing a function name or return slot, so a change re-emits every file.
#[derive(Default, PartialEq)]
struct TableSnapshot {
    /// Non-function bindings across files (RY010).
    known_vars: HashSet<String>,
    /// Per package, the bindings of its `R/` files only.
    namespaces: HashMap<String, NamespacePool>,
    /// Another file's registration, or literal binding, changes whether a
    /// method gets its dispatch bindings.
    registered_s3_methods: FxSet<String>,
    /// Project S3 method registrations `(generic, class) -> owner names`.
    /// Adding, removing, or remapping a registration changes dispatch
    /// resolution (R6 member guards, group-generic existence, RY050 checks).
    s3_methods: BTreeMap<(String, String), Vec<String>>,
    /// Project `length.<class>` methods whose body does not match
    /// `length(unclass(x))` (#701). Flipping one affects global `length(x) == 1`
    /// guards even in files that do not directly call the method.
    untrusted_length_methods: BTreeSet<String>,
    unrecorded_global_literals: FxSet<String>,
    /// A write-only edit can change which captured declaration is provable.
    capture_rebounds: FxSet<(String, usize, usize)>,
    /// Another file's top-level effects can remove a deferred call's
    /// related location.
    unproven_top_level: bool,
    /// Callable bindings without return slots affect call resolution.
    callable_vars: HashSet<String>,
    /// Generic metadata, S4 class definitions, and top-level S4 generators;
    /// S4 class edits travel here rather than in `members`.
    s4_inventory: crate::definitions::S4Inventory,
    s7_operators: crate::s7::S7OperatorsFingerprint,
    escaped_operator_names: bool,
    escaped_slot_names: bool,
    may_install_bindings: bool,
    /// Dynamic S3 registration or search-path attachment (`registerS3method`,
    /// `.S3method`, `attach`) can change arithmetic and member checks across
    /// files even when no R6/S4 classes exist.
    runtime_dispatch: bool,
    /// Lexical or dynamic bindings of arithmetic S3 method names
    /// (`Ops.formula`, `+.formula`, `assign("Ops.formula", ...)`) can silence
    /// environment/formula arithmetic checks across files.
    arithmetic_method_uses: bool,
    /// R6 closed generators, shared name uses/probes, and helper bindings
    /// that decide other files' R6 member and S4 slot checks.
    members: crate::collect::MemberFingerprint,
    /// Another file's `<<-` widens bindings read in function bodies.
    superassigned: HashSet<String>,
    /// Another file's global-frame write (including `for` binders and control
    /// tests) may mask bare `return(...)` (#1007).
    capture_writes_mask_return: bool,
}

impl TableSnapshot {
    fn of(table: &FnTable, namespaces: HashMap<String, NamespacePool>) -> Self {
        Self {
            known_vars: table.known_vars.clone(),
            namespaces,
            registered_s3_methods: table.registered_s3_methods.clone(),
            s3_methods: Self::s3_method_map(table),
            untrusted_length_methods: Self::untrusted_length_methods(table),
            unrecorded_global_literals: table.unrecorded_global_literals.clone(),
            capture_rebounds: table.rebound_after_capture.clone(),
            unproven_top_level: table.unproven_top_level,
            callable_vars: table.callable_vars.clone(),
            s4_inventory: table.functions.s4().clone(),
            s7_operators: table.s7_operators.fingerprint(),
            escaped_operator_names: table.has_escaped_operator_names,
            escaped_slot_names: table.has_escaped_slot_names,
            may_install_bindings: table.may_install_bindings,
            runtime_dispatch: table.r6.runtime_dispatch,
            arithmetic_method_uses: Self::has_arithmetic_method_uses(table),
            members: table.member_fingerprint(),
            superassigned: table.superassigned.clone(),
            capture_writes_mask_return: table.capture_writes.names.contains("return")
                || table.capture_writes.names.contains("`return`"),
        }
    }

    fn s3_method_map(table: &FnTable) -> BTreeMap<(String, String), Vec<String>> {
        let mut by_slot: HashMap<usize, Vec<String>> = HashMap::new();
        for (name, function) in table.functions.live() {
            by_slot
                .entry(function.return_slot)
                .or_default()
                .push(name.clone());
        }
        for owners in by_slot.values_mut() {
            owners.sort_unstable();
        }
        table
            .s3_methods
            .iter()
            .map(|(key, &slot)| (key.clone(), by_slot.get(&slot).cloned().unwrap_or_default()))
            .collect()
    }

    fn has_arithmetic_method_uses(table: &FnTable) -> bool {
        table.r6.uses.iter().any(|(name, uses)| {
            (uses.bindings > 0 || uses.dynamic_writes)
                && crate::infer::binop::is_arithmetic_method_name(name)
        })
    }

    fn untrusted_length_methods(table: &FnTable) -> BTreeSet<String> {
        let mut names: BTreeSet<String> = table
            .s3_methods
            .keys()
            .filter(|(generic, _)| generic == "length")
            .map(|(_, class)| format!("length.{class}"))
            .chain(
                table
                    .functions
                    .names()
                    .filter(|name| {
                        name.strip_prefix("length.")
                            .is_some_and(|class| !class.is_empty())
                    })
                    .cloned(),
            )
            .collect();
        names.retain(|name| {
            let Some(function) = table.functions.live_named(name) else {
                return true;
            };
            !crate::infer::binop::body_is_storage_length(function)
        });
        names
    }
}

impl Project {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the project's complete adopted/candidate record set. An
    /// annotation-only edit changes this input even when R ASTs and inferred
    /// returns are identical, so every file is re-emitted on the next warm
    /// check. Reinstalling identical records is a no-op.
    pub fn set_declaration_records(
        &mut self,
        records: Vec<ry_core::declarations::DeclarationRecord>,
    ) {
        if self.declarations.records() == records.as_slice() {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_declaration_records(records.clone());
        }
        self.declarations = Arc::new(DeclarationSet::new(records));
        self.declaration_findings.clear();
        self.clear_symbol_cache();
        self.dirty_paths
            .extend(self.files.iter().map(|(path, _)| path.clone()));
    }

    pub fn declaration_findings(&self) -> &[(String, Vec<DeclarationFinding>)] {
        &self.declaration_findings
    }

    /// Add a parsed file to the project. A file added later shadows
    /// same-named top-level definitions of earlier files.
    ///
    /// Two files may share a path, since a lossy display path can name
    /// distinct files: [`check`](Self::check) merges both, while the
    /// incremental caches key files by path.
    pub fn add_file(&mut self, path: String, file: SourceFile) {
        self.add_file_arc(path, Arc::new(file));
    }

    /// [`add_file`](Self::add_file) for a file already in an `Arc`.
    pub fn add_file_arc(&mut self, path: String, file: Arc<SourceFile>) {
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.add_file_arc(path.clone(), Arc::clone(&file));
        }
        self.dirty_paths.insert(path.clone());
        self.files.push((path, file));
        self.clear_symbol_cache();
        if self.script_entrypoint.is_some() {
            self.mark_all_dirty();
        }
    }

    /// Replace an existing parsed file while preserving project order, or
    /// append it when the path is new. Only that file's pass-1 cache entry is
    /// invalidated. `check_incremental` reuses every other file's collection.
    pub fn update_file(&mut self, path: String, file: Arc<SourceFile>) {
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.update_file(path.clone(), Arc::clone(&file));
        }
        if let Some(previous) = self.collected_files.remove(&path) {
            self.invalidated_fns
                .extend(previous.fn_table.functions.names().cloned());
        }
        self.file_known_vars.remove(&path);
        self.dirty_paths.insert(path.clone());
        self.clear_symbol_cache();
        if let Some((_, existing)) = self
            .files
            .iter_mut()
            .find(|(existing_path, _)| existing_path == &path)
        {
            *existing = file;
        } else {
            self.files.push((path, file));
        }
        // A module or sourced script can supply bindings to unchanged callers.
        if self.script_entrypoint.is_some() || self.has_box_imports() {
            self.mark_all_dirty();
        }
    }

    /// Reinstall the project's files in the order given by `order`, so
    /// same-name shadowing follows `order` instead of insertion history.
    /// Paths missing from `order` sort after the listed ones. The caches
    /// key on name and path and cannot see a reorder, so a reorder that
    /// moves a file invalidates every name defined in more than one file,
    /// with its defining files. A reorder that moves nothing is a no-op.
    pub fn reorder_files(&mut self, order: &[String]) {
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.reorder_files(order);
        }
        let rank: HashMap<&str, usize> = order
            .iter()
            .enumerate()
            .map(|(index, path)| (path.as_str(), index))
            .collect();
        // A stable sort cannot change an order that already satisfies
        // the key, so one adjacent-inversion scan decides whether the
        // reorder is a no-op before the in-place sort borrows the list.
        let key = |path: &str| rank.get(path).copied().unwrap_or(usize::MAX);
        let moved = self
            .files
            .windows(2)
            .any(|pair| key(pair[0].0.as_str()) > key(pair[1].0.as_str()));
        self.files.sort_by_key(|(path, _)| key(path.as_str()));
        if !moved || self.collected_files.is_empty() {
            return;
        }
        self.reordered = true;
        self.clear_symbol_cache();
        // Only a name defined in more than one file can change its winner.
        // A name defined twice in one file resolves inside that file's
        // collection.
        let mut definers: HashMap<&str, usize> = HashMap::new();
        for collected in self.collected_files.values() {
            for name in collected.fn_table.functions.names() {
                *definers.entry(name).or_insert(0) += 1;
            }
        }
        let shadowed: HashSet<&str> = definers
            .into_iter()
            .filter_map(|(name, count)| (count > 1).then_some(name))
            .collect();
        if shadowed.is_empty() {
            return;
        }
        for (path, collected) in &self.collected_files {
            if collected
                .fn_table
                .functions
                .names()
                .any(|name| shadowed.contains(name.as_str()))
            {
                self.dirty_paths.insert(path.clone());
            }
        }
        for name in shadowed {
            self.invalidated_fns.insert(name.to_string());
        }
    }

    /// Remove a file and its cached pass-1 collection from the project.
    pub fn remove_file(&mut self, path: &str) {
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.remove_file(path);
        }
        self.files.retain(|(existing, _)| existing != path);
        if let Some(previous) = self.collected_files.remove(path) {
            self.invalidated_fns
                .extend(previous.fn_table.functions.names().cloned());
        }
        self.file_known_vars.remove(path);
        self.file_read_fns.remove(path);
        // Removing a file changes the shared table and pooled known_vars,
        // so every remaining file re-emits.
        self.mark_all_dirty();
    }

    /// Declare the project's loaded packages (from `ry.toml`'s `packages`
    /// key). Reinstalling the set already in `declared_loaded` is a no-op.
    pub fn set_loaded(&mut self, loaded: std::collections::HashSet<String>) {
        if self.declared_loaded == loaded {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_loaded(loaded.clone());
        }
        self.declared_loaded = loaded.clone();
        self.loaded = loaded;
        self.mark_all_dirty();
    }

    pub fn set_loaded_selections(
        &mut self,
        selections: HashMap<String, ry_workspace::AttachmentSelection>,
    ) {
        if self.declared_loaded_selections == selections {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_loaded_selections(selections.clone());
        }
        self.declared_loaded_selections = selections.clone();
        self.loaded_selections = selections;
        self.mark_all_dirty();
    }

    pub fn set_bare_loaded(&mut self, loaded: HashMap<String, HashSet<String>>) {
        if self.bare_loaded == loaded {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_bare_loaded(loaded.clone());
        }
        self.bare_loaded = loaded;
        self.mark_all_dirty();
    }

    fn has_box_imports(&self) -> bool {
        self.files
            .iter()
            .any(|(_, file)| crate::box_imports::has_box_use(file))
    }

    /// Enable or disable isolated script-entrypoint mode for non-package
    /// scripts (#586). Passing the same options again is a no-op; changing
    /// them clears cached state and marks all files dirty.
    pub fn set_script_entrypoint(&mut self, options: Option<crate::ScriptEntrypointOptions>) {
        if self.script_entrypoint == options {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_script_entrypoint(options.clone());
        }
        self.script_entrypoint = options;
        self.script_entrypoint_reports.clear();
        self.script_source_cache = None;
        self.clear_symbol_cache();
        self.collected_files.clear();
        self.mark_all_dirty();
    }

    /// The [`crate::ScriptEntrypointReport`] from the last check for `path`,
    /// when checked in script-entrypoint mode.
    pub fn script_entrypoint_report(&self, path: &str) -> Option<&crate::ScriptEntrypointReport> {
        self.script_entrypoint_reports.get(path)
    }

    /// Unique resolved target paths referenced by literal `source()` events in
    /// the last script-entrypoint check.
    pub fn script_sourced_paths(&self) -> Vec<std::path::PathBuf> {
        let mut seen = BTreeSet::new();
        for report in self.script_entrypoint_reports.values() {
            for event in &report.events {
                if let Some(target) = &event.target_path {
                    seen.insert(
                        ry_config::scoped_path_identity(target).unwrap_or_else(|| target.clone()),
                    );
                }
            }
        }
        seen.into_iter().collect()
    }

    /// Drop the cached script source graph and mark every file dirty so the
    /// next check re-reads sourced dependencies from disk.
    pub fn invalidate_script_sources(&mut self) {
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.invalidate_script_sources();
        }
        self.script_source_cache = None;
        self.clear_symbol_cache();
        if self.script_entrypoint.is_some() {
            self.mark_all_dirty();
        }
    }

    fn path_overlay_map(&self) -> HashMap<std::path::PathBuf, Option<Arc<SourceFile>>> {
        let mut sources = HashMap::new();
        for path in &self.open_buffer_paths {
            if let Some(identity) = crate::box_imports::path_identity(Path::new(path)) {
                sources.insert(identity, None);
            }
        }
        for (path, file) in &self.files {
            let native = file.native_path.as_deref().unwrap_or(Path::new(path));
            if let Some(identity) = crate::box_imports::path_identity(native) {
                sources.insert(identity, Some(Arc::clone(file)));
            }
        }
        sources
    }

    fn build_script_sources(&self) -> Arc<crate::script_entrypoint::ScriptSources> {
        Arc::new(self.path_overlay_map())
    }

    fn build_script_checker(
        &self,
        path: &str,
        box_modules: Arc<crate::box_imports::BoxModules>,
    ) -> Checker {
        let mut checker = Checker::new(path);
        checker.set_shared_declarations(Arc::clone(&self.declarations));
        checker.set_box_modules(box_modules);
        let bare = self
            .bare_loaded
            .get(path)
            .cloned()
            .unwrap_or_else(|| self.declared_loaded.clone());
        checker.set_bare_loaded(bare.clone());
        checker.set_loaded(bare);
        checker.set_shared_loaded_selections(Arc::new(self.declared_loaded_selections.clone()));
        checker.set_bare_selections(Arc::new(self.declared_loaded_selections.clone()));
        checker.set_user_stubs(Arc::clone(&self.user_stubs));
        checker.set_external_bindings(
            self.external_bindings
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        checker.set_package_facts(self.package_facts.get(path).cloned().unwrap_or_default());
        checker.set_imported_from(self.imported_from.get(path).cloned().unwrap_or_default());
        checker.set_external_s3_methods(
            self.external_s3_methods
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        checker.set_external_s3_method_functions(
            self.external_s3_method_functions
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        checker.set_load_bindings(self.load_bindings.get(path).cloned().unwrap_or_default());
        checker
    }

    fn script_sources_and_graph(
        &mut self,
        options: &crate::ScriptEntrypointOptions,
    ) -> (
        Arc<crate::script_entrypoint::ScriptSources>,
        Arc<crate::script_entrypoint::ScriptSourceGraph>,
    ) {
        if let Some((sources, graph)) = &self.script_source_cache {
            return (Arc::clone(sources), Arc::clone(graph));
        }
        let sources = self.build_script_sources();
        let mut formals_probe = Checker::new("__script_source_graph__");
        formals_probe.set_user_stubs(Arc::clone(&self.user_stubs));
        let source_formals = formals_probe.source_formals();
        let graph = Arc::new(crate::script_entrypoint::ScriptSourceGraph::build(
            options,
            &sources,
            &source_formals,
        ));
        self.script_source_cache = Some((Arc::clone(&sources), Arc::clone(&graph)));
        (sources, graph)
    }

    fn select_emit_indices(
        &self,
        should_emit: impl Fn(&str) -> bool,
    ) -> (Vec<usize>, HashSet<String>) {
        let emit_indices: Vec<usize> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, (path, _))| {
                let wanted =
                    self.capture_references || self.capture_opacity || should_emit(path.as_str());
                wanted
                    && self
                        .audit_emit_filter
                        .as_ref()
                        .is_none_or(|filter| filter.contains(path.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        let next_audit_stale_paths: HashSet<String> = match &self.audit_emit_filter {
            Some(filter) => self
                .files
                .iter()
                .filter(|(path, _)| should_emit(path.as_str()) && !filter.contains(path.as_str()))
                .map(|(path, _)| path.clone())
                .collect(),
            None => HashSet::new(),
        };
        (emit_indices, next_audit_stale_paths)
    }

    fn harvest_captures<'a>(&mut self, emissions: impl IntoIterator<Item = &'a mut FileEmission>) {
        if !(self.capture_scopes || self.capture_opacity || self.capture_references) {
            return;
        }
        let mut scopes = Vec::new();
        let mut opacity = Vec::new();
        let mut references = Vec::new();
        for emission in emissions {
            if self.capture_scopes {
                scopes.push((emission.path.clone(), std::mem::take(&mut emission.scopes)));
            }
            if self.capture_opacity
                && let Some(op) = emission.opacity.take()
            {
                opacity.push((emission.path.clone(), op));
            }
            if self.capture_references {
                references.push((
                    emission.path.clone(),
                    std::mem::take(&mut emission.references),
                ));
            }
        }
        if self.capture_scopes {
            self.scope_records = scopes;
        }
        if self.capture_opacity {
            self.opacity = opacity;
        }
        if self.capture_references {
            self.reference_facts = references;
        }
    }

    fn merge_emitted_files(
        &mut self,
        emitted: Vec<FileEmission>,
    ) -> Vec<(String, Vec<Diagnostic>)> {
        // Files outside the emit set reuse their previous results, looked
        // up by path: repeated linear scans would make an unchanged project
        // check quadratic in its file count. A path added twice shares one
        // cache entry, so its second copy falls back to empty results.
        let mut cached_diagnostics: HashMap<_, _> =
            std::mem::take(&mut self.diagnostics).into_iter().collect();
        let mut cached_findings: HashMap<_, _> = std::mem::take(&mut self.declaration_findings)
            .into_iter()
            .collect();
        // `emitted` follows `emit_indices`, which is in file order.
        let mut emitted = emitted.into_iter().peekable();
        let (result, declaration_findings): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .enumerate()
            .map(|(index, (path, _))| {
                let (diagnostics, findings) =
                    match emitted.next_if(|emission| emission.index == index) {
                        Some(emission) => (emission.diagnostics, emission.declaration_findings),
                        None => (
                            cached_diagnostics.remove(path).unwrap_or_default(),
                            cached_findings.remove(path).unwrap_or_default(),
                        ),
                    };
                ((path.clone(), diagnostics), (path.clone(), findings))
            })
            .unzip();
        self.declaration_findings = declaration_findings;
        result
    }

    fn check_script_entrypoints(
        &mut self,
        options: crate::ScriptEntrypointOptions,
    ) -> Vec<(String, Vec<Diagnostic>)> {
        let (sources, graph) = self.script_sources_and_graph(&options);
        let box_modules = self.build_box_modules();
        let (emit_indices, next_audit_stale_paths) = self.select_emit_indices(|path| {
            self.dirty_paths.contains(path) || self.audit_stale_paths.contains(path)
        });
        self.emit_count = emit_indices.len();
        let capture_scopes = self.capture_scopes;
        let capture_references = self.capture_references;
        let capture_opacity = self.capture_opacity;

        let mut per_file: Vec<(FileEmission, crate::ScriptEntrypointReport)> = emit_indices
            .par_iter()
            .map(|&i| {
                let (path, file) = &self.files[i];
                let mut checker = self.build_script_checker(path, Arc::clone(&box_modules));
                if capture_scopes {
                    checker.enable_scope_capture();
                }
                if capture_references {
                    checker.enable_reference_capture();
                }
                if capture_opacity {
                    checker.enable_opacity_capture();
                }
                let (_, report) = checker.emit_script_entrypoint(
                    file,
                    &options,
                    Arc::clone(&sources),
                    Some(Arc::clone(&graph)),
                );
                let scopes = checker.take_scope_records();
                let references = checker.take_reference_facts();
                let opacity = checker.take_opacity(&file.stmts);
                (
                    FileEmission {
                        index: i,
                        path: path.clone(),
                        diagnostics: checker.take_diagnostics(),
                        declaration_findings: checker.take_declaration_findings(),
                        scopes,
                        references,
                        opacity,
                        read_fns: HashSet::new(),
                    },
                    report,
                )
            })
            .collect();

        self.harvest_captures(per_file.iter_mut().map(|(emission, _)| emission));

        let mut cached_reports = std::mem::take(&mut self.script_entrypoint_reports);
        let mut emitted_reports: HashMap<usize, crate::ScriptEntrypointReport> =
            HashMap::with_capacity(per_file.len());
        let mut emissions = Vec::with_capacity(per_file.len());
        for (emission, report) in per_file {
            emitted_reports.insert(emission.index, report);
            emissions.push(emission);
        }
        let mut next_reports = HashMap::with_capacity(self.files.len());
        for (index, (path, _)) in self.files.iter().enumerate() {
            if let Some(report) = emitted_reports
                .remove(&index)
                .or_else(|| cached_reports.remove(path))
            {
                next_reports.insert(path.clone(), report);
            }
        }
        let result = self.merge_emitted_files(emissions);
        self.script_entrypoint_reports = next_reports;
        self.has_prev_emit = true;
        self.dirty_paths.clear();
        self.audit_stale_paths = next_audit_stale_paths;
        self.invalidated_fns.clear();
        self.reordered = false;
        self.diagnostics = result.clone();
        result
    }

    /// Record the paths open in an editor (`open_buffer_paths`).
    pub fn set_open_buffer_paths(&mut self, paths: HashSet<String>) {
        if self.open_buffer_paths != paths {
            if let Some(audit) = self.audit_twin.as_deref_mut() {
                audit.set_open_buffer_paths(paths.clone());
            }
            self.open_buffer_paths = paths;
            if self.script_entrypoint.is_some() || self.has_box_imports() {
                self.mark_all_dirty();
            }
        }
    }

    fn clear_symbol_cache(&mut self) {
        self.last_symbol_sources.clear();
        self.symbol_facts_cache.clear();
        self.cached_project_symbols = None;
    }

    /// Mark every file dirty so the next incremental check re-emits all.
    fn mark_all_dirty(&mut self) {
        self.script_source_cache = None;
        self.clear_symbol_cache();
        let paths: Vec<String> = self.files.iter().map(|(p, _)| p.clone()).collect();
        for p in paths {
            self.dirty_paths.insert(p);
        }
    }

    /// Opt this project into snapshotting every file's lexical scopes
    /// during the next check. The records replace those of the previous
    /// emission and are read back with
    /// [`take_scope_records`](Self::take_scope_records).
    pub fn enable_scope_capture(&mut self) {
        self.capture_scopes = true;
        self.scope_records.clear();
    }

    /// Take the scope records captured by the most recent check. Empty
    /// unless [`enable_scope_capture`](Self::enable_scope_capture) was
    /// called before it.
    pub fn take_scope_records(&mut self) -> Vec<(String, Vec<crate::ScopeRecord>)> {
        std::mem::take(&mut self.scope_records)
    }

    /// Capture reference facts for every file on each subsequent check.
    /// This bypasses the diagnostic cache so the snapshot is complete.
    pub fn enable_reference_capture(&mut self) {
        self.capture_references = true;
        self.reference_facts.clear();
    }

    /// Capture opacity statistics for every file on each subsequent check.
    /// Like reference capture, this bypasses the diagnostic cache.
    pub fn enable_opacity_capture(&mut self) {
        self.capture_opacity = true;
        self.opacity.clear();
    }

    /// Take the opacity statistics from the most recent check, in file order.
    pub fn take_opacity(&mut self) -> Vec<(String, crate::FileOpacity)> {
        std::mem::take(&mut self.opacity)
    }

    /// Take the reference facts from the most recent check.
    pub fn take_reference_facts(&mut self) -> Vec<(String, crate::ReferenceFacts)> {
        std::mem::take(&mut self.reference_facts)
    }

    /// Install runtime package stubs. User packages, including `base`,
    /// replace same-named embedded packages wholesale. Installing the same
    /// `Arc` again is a no-op. A different set clears every cache.
    pub fn set_user_stubs(&mut self, stubs: Arc<BTreeMap<String, Typeshed>>) {
        if Arc::ptr_eq(&self.configured_stubs, &stubs) {
            return;
        }
        self.configured_stubs = stubs;
        self.refresh_stubs();
    }

    /// Distrust the types of these embedded packages' stubs: their
    /// installed release drifted from the audited one (#811). Each keeps
    /// its names and formals (see [`Typeshed::degraded`]); a package with a
    /// user stub keeps that stub. The same set again is a no-op.
    pub fn set_degraded_stubs(&mut self, packages: BTreeSet<String>) {
        if self.degraded_stubs == packages {
            return;
        }
        self.degraded_stubs = packages;
        self.refresh_stubs();
    }

    /// Require embedded stub type claims to carry at least `min_tier`
    /// provenance (#994). Entries or individual claims below the threshold
    /// degrade via [`Typeshed::degraded_below_trust`], including `base`; a
    /// package with a user stub keeps that stub. `None` trusts every embedded
    /// stub (the default).
    pub fn set_typeshed_trust(&mut self, min_tier: Option<ry_typeshed::ProvenanceTier>) {
        if self.typeshed_trust == min_tier {
            return;
        }
        self.typeshed_trust = min_tier;
        self.refresh_stubs();
    }

    /// Rebuild the effective stubs and clear every cache.
    fn refresh_stubs(&mut self) {
        self.degraded_use = Arc::new(AtomicBool::new(false));
        self.audit_twin = None;
        self.user_stubs = if self.degraded_stubs.is_empty() && self.typeshed_trust.is_none() {
            Arc::clone(&self.configured_stubs)
        } else {
            let mut stubs = (*self.configured_stubs).clone();
            for package in &self.degraded_stubs {
                if stubs.contains_key(package) {
                    continue;
                }
                let embedded = if package == "base" {
                    ry_typeshed::load_base_cached().ok()
                } else {
                    ry_typeshed::load_package(package)
                };
                if let Some(embedded) = embedded {
                    stubs.insert(package.clone(), embedded.degraded(&self.degraded_use));
                }
            }
            if let Some(min_tier) = self.typeshed_trust {
                if !stubs.contains_key("base")
                    && let Ok(embedded) = ry_typeshed::load_base_cached()
                    && let Some(degraded) =
                        embedded.degraded_below_trust(min_tier, &self.degraded_use)
                {
                    stubs.insert("base".to_string(), degraded);
                }
                for package in ry_typeshed::known_packages() {
                    if stubs.contains_key(package) {
                        continue;
                    }
                    if let Some(embedded) = ry_typeshed::load_package(package)
                        && let Some(degraded) =
                            embedded.degraded_below_trust(min_tier, &self.degraded_use)
                    {
                        stubs.insert(package.to_string(), degraded);
                    }
                }
            }
            Arc::new(stubs)
        };
        self.collected_files.clear();
        self.mark_all_dirty();
    }

    /// Declare per-file names provided by project metadata, such as
    /// `NAMESPACE`'s `importFrom()` directives. Per-file scoping prevents an
    /// import in one checked package from leaking into an unrelated package.
    pub fn set_external_bindings(&mut self, bindings: HashMap<String, HashSet<String>>) {
        if self.external_bindings == bindings {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_external_bindings(bindings.clone());
        }
        self.external_bindings = bindings;
        self.collected_files.clear();
        self.mark_all_dirty();
    }

    pub fn set_package_facts(&mut self, facts: HashMap<String, ry_workspace::PackageFacts>) {
        if self.package_facts == facts {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_package_facts(facts.clone());
        }
        self.package_facts = facts;
        self.collected_files.clear();
        self.mark_all_dirty();
    }

    pub fn set_imported_from(&mut self, imports: HashMap<String, HashMap<String, String>>) {
        if self.imported_from == imports {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_imported_from(imports.clone());
        }
        self.imported_from = imports;
        self.collected_files.clear();
        self.mark_all_dirty();
    }

    pub fn set_external_s3_methods(&mut self, methods: HashMap<String, HashSet<(String, String)>>) {
        if self.external_s3_methods == methods {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_external_s3_methods(methods.clone());
        }
        self.external_s3_methods = methods;
        self.mark_all_dirty();
    }

    pub fn set_external_s3_method_functions(
        &mut self,
        functions: HashMap<String, HashMap<(String, String), String>>,
    ) {
        if self.external_s3_method_functions == functions {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_external_s3_method_functions(functions.clone());
        }
        self.external_s3_method_functions = functions;
        self.mark_all_dirty();
    }

    fn ensure_tables_current(&mut self) {
        let current = self.has_prev_emit
            && !self.reordered
            && self.dirty_paths.is_empty()
            && self
                .files
                .iter()
                .all(|(path, _)| self.collected_files.contains_key(path));
        if !current {
            // Only the tables matter here, so skip the drift cross-check.
            let _ = self.check_incremental_effective();
        }
    }

    fn take_shared_emitter_context(
        &mut self,
        tables: Option<&TableSnapshot>,
        box_modules: Arc<crate::box_imports::BoxModules>,
    ) -> SharedEmitterContext {
        let file_search_paths = self.build_file_search_paths();
        let snapshot = tables.unwrap_or(&self.prev_tables);
        let namespaces: HashMap<String, SharedNamespacePool> = snapshot
            .namespaces
            .iter()
            .map(|(package, pool)| {
                let shared = (
                    Arc::new(pool.known_vars.clone()),
                    Arc::new(pool.superassigned.clone()),
                );
                (package.clone(), shared)
            })
            .collect();
        let return_masked_packages: Arc<HashSet<String>> = Arc::new(
            snapshot
                .namespaces
                .iter()
                .filter(|(_, pool)| pool.masks_return)
                .map(|(package, _)| package.clone())
                .collect(),
        );
        let fn_table = Arc::new(std::mem::take(&mut self.fn_table));
        let package_known_vars = Arc::new(fn_table.known_vars.clone());
        let return_slots = Arc::new(std::mem::take(&mut self.return_slots));
        let loaded = Arc::new(std::mem::take(&mut self.loaded));
        let loaded_selections = Arc::new(std::mem::take(&mut self.loaded_selections));
        SharedEmitterContext {
            fn_table,
            return_slots,
            loaded,
            loaded_selections,
            package_known_vars,
            namespaces,
            return_masked_packages,
            file_search_paths,
            box_modules,
        }
    }

    fn restore_shared_emitter_context(&mut self, ctx: SharedEmitterContext) {
        // Every emitter is dropped, so `unwrap_or_clone` does not clone.
        self.fn_table = Arc::unwrap_or_clone(ctx.fn_table);
        self.return_slots = Arc::unwrap_or_clone(ctx.return_slots);
        self.loaded = Arc::unwrap_or_clone(ctx.loaded);
        self.loaded_selections = Arc::unwrap_or_clone(ctx.loaded_selections);
    }

    fn build_shared_emitter(&self, path: &str, ctx: &SharedEmitterContext) -> Checker {
        let mut emitter = Checker::with_shared_tables(
            path,
            Arc::clone(&ctx.fn_table),
            Arc::clone(&ctx.return_slots),
        );
        emitter.set_shared_declarations(Arc::clone(&self.declarations));
        let namespace = self
            .source_package(path)
            .and_then(|package| ctx.namespaces.get(package));
        emitter.set_shared_known_vars(Arc::clone(
            namespace.map_or(&ctx.package_known_vars, |(known_vars, _)| known_vars),
        ));
        emitter.set_namespace_superassigned(
            namespace.map(|(_, superassigned)| Arc::clone(superassigned)),
        );
        emitter.set_return_masked_packages(Arc::clone(&ctx.return_masked_packages));
        emitter.set_shared_loaded(Arc::clone(&ctx.loaded));
        emitter.set_shared_loaded_selections(Arc::clone(&ctx.loaded_selections));
        if let Some(bare) = self.bare_loaded.get(path) {
            emitter.set_bare_loaded(bare.clone());
        } else {
            // Direct Project users only have the declared set;
            // CLI installs precise per-file paths above.
            emitter.set_bare_loaded(ctx.loaded.as_ref().clone());
            emitter.set_bare_selections(Arc::clone(&ctx.loaded_selections));
        }
        emitter.set_user_stubs(Arc::clone(&self.user_stubs));
        emitter.set_box_modules(Arc::clone(&ctx.box_modules));
        emitter.set_external_bindings(
            self.external_bindings
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        emitter.set_package_facts(self.package_facts.get(path).cloned().unwrap_or_default());
        emitter.set_imported_from(self.imported_from.get(path).cloned().unwrap_or_default());
        emitter.set_file_search_paths(Arc::clone(&ctx.file_search_paths));
        emitter.set_external_s3_methods(
            self.external_s3_methods
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        emitter.set_external_s3_method_functions(
            self.external_s3_method_functions
                .get(path)
                .cloned()
                .unwrap_or_default(),
        );
        emitter.set_load_bindings(self.load_bindings.get(path).cloned().unwrap_or_default());
        emitter
    }

    /// Run `walk` over each file path in `target_indices` with shared refined
    /// project tables and workspace context, keeping panic safety via
    /// `has_prev_emit`.
    fn run_with_shared_emitters<T: Send>(
        &mut self,
        target_indices: &[usize],
        walk: impl Fn(&mut Checker, &SourceFile) -> T + Sync,
    ) -> Vec<(String, T)> {
        let box_modules = self.build_box_modules();
        // The tables are taken out for the walk. If it unwinds, a cleared
        // `has_prev_emit` makes the next call run a full check, which
        // rebuilds them, instead of trusting the empty ones.
        self.has_prev_emit = false;
        let ctx = self.take_shared_emitter_context(None, box_modules);

        let results: Vec<(String, T)> = target_indices
            .par_iter()
            .map(|&index| {
                let (path, file) = &self.files[index];
                let mut emitter = self.build_shared_emitter(path, &ctx);
                let out = walk(&mut emitter, file);
                drop(emitter);
                (path.clone(), out)
            })
            .collect();

        self.restore_shared_emitter_context(ctx);
        self.has_prev_emit = true;
        results
    }

    fn build_project_symbols(&mut self) -> Arc<crate::symbols::ProjectSymbols> {
        if let Some(cached) = &self.cached_project_symbols {
            return Arc::clone(cached);
        }
        let symbols = Arc::new(crate::symbols::ProjectSymbols::from_files(
            &self.files,
            |path| self.source_package(path),
        ));
        self.cached_project_symbols = Some(Arc::clone(&symbols));
        symbols
    }

    fn source_file_ref(&self, path: &str) -> Option<&Arc<SourceFile>> {
        if let Some((_, file)) = self.files.iter().find(|(p, _)| p == path) {
            return Some(file);
        }
        if let Some(file) = self.last_symbol_sources.get(path) {
            return Some(file);
        }
        if let Some((sources, graph)) = &self.script_source_cache {
            if let Some(identity) = ry_config::scoped_path_identity(Path::new(path))
                && let Some(Some(file)) = sources.get(&identity)
            {
                return Some(file);
            }
            if let Some(file) = graph.disk_file_for(path) {
                return Some(file);
            }
        }
        None
    }

    /// Return the exact parsed source file snapshot for `path` from the current
    /// project snapshot (`self.files`, cached symbol query sourced snapshots, or
    /// the cached `ScriptSourceGraph::parsed_disk`), avoiding both disk re-reads
    /// and source string clones.
    pub fn source_file_for(&self, path: &str) -> Option<Arc<SourceFile>> {
        self.source_file_ref(path).map(Arc::clone)
    }

    /// Return the exact source text for `path` from the current project
    /// snapshot (`self.files`, cached symbol query sourced snapshots, or
    /// the cached `ScriptSourceGraph::parsed_disk`), avoiding disk
    /// re-reads during LSP range conversion.
    pub fn source_text_for(&self, path: &str) -> Option<&str> {
        self.source_file_ref(path).map(|file| file.source.as_str())
    }

    /// Capture resolved symbol navigation facts (definitions and references)
    /// for a single file in the project, reusing cached facts until the next
    /// project mutation.
    pub fn symbol_facts_for(&mut self, target_path: &str) -> crate::FileSymbolFacts {
        if let Some(cached) = self.symbol_facts_cache.get(target_path) {
            return cached.clone();
        }
        if let Some(options) = self.script_entrypoint.clone() {
            let Some((_, file)) = self.files.iter().find(|(p, _)| p == target_path) else {
                return crate::FileSymbolFacts::default();
            };
            let file = Arc::clone(file);
            let (sources, graph) = self.script_sources_and_graph(&options);
            let box_modules = self.build_box_modules();
            let mut checker = self.build_script_checker(target_path, box_modules);
            checker.enable_symbol_capture(Arc::new(crate::symbols::ProjectSymbols::default()));
            let _ = checker.emit_script_entrypoint(&file, &options, sources, Some(graph));
            let (facts, sourced_files) = checker.take_symbol_facts();
            self.last_symbol_sources.extend(sourced_files);
            self.symbol_facts_cache
                .insert(target_path.to_string(), facts.clone());
            return facts;
        }
        if !self.files.iter().any(|(p, _)| p == target_path) {
            return crate::FileSymbolFacts::default();
        }
        self.ensure_tables_current();
        let Some(index) = self.files.iter().position(|(p, _)| p == target_path) else {
            return crate::FileSymbolFacts::default();
        };
        let project_symbols = self.build_project_symbols();
        let facts = self
            .run_with_shared_emitters(&[index], |emitter, file| {
                emitter.enable_symbol_capture(Arc::clone(&project_symbols));
                emitter.emit_diagnostics(file);
                emitter.take_symbol_facts().0
            })
            .into_iter()
            .next()
            .map(|(_, facts)| facts)
            .unwrap_or_default();
        self.symbol_facts_cache
            .insert(target_path.to_string(), facts.clone());
        facts
    }

    /// Resolve the definition location of the symbol at `(path, byte_offset)`
    /// using the checker's resolved symbol identity. Returns `None` for
    /// dynamic, external, NSE, or unresolved sites.
    pub fn goto_definition(
        &mut self,
        path: &str,
        byte_offset: usize,
    ) -> Option<crate::SymbolLocation> {
        let facts = self.symbol_facts_for(path);
        let id = facts.symbol_at(byte_offset)?;
        Some(crate::SymbolLocation::new(
            id.path.clone(),
            id.definition_span,
        ))
    }

    /// Find all resolved references to the symbol at `(path, byte_offset)`
    /// across the project group (or across `source()`-connected scripts in
    /// script-entrypoint mode), sorted deterministically and deduplicated.
    pub fn find_references(
        &mut self,
        path: &str,
        byte_offset: usize,
        include_declaration: bool,
    ) -> Vec<crate::SymbolLocation> {
        let target_facts = self.symbol_facts_for(path);
        let Some(target_id) = target_facts.symbol_at(byte_offset).cloned() else {
            return Vec::new();
        };

        let mut locations = Vec::new();
        if include_declaration {
            locations.push(crate::SymbolLocation::new(
                target_id.path.clone(),
                target_id.definition_span,
            ));
        }

        let is_local_only = !target_facts.is_top_level(&target_id);
        let all_facts: Vec<(String, crate::FileSymbolFacts)> = if is_local_only {
            vec![(path.to_string(), target_facts)]
        } else if let Some(options) = self.script_entrypoint.clone() {
            let (sources, graph) = self.script_sources_and_graph(&options);
            let box_modules = self.build_box_modules();
            // Include both registered files and disk-sourced snapshots loaded
            // through `source()` so references inside unopened disk helpers are
            // found while unrelated scripts stay excluded.
            let mut candidate_paths: Vec<String> = Vec::new();
            let mut candidates: Vec<(String, Arc<SourceFile>)> = Vec::new();
            let mut seen_paths: HashSet<String> = HashSet::new();
            for (file_path, file) in &self.files {
                if seen_paths.insert(file_path.clone()) {
                    candidate_paths.push(file_path.clone());
                    candidates.push((file_path.clone(), Arc::clone(file)));
                }
            }
            for (file_path, file) in &self.last_symbol_sources {
                if seen_paths.insert(file_path.clone()) {
                    candidate_paths.push(file_path.clone());
                    candidates.push((file_path.clone(), Arc::clone(file)));
                }
            }
            for file in graph.parsed_disk_files() {
                if seen_paths.insert(file.path.clone()) {
                    candidate_paths.push(file.path.clone());
                    candidates.push((file.path.clone(), Arc::clone(file)));
                }
            }
            let missing: Vec<(String, Arc<SourceFile>)> = candidates
                .into_iter()
                .filter(|(file_path, _)| !self.symbol_facts_cache.contains_key(file_path))
                .collect();
            let computed: Vec<(
                String,
                crate::FileSymbolFacts,
                HashMap<String, Arc<SourceFile>>,
            )> = missing
                .par_iter()
                .map(|(file_path, file)| {
                    let mut checker =
                        self.build_script_checker(file_path, Arc::clone(&box_modules));
                    checker
                        .enable_symbol_capture(Arc::new(crate::symbols::ProjectSymbols::default()));
                    let _ = checker.emit_script_entrypoint(
                        file,
                        &options,
                        Arc::clone(&sources),
                        Some(Arc::clone(&graph)),
                    );
                    let (facts, sourced) = checker.take_symbol_facts();
                    (file_path.clone(), facts, sourced)
                })
                .collect();
            for (file_path, facts, sourced) in computed {
                self.last_symbol_sources.extend(sourced);
                self.symbol_facts_cache.insert(file_path, facts);
            }
            candidate_paths
                .into_iter()
                .filter_map(|file_path| {
                    let facts = self.symbol_facts_cache.get(&file_path)?.clone();
                    Some((file_path, facts))
                })
                .collect()
        } else {
            let missing_indices: Vec<usize> = self
                .files
                .iter()
                .enumerate()
                .filter(|(_, (file_path, _))| !self.symbol_facts_cache.contains_key(file_path))
                .map(|(idx, _)| idx)
                .collect();
            if !missing_indices.is_empty() {
                let project_symbols = self.build_project_symbols();
                let gathered = self.run_with_shared_emitters(&missing_indices, |emitter, file| {
                    emitter.enable_symbol_capture(Arc::clone(&project_symbols));
                    emitter.emit_diagnostics(file);
                    emitter.take_symbol_facts().0
                });
                for (file_path, facts) in gathered {
                    self.symbol_facts_cache.insert(file_path, facts);
                }
            }
            self.files
                .iter()
                .filter_map(|(file_path, _)| {
                    let facts = self.symbol_facts_cache.get(file_path)?.clone();
                    Some((file_path.clone(), facts))
                })
                .collect()
        };

        for (file_path, facts) in all_facts {
            for reference in facts.references {
                if reference.target == target_id {
                    locations.push(crate::SymbolLocation::new(
                        file_path.clone(),
                        reference.span,
                    ));
                }
            }
        }

        locations.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
        locations.dedup();
        locations
    }

    /// Editor facts for one file (assignment-site types and per-use facts)
    /// using the project's full cross-file `FnTable`, `ReturnSlots`, and
    /// workspace context (#930). Brings the Pass 1 and Pass 2 tables
    /// current with [`Self::check_incremental`] unless the last check left
    /// nothing to redo, then runs a single capturing pass over `target_path`.
    pub fn editor_facts_for(&mut self, target_path: &str) -> EditorFacts {
        if let Some(options) = self.script_entrypoint.clone() {
            if !self.files.iter().any(|(p, _)| p == target_path) {
                return EditorFacts::default();
            }
            let (sources, graph) = self.script_sources_and_graph(&options);
            let box_modules = self.build_box_modules();
            let Some((_, file)) = self.files.iter().find(|(p, _)| p == target_path) else {
                return EditorFacts::default();
            };
            let mut checker = self.build_script_checker(target_path, box_modules);
            checker.enable_assignment_capture();
            checker.enable_use_capture();
            let (_, report) = checker.emit_script_entrypoint(file, &options, sources, Some(graph));
            let _ = report;
            return EditorFacts {
                assignments: checker.take_assignment_types(),
                uses: checker.take_use_facts(),
            };
        }
        if !self.files.iter().any(|(p, _)| p == target_path) {
            return EditorFacts::default();
        }
        self.ensure_tables_current();
        let Some(index) = self.files.iter().position(|(p, _)| p == target_path) else {
            return EditorFacts::default();
        };
        self.run_with_shared_emitters(&[index], |emitter, file| {
            emitter.enable_assignment_capture();
            emitter.enable_use_capture();
            emitter.emit_diagnostics(file);
            EditorFacts {
                assignments: emitter.take_assignment_types(),
                uses: emitter.take_use_facts(),
            }
        })
        .into_iter()
        .next()
        .map(|(_, facts)| facts)
        .unwrap_or_default()
    }

    pub fn set_load_bindings(
        &mut self,
        bindings: HashMap<String, HashMap<usize, HashSet<String>>>,
    ) {
        if self.load_bindings == bindings {
            return;
        }
        if let Some(audit) = self.audit_twin.as_deref_mut() {
            audit.set_load_bindings(bindings.clone());
        }
        self.load_bindings = bindings;
        self.mark_all_dirty();
    }

    /// Run the three-pass check from scratch and return each file's
    /// diagnostics in input order. For edits, use
    /// [`update_file`](Self::update_file) and
    /// [`check_incremental`](Self::check_incremental) instead.
    pub fn check(&mut self) -> Vec<(String, Vec<Diagnostic>)> {
        let diagnostics = self.check_effective();
        self.keep_audited_findings(diagnostics)
    }

    /// Run the three-pass check for captured scope/reference/opacity facts
    /// without cross-checking diagnostics against audited stubs (#1011).
    pub fn check_facts(&mut self) {
        let _ = self.check_effective();
    }

    fn check_effective(&mut self) -> Vec<(String, Vec<Diagnostic>)> {
        // Discard every collection and refinement cache, so the shared path
        // below collects all files, refines everything, and emits every file.
        self.degraded_use.store(false, Ordering::Relaxed);
        self.audit_twin = None;
        self.audit_stale_paths.clear();
        self.script_source_cache = None;
        self.clear_symbol_cache();
        self.collected_files.clear();
        self.file_known_vars.clear();
        self.dirty_paths = self.files.iter().map(|(p, _)| p.clone()).collect();
        self.prev_loaded = None;
        self.prev_loaded_selections = None;
        self.has_prev_emit = false;
        self.prev_fn_returns.clear();
        self.file_read_fns.clear();
        self.refinement_dependencies.clear();
        self.prev_fn_signatures.clear();
        self.prev_tables = TableSnapshot::default();
        self.invalidated_fns.clear();
        if let Some(options) = self.script_entrypoint.clone() {
            return self.check_script_entrypoints(options);
        }
        // Merge every entry rather than one cached collection per path: a
        // lossy display path can name two distinct files.
        let collected = self.collect_uncached();
        let merged = self.merge_collected(collected.iter().map(|(_, collected)| collected));
        self.collected_files.extend(collected);
        self.install_and_emit(merged)
    }

    /// Check after one or more `update_file` calls, reusing pass-1
    /// collection for every unchanged file.
    pub fn check_incremental(&mut self) -> Vec<(String, Vec<Diagnostic>)> {
        let diagnostics = self.check_incremental_effective();
        self.keep_audited_findings(diagnostics)
    }

    fn check_incremental_effective(&mut self) -> Vec<(String, Vec<Diagnostic>)> {
        if let Some(options) = self.script_entrypoint.clone() {
            if !self.has_prev_emit {
                self.dirty_paths = self.files.iter().map(|(p, _)| p.clone()).collect();
            }
            return self.check_script_entrypoints(options);
        }
        let collected = self.collect_uncached();
        self.collected_files.extend(collected);
        let merged = self.merge_collected(self.cached_in_order());
        self.install_and_emit(merged)
    }
}
