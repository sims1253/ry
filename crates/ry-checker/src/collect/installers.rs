//! Target-frame summary for binding installers (`list2env`, `assign`, `load`,
//! `source`, `sys.source`, `eval`, `evalq`, `eval.parent`, ...) used to gate
//! R6 generator trust (#978).
//!
//! Instead of a project-wide boolean that turns off R6 checks whenever any
//! installer appears anywhere in the package, each installer call is classified
//! by the frame its target environment reaches:
//! - [`InstallerTarget::Fresh`]: `new.env()`, `list()`, `list2env(x)` without
//!   `envir` — cannot reach any existing frame.
//! - [`InstallerTarget::OwnFrame`]: `environment()`, or omitted `envir` when
//!   the installer defaults to its caller's frame.
//! - [`InstallerTarget::CallerFrame`]: `parent.frame()`, `sys.frame(-1)`,
//!   `eval.parent(..., n = 1)` — writes into the enclosing function's caller.
//! - [`InstallerTarget::GlobalEnv`] / [`InstallerTarget::Namespace`]:
//!   `globalenv()`, `.GlobalEnv`, `topenv()`, `asNamespace(...)` — reaches the
//!   top-level / package namespace frame.
//! - [`InstallerTarget::AnyFrame`]: unknown target, `eval(parse(...))`, or an
//!   installer referenced as a value — conservatively disables R6 trust.

use super::r6::R6NameUses;
use super::*;

mod classify;
mod scanner;
#[cfg(test)]
mod tests;

use classify::*;
use scanner::InstallerScanner;
/// Which frame(s) a binding installer call or environment accessor may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InstallerTarget {
    /// Fresh environment/list (`new.env()`, `list()`, `list2env(x)` without `envir`).
    Fresh,
    /// Current evaluation frame (`environment()`, omitted `envir` for own-frame installers).
    OwnFrame,
    /// Immediate caller's frame (`parent.frame()`, `parent.frame(1)`, `sys.frame(-1)`).
    CallerFrame,
    /// Global environment (`globalenv()`, `.GlobalEnv`, `pos = 1`, `source(..., local = FALSE)`).
    GlobalEnv,
    /// Package namespace / `topenv()` (`topenv()`, `asNamespace(...)`, `getNamespace(...)`).
    Namespace,
    /// Unknown target: conservatively treated as able to reach any frame.
    AnyFrame,
}

/// Per-function binding-installer effects collected from a named function definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FnInstallerEffects {
    /// Writes into this function's own frame (`OwnFrame`, or a nested helper's `CallerFrame`).
    pub(crate) writes_own_frame: bool,
    /// Writes into this function's immediate caller's frame (`CallerFrame`).
    pub(crate) writes_caller_frame: bool,
    /// Writes into the global/namespace frame (`GlobalEnv` or `Namespace`).
    pub(crate) writes_top_level: bool,
    /// Project-local function names directly called by this function.
    pub(crate) callees: FxSet<String>,
    /// External qualified callee member names (e.g. `print` from `base::print`)
    /// that cannot invoke a local binding of that name, but can dispatch to
    /// project/script S3 methods (`<generic>.<class>`).
    pub(crate) external_generics: FxSet<String>,
}

impl FnInstallerEffects {
    fn extend(&mut self, other: &Self) {
        self.writes_own_frame |= other.writes_own_frame;
        self.writes_caller_frame |= other.writes_caller_frame;
        self.writes_top_level |= other.writes_top_level;
        self.callees.extend(other.callees.iter().cloned());
        self.external_generics
            .extend(other.external_generics.iter().cloned());
    }
}

/// Lazily cached reverse-reachability set of functions that write to the
/// global/namespace frame. Purely derived from `fn_effects`; ignored by
/// `PartialEq`/`Eq` and reset on `Clone` or `InstallerInventory::extend`.
#[derive(Default)]
struct TopLevelWritersCache(std::sync::OnceLock<FxSet<String>>);

impl std::fmt::Debug for TopLevelWritersCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<cache>")
    }
}

impl Clone for TopLevelWritersCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for TopLevelWritersCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for TopLevelWritersCache {}

/// Project-wide summary of binding installers and call edges relevant to R6 trust.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallerInventory {
    /// True if any installer call or environment accessor was seen anywhere.
    pub(crate) has_any_installer: bool,
    /// True if any installer has an unknown target (`AnyFrame`), conservatively
    /// disabling R6 generator trust project-wide.
    pub(crate) any_frame: bool,
    /// True if top-level code directly runs an installer that can reach the
    /// top-level / namespace frame.
    pub(crate) top_level_writes_top: bool,
    /// Function names called directly from top-level code.
    pub(crate) top_level_calls: FxSet<String>,
    /// External qualified callee member names called from top-level code
    /// (e.g. `print` from `base::print`), which can dispatch to script/package
    /// S3 methods without resolving to a local binding of that name.
    pub(crate) top_level_external_generics: FxSet<String>,
    /// Source package name(s) represented in this inventory, used to recognize
    /// qualified value escapes (`pkg::fn`, `pkg:::fn`) of the package's own
    /// functions.
    pub(crate) source_packages: FxSet<String>,
    /// String literals seen in the project, used to detect functions invoked by
    /// string name (e.g. `lapply(1L, "configure")`).
    pub(crate) string_refs: FxSet<String>,
    /// Bare helper names from [`is_installer_target_helper`] actually relied upon
    /// by target/quote classification (qualified `base::`/`rlang::` calls cannot
    /// be masked and are excluded).
    pub(crate) used_target_helpers: FxSet<String>,
    /// Names from [`is_installer_target_helper`] bound at top level (or via `<<-`)
    /// to a potentially callable value (excluding provably non-callable values
    /// such as literals or `new.env()`, which R's function-mode lookup skips).
    pub(crate) top_level_callable_helpers: FxSet<String>,
    /// Per-function installer effects keyed by bare semantic function name.
    pub(crate) fn_effects: FxMap<String, FnInstallerEffects>,
    top_level_writers_cache: TopLevelWritersCache,
}

/// Fingerprint of installer facts for incremental re-emission in `Project`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallerFingerprint {
    top_level_tainted: bool,
    any_frame: bool,
    has_any_installer: bool,
    caller_frame_fns: Vec<String>,
    top_level_writing_fns: Vec<String>,
}

/// Environment-target, quoting, and read-only consumer helper names whose bare
/// spelling installer classification trusts only when no potentially callable
/// binding masks them.
fn is_installer_target_helper(name: &str) -> bool {
    matches!(
        name,
        "new.env"
            | "environment"
            | "parent.frame"
            | "sys.frame"
            | "emptyenv"
            | "baseenv"
            | "topenv"
            | "globalenv"
            | "as.environment"
            | "pos.to.env"
            | "asNamespace"
            | "getNamespace"
            | "quote"
            | "current_env"
            | "caller_env"
            | "global_env"
            | "ns_env"
            | "new_environment"
            | "env"
            | "empty_env"
            | "base_env"
            | "identical"
            | "isNamespace"
            | "environmentName"
            | "parent.env"
            | "exists"
            | "get"
            | "get0"
            | "mget"
            | "ls"
            | "objects"
            | "names"
            | "env_has"
            | "env_get"
            | "env_names"
            | "env_parent"
            | "is_environment"
    )
}

impl InstallerInventory {
    pub(crate) fn extend(&mut self, other: &Self) {
        self.has_any_installer |= other.has_any_installer;
        self.any_frame |= other.any_frame;
        self.top_level_writes_top |= other.top_level_writes_top;
        self.top_level_calls
            .extend(other.top_level_calls.iter().cloned());
        self.top_level_external_generics
            .extend(other.top_level_external_generics.iter().cloned());
        self.source_packages
            .extend(other.source_packages.iter().cloned());
        self.string_refs.extend(other.string_refs.iter().cloned());
        self.used_target_helpers
            .extend(other.used_target_helpers.iter().cloned());
        self.top_level_callable_helpers
            .extend(other.top_level_callable_helpers.iter().cloned());
        for (name, effects) in &other.fn_effects {
            self.fn_effects
                .entry(name.clone())
                .or_default()
                .extend(effects);
        }
        self.top_level_writers_cache.0.take();
    }

    /// Whether an installer that can reach the top-level / namespace frame runs
    /// at load time (at top level, in `.onLoad`, or in a function called
    /// transitively from them, including S3 method dispatch), any
    /// unknown-target / escaped installer exists, or a relied-upon bare
    /// environment/quote helper is masked by a potentially callable top-level
    /// or dynamic binding.
    pub(crate) fn top_level_tainted(&self, uses: &FxMap<String, R6NameUses>) -> bool {
        if self.any_frame || self.top_level_writes_top {
            return true;
        }
        // Only treat helper masking as taint when a bare helper actually relied
        // upon by target/quote classification is bound at top level (or via
        // `<<-` / string `assign()`) to a potentially callable value.
        if self.used_target_helpers.iter().any(|helper| {
            self.top_level_callable_helpers.contains(helper)
                || uses.get(helper).is_some_and(|u| u.dynamic_writes)
        }) {
            return true;
        }
        let top_level_writers = self.top_level_writers();
        // If a function that installs into `parent.frame()` or reaches the
        // namespace/global frame escapes as a value (referenced outside call
        // position, e.g. `lapply(1L, configure)` or `lapply(1L, "configure")`),
        // any indirect call could invoke it.
        if self.any_installer_fn_escaped(uses, top_level_writers) {
            return true;
        }
        // A direct top-level call to a `CallerFrame` installer (or an S3 method
        // whose generic is called directly at top level, bare or qualified)
        // writes into the top-level / namespace frame itself.
        if self.fn_effects.iter().any(|(name, effects)| {
            effects.writes_caller_frame
                && (self.top_level_calls.contains(name)
                    || s3_generic_in_set(name, &self.top_level_calls)
                    || s3_generic_in_set(name, &self.top_level_external_generics))
        }) {
            return true;
        }
        // Transitive reachability from top-level calls and `.onLoad` (which R
        // runs while the package namespace is still unlocked), expanding S3
        // methods dispatched by any reachable generic into the worklist so
        // transitive callees of S3 methods are also visited.
        let s3_methods = self.s3_methods_by_generic();
        let mut visited: FxSet<&str> = FxSet::default();
        let mut queue: Vec<&str> = self.top_level_calls.iter().map(String::as_str).collect();
        queue.push(".onLoad");
        for generic in &self.top_level_external_generics {
            if let Some(methods) = s3_methods.get(generic.as_str()) {
                queue.extend(methods.iter().copied());
            }
        }
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            if top_level_writers.contains(name) {
                return true;
            }
            if let Some(effects) = self.fn_effects.get(name) {
                for callee in &effects.callees {
                    queue.push(callee.as_str());
                }
                for generic in &effects.external_generics {
                    if let Some(methods) = s3_methods.get(generic.as_str()) {
                        queue.extend(methods.iter().copied());
                    }
                }
            }
            if let Some(methods) = s3_methods.get(name) {
                queue.extend(methods.iter().copied());
            }
        }
        false
    }

    /// Map each `<generic>` prefix of every dotted function in `fn_effects` to
    /// the S3 method names (`<generic>.<class>`) it can dispatch to.
    fn s3_methods_by_generic(&self) -> FxMap<&str, Vec<&str>> {
        let mut methods: FxMap<&str, Vec<&str>> = FxMap::default();
        for name in self.fn_effects.keys() {
            for (idx, _) in name.match_indices('.') {
                if idx > 0 {
                    methods.entry(&name[..idx]).or_default().push(name.as_str());
                }
            }
        }
        methods
    }

    /// Cached set of functions that directly or transitively write to the
    /// global/namespace frame, computed once per finalized inventory.
    fn top_level_writers(&self) -> &FxSet<String> {
        self.top_level_writers_cache.0.get_or_init(|| {
            self.top_level_reaching_fns()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
    }

    /// Compute the exact set of functions that directly or transitively write
    /// to the global/namespace frame in O(V + E) using reverse call edges
    /// (including S3 method dispatch edges).
    fn top_level_reaching_fns(&self) -> FxSet<&str> {
        if !self
            .fn_effects
            .values()
            .any(|effects| effects.writes_top_level)
        {
            return FxSet::default();
        }
        let s3_methods = self.s3_methods_by_generic();
        let mut reverse_edges: FxMap<&str, Vec<&str>> = FxMap::default();
        let mut queue: Vec<&str> = Vec::new();
        for (caller, effects) in &self.fn_effects {
            if effects.writes_top_level {
                queue.push(caller.as_str());
            }
            for callee in &effects.callees {
                reverse_edges
                    .entry(callee.as_str())
                    .or_default()
                    .push(caller.as_str());
                if let Some(methods) = s3_methods.get(callee.as_str()) {
                    for method in methods {
                        reverse_edges
                            .entry(*method)
                            .or_default()
                            .push(caller.as_str());
                    }
                }
            }
            for generic in &effects.external_generics {
                if let Some(methods) = s3_methods.get(generic.as_str()) {
                    for method in methods {
                        reverse_edges
                            .entry(*method)
                            .or_default()
                            .push(caller.as_str());
                    }
                }
            }
        }
        let mut visited: FxSet<&str> = FxSet::default();
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            if let Some(callers) = reverse_edges.get(name) {
                for caller in callers {
                    queue.push(caller);
                }
            }
        }
        visited
    }

    /// Whether a function that writes to `parent.frame()` or transitively
    /// reaches the namespace/global frame is referenced outside direct call
    /// position (e.g. passed as a callback, aliased, referenced as `pkg::fn`
    /// or `pkg:::fn`, or named as a string in `lapply(1L, "configure")`).
    fn any_installer_fn_escaped(
        &self,
        uses: &FxMap<String, R6NameUses>,
        top_level_writers: &FxSet<String>,
    ) -> bool {
        self.fn_effects.iter().any(|(name, effects)| {
            if !(effects.writes_caller_frame || top_level_writers.contains(name.as_str())) {
                return false;
            }
            if uses
                .get(name)
                .is_some_and(|use_info| use_info.reads > use_info.call_reads)
                || self.string_refs.contains(name)
            {
                return true;
            }
            self.source_packages.iter().any(|pkg| {
                ["::", ":::"].iter().any(|sep| {
                    let qualified = format!("{pkg}{sep}{name}");
                    uses.get(&qualified)
                        .is_some_and(|use_info| use_info.reads > use_info.call_reads)
                })
            })
        })
    }

    /// Whether a binding installer can reach the evaluation frame of
    /// `function(params) body`.
    pub(crate) fn frame_is_tainted(
        &self,
        params: &[Param],
        body: &[Stmt],
        source_package: Option<&str>,
        in_package: bool,
    ) -> bool {
        let mut local = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut string_refs = FxSet::default();
        let mut scanner = InstallerScanner::new_function(
            source_package,
            &mut local,
            &mut any_frame,
            None,
            &mut string_refs,
            None,
            None,
        );
        scanner.scan_function_scope(params, body, false);

        if any_frame || local.writes_own_frame {
            return true;
        }
        // In a non-package script, `.GlobalEnv` stays writable at runtime, so a
        // function that writes to `.GlobalEnv` (directly or through callees)
        // can overwrite a top-level generator before reading it.
        if !in_package && local.writes_top_level {
            return true;
        }
        if string_refs.is_empty() && local.callees.is_empty() && local.external_generics.is_empty()
        {
            return false;
        }
        let top_level_writers = (!in_package).then(|| self.top_level_writers());
        let reaches_top_level = |name: &str| {
            top_level_writers.is_some_and(|writers| {
                writers.contains(name)
                    || (!name.is_empty()
                        && writers.iter().any(|writer| {
                            writer
                                .strip_prefix(name)
                                .is_some_and(|rest| rest.starts_with('.'))
                        }))
            })
        };
        // A string-named invocation (e.g. `lapply(1L, "configure")`) inside this
        // frame can invoke a caller-frame-writing (or in scripts, top-level-writing)
        // helper.
        if string_refs.iter().any(|name| {
            self.fn_effects
                .get(name)
                .is_some_and(|effects| effects.writes_caller_frame)
                || reaches_top_level(name)
        }) {
            return true;
        }
        // An S3 method runs with the generic's caller as its `parent.frame()`,
        // so calling a generic (bare or qualified) whose `<generic>.<class>`
        // method writes its caller frame (or in scripts, reaches top-level)
        // taints this frame.
        let generic_callees: FxSet<&str> = local
            .callees
            .iter()
            .chain(local.external_generics.iter())
            .map(String::as_str)
            .collect();
        if self.fn_effects.iter().any(|(name, effects)| {
            s3_generic_in_str_set(name, &generic_callees)
                && (effects.writes_caller_frame || reaches_top_level(name))
        }) {
            return true;
        }
        for callee in &local.callees {
            if self
                .fn_effects
                .get(callee)
                .is_some_and(|effects| effects.writes_caller_frame)
            {
                return true;
            }
            if reaches_top_level(callee) {
                return true;
            }
        }
        false
    }

    pub(crate) fn fingerprint(&self, uses: &FxMap<String, R6NameUses>) -> InstallerFingerprint {
        let mut caller_frame_fns: Vec<String> = self
            .fn_effects
            .iter()
            .filter(|(_, effects)| effects.writes_caller_frame)
            .map(|(name, _)| name.clone())
            .collect();
        caller_frame_fns.sort();
        let top_level_writers = self.top_level_writers();
        let top_level_tainted = self.top_level_tainted(uses);
        let mut top_level_writing_fns: Vec<String> = top_level_writers.iter().cloned().collect();
        top_level_writing_fns.sort();
        InstallerFingerprint {
            top_level_tainted,
            any_frame: self.any_frame,
            has_any_installer: self.has_any_installer,
            caller_frame_fns,
            top_level_writing_fns,
        }
    }
}

/// Collect binding-installer target-frame facts from one file's AST.
pub(super) fn collect_file_installers(
    stmts: &[Stmt],
    source_package: Option<&str>,
) -> InstallerInventory {
    let mut inventory = InstallerInventory::default();
    if let Some(pkg) = source_package {
        inventory.source_packages.insert(pkg.to_owned());
    }
    let mut scanner = InstallerScanner::new_top_level(source_package, &mut inventory);
    scanner.scan_stmts(stmts);
    inventory
}
