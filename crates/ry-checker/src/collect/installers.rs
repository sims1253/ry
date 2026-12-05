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
    }

    /// Whether an installer that can reach the top-level / namespace frame runs
    /// at load time (at top level, in `.onLoad`, or in a function called
    /// transitively from them, including S3 method dispatch), any
    /// unknown-target / escaped installer exists, or a relied-upon bare
    /// environment/quote helper is masked by a potentially callable top-level
    /// or dynamic binding.
    pub(crate) fn top_level_tainted(&self, uses: &FxMap<String, R6NameUses>) -> bool {
        self.top_level_tainted_with(uses, None)
    }

    fn top_level_tainted_with(
        &self,
        uses: &FxMap<String, R6NameUses>,
        precomputed_writers: Option<&FxSet<&str>>,
    ) -> bool {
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
        let owned_writers;
        let top_level_writers = match precomputed_writers {
            Some(writers) => writers,
            None => {
                owned_writers = self.top_level_reaching_fns();
                &owned_writers
            }
        };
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

    /// Compute the exact set of functions that directly or transitively write
    /// to the global/namespace frame in O(V + E) using reverse call edges
    /// (including S3 method dispatch edges).
    fn top_level_reaching_fns(&self) -> FxSet<&str> {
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
        top_level_writers: &FxSet<&str>,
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

    /// Whether `callee` transitively calls any function with `writes_top_level`
    /// (including through S3 method dispatch).
    pub(crate) fn reaches_top_level(&self, start: &str) -> bool {
        let s3_methods = self.s3_methods_by_generic();
        let mut visited: FxSet<&str> = FxSet::default();
        let mut queue: Vec<&str> = vec![start];
        while let Some(name) = queue.pop() {
            if !visited.insert(name) {
                continue;
            }
            if let Some(effects) = self.fn_effects.get(name) {
                if effects.writes_top_level {
                    return true;
                }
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
        // A string-named invocation (e.g. `lapply(1L, "configure")`) inside this
        // frame can invoke a caller-frame-writing (or in scripts, top-level-writing)
        // helper.
        if string_refs.iter().any(|name| {
            self.fn_effects
                .get(name)
                .is_some_and(|effects| effects.writes_caller_frame)
                || (!in_package && self.reaches_top_level(name))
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
                && (effects.writes_caller_frame || (!in_package && self.reaches_top_level(name)))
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
            if !in_package && self.reaches_top_level(callee) {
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
        let top_level_writers = self.top_level_reaching_fns();
        let top_level_tainted = self.top_level_tainted_with(uses, Some(&top_level_writers));
        let mut top_level_writing_fns: Vec<String> =
            top_level_writers.into_iter().map(str::to_string).collect();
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

enum ScanMode<'a> {
    TopLevel(&'a mut InstallerInventory),
    Function {
        effects: &'a mut FnInstallerEffects,
        any_frame: &'a mut bool,
        has_any: Option<&'a mut bool>,
        string_refs: &'a mut FxSet<String>,
        used_target_helpers: Option<&'a mut FxSet<String>>,
        top_level_callable_helpers: Option<&'a mut FxSet<String>>,
        nested_depth: usize,
    },
}

/// Unified AST scanner for both top-level file collection and per-function
/// frame analysis, parameterized by [`ScanMode`] so call classification and
/// traversal rules stay in one place.
struct InstallerScanner<'a> {
    source_package: Option<&'a str>,
    mode: ScanMode<'a>,
    /// Per-function-scope stack of [`is_installer_target_helper`] names bound
    /// locally to formals, `for` variables, or potentially callable values.
    local_callable_helpers: Vec<FxSet<String>>,
    /// Per-function-scope stack of bare [`is_installer_target_helper`] names
    /// relied upon by target/quote classification inside that scope.
    local_used_helpers: Vec<FxSet<String>>,
}

impl<'a> InstallerScanner<'a> {
    fn new_top_level(
        source_package: Option<&'a str>,
        inventory: &'a mut InstallerInventory,
    ) -> Self {
        Self {
            source_package,
            mode: ScanMode::TopLevel(inventory),
            local_callable_helpers: Vec::new(),
            local_used_helpers: Vec::new(),
        }
    }

    fn new_function(
        source_package: Option<&'a str>,
        effects: &'a mut FnInstallerEffects,
        any_frame: &'a mut bool,
        has_any: Option<&'a mut bool>,
        string_refs: &'a mut FxSet<String>,
        used_target_helpers: Option<&'a mut FxSet<String>>,
        top_level_callable_helpers: Option<&'a mut FxSet<String>>,
    ) -> Self {
        Self {
            source_package,
            mode: ScanMode::Function {
                effects,
                any_frame,
                has_any,
                string_refs,
                used_target_helpers,
                top_level_callable_helpers,
                nested_depth: 0,
            },
            local_callable_helpers: Vec::new(),
            local_used_helpers: Vec::new(),
        }
    }

    fn is_top_level(&self) -> bool {
        matches!(self.mode, ScanMode::TopLevel(_))
    }

    fn note_target(&mut self, target: InstallerTarget) {
        match &mut self.mode {
            ScanMode::TopLevel(inventory) => {
                inventory.has_any_installer = true;
                match target {
                    InstallerTarget::Fresh => {}
                    InstallerTarget::OwnFrame
                    | InstallerTarget::CallerFrame
                    | InstallerTarget::GlobalEnv
                    | InstallerTarget::Namespace => {
                        inventory.top_level_writes_top = true;
                    }
                    InstallerTarget::AnyFrame => {
                        inventory.any_frame = true;
                    }
                }
            }
            ScanMode::Function {
                effects,
                any_frame,
                has_any,
                nested_depth,
                ..
            } => {
                if let Some(flag) = has_any.as_deref_mut() {
                    *flag = true;
                }
                if *nested_depth == 0 {
                    match target {
                        InstallerTarget::Fresh => {}
                        InstallerTarget::OwnFrame => effects.writes_own_frame = true,
                        InstallerTarget::CallerFrame => effects.writes_caller_frame = true,
                        InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                            effects.writes_top_level = true;
                        }
                        InstallerTarget::AnyFrame => **any_frame = true,
                    }
                } else {
                    // Inside a nested function defined within this function:
                    // - `OwnFrame` writes only to the nested function's own frame.
                    // - `CallerFrame` can write into this enclosing function's frame
                    //   or, if the closure escapes (e.g. returned from a factory), into
                    //   whichever frame later invokes it (`any_frame`).
                    // - `GlobalEnv`/`Namespace` can reach top-level when called.
                    match target {
                        InstallerTarget::Fresh | InstallerTarget::OwnFrame => {}
                        InstallerTarget::CallerFrame => {
                            effects.writes_own_frame = true;
                            **any_frame = true;
                        }
                        InstallerTarget::GlobalEnv | InstallerTarget::Namespace => {
                            effects.writes_top_level = true;
                        }
                        InstallerTarget::AnyFrame => **any_frame = true,
                    }
                }
            }
        }
    }

    fn note_callee(&mut self, callee: &str) {
        let semantic = semantic_argument_name(callee);
        match Callee::parse(semantic) {
            Callee::Bare(name) => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory.top_level_calls.insert(name.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.callees.insert(name.to_string());
                }
            },
            Callee::Qualified {
                package, member, ..
            } if self.source_package == Some(package) => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory.top_level_calls.insert(member.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.callees.insert(member.to_string());
                }
            },
            Callee::Qualified { member, .. } => match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    inventory
                        .top_level_external_generics
                        .insert(member.to_string());
                }
                ScanMode::Function { effects, .. } => {
                    effects.external_generics.insert(member.to_string());
                }
            },
        }
    }

    fn note_string(&mut self, value: &str) {
        let string_refs = match &mut self.mode {
            ScanMode::TopLevel(inventory) => &mut inventory.string_refs,
            ScanMode::Function { string_refs, .. } => *string_refs,
        };
        if !string_refs.contains(value) {
            string_refs.insert(value.to_owned());
        }
    }

    fn note_used_helper(&mut self, bare: &str) {
        if !is_installer_target_helper(bare) {
            return;
        }
        if let Some(scope) = self.local_used_helpers.last_mut()
            && !scope.contains(bare)
        {
            scope.insert(bare.to_owned());
        }
        match &mut self.mode {
            ScanMode::TopLevel(inventory) => {
                if !inventory.used_target_helpers.contains(bare) {
                    inventory.used_target_helpers.insert(bare.to_owned());
                }
            }
            ScanMode::Function {
                used_target_helpers: Some(set),
                ..
            } => {
                if !set.contains(bare) {
                    set.insert(bare.to_owned());
                }
            }
            ScanMode::Function {
                used_target_helpers: None,
                ..
            } => {}
        }
    }

    fn note_used_helpers(&mut self, helpers: &[&str]) {
        for helper in helpers {
            self.note_used_helper(helper);
        }
    }

    fn note_helper_binding(&mut self, name: &str, rhs: Option<&Expr>, is_super_assign: bool) {
        let bare = semantic_argument_name(name);
        if !is_installer_target_helper(bare) {
            return;
        }
        if let Some(rhs_expr) = rhs {
            let mut relied = Vec::new();
            if is_non_callable_expr(rhs_expr, &mut relied) {
                self.note_used_helpers(&relied);
                return;
            }
        }
        if is_super_assign || self.is_top_level() {
            match &mut self.mode {
                ScanMode::TopLevel(inventory) => {
                    if !inventory.top_level_callable_helpers.contains(bare) {
                        inventory.top_level_callable_helpers.insert(bare.to_owned());
                    }
                }
                ScanMode::Function {
                    top_level_callable_helpers: Some(set),
                    ..
                } => {
                    if !set.contains(bare) {
                        set.insert(bare.to_owned());
                    }
                }
                ScanMode::Function {
                    top_level_callable_helpers: None,
                    ..
                } => {}
            }
        } else if let Some(scope) = self.local_callable_helpers.last_mut()
            && !scope.contains(bare)
        {
            scope.insert(bare.to_owned());
        }
    }

    fn scan_function_scope(&mut self, params: &[Param], body: &[Stmt], nested: bool) {
        if nested && let ScanMode::Function { nested_depth, .. } = &mut self.mode {
            *nested_depth += 1;
        }
        let mut formals = FxSet::default();
        for param in params {
            let bare = semantic_argument_name(&param.name);
            if is_installer_target_helper(bare) {
                formals.insert(bare.to_owned());
            }
        }
        self.local_callable_helpers.push(formals);
        self.local_used_helpers.push(FxSet::default());

        for default in params.iter().filter_map(|param| param.default.as_ref()) {
            self.scan_expr(default);
        }
        self.scan_stmts(body);

        let callable = self.local_callable_helpers.pop().unwrap_or_default();
        let used = self.local_used_helpers.pop().unwrap_or_default();
        if used.iter().any(|helper| callable.contains(helper)) {
            self.note_target(InstallerTarget::AnyFrame);
        }
        if let Some(parent_used) = self.local_used_helpers.last_mut() {
            parent_used.extend(used);
        }
        if nested && let ScanMode::Function { nested_depth, .. } = &mut self.mode {
            *nested_depth -= 1;
        }
    }

    fn scan_named_function(&mut self, name: &str, params: &[Param], body: &[Stmt]) {
        let ScanMode::TopLevel(inventory) = &mut self.mode else {
            self.scan_function_scope(params, body, true);
            return;
        };
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut scanner = InstallerScanner::new_function(
            self.source_package,
            &mut effects,
            &mut any_frame,
            Some(&mut has_any),
            &mut inventory.string_refs,
            Some(&mut inventory.used_target_helpers),
            Some(&mut inventory.top_level_callable_helpers),
        );
        scanner.scan_function_scope(params, body, false);
        inventory.has_any_installer |= has_any;
        inventory.any_frame |= any_frame;
        inventory
            .fn_effects
            .entry(semantic_argument_name(name).to_string())
            .or_default()
            .extend(&effects);
    }

    fn scan_anonymous_function(
        &mut self,
        params: &[Param],
        body: &[Stmt],
        immediately_invoked: bool,
    ) {
        let ScanMode::TopLevel(inventory) = &mut self.mode else {
            self.scan_function_scope(params, body, true);
            return;
        };
        let mut effects = FnInstallerEffects::default();
        let mut any_frame = false;
        let mut has_any = false;
        let mut scanner = InstallerScanner::new_function(
            self.source_package,
            &mut effects,
            &mut any_frame,
            Some(&mut has_any),
            &mut inventory.string_refs,
            Some(&mut inventory.used_target_helpers),
            Some(&mut inventory.top_level_callable_helpers),
        );
        scanner.scan_function_scope(params, body, false);
        inventory.has_any_installer |= has_any;
        inventory.any_frame |= any_frame;
        if effects.writes_top_level {
            inventory.top_level_writes_top = true;
        }
        if effects.writes_caller_frame {
            if immediately_invoked {
                inventory.top_level_writes_top = true;
            } else {
                // An anonymous closure that writes to `parent.frame()` can
                // escape (e.g. `setter <- local(function() list2env(..., parent.frame()))`)
                // and later be invoked in any frame.
                inventory.any_frame = true;
            }
        }
        inventory.top_level_calls.extend(effects.callees);
        inventory
            .top_level_external_generics
            .extend(effects.external_generics);
    }

    fn scan_stmts(&mut self, stmts: &[Stmt]) {
        for stmt in stmts {
            self.scan_stmt(stmt);
        }
    }

    fn scan_stmt(&mut self, stmt: &Stmt) {
        ry_core::stack::grow(|| self.scan_stmt_inner(stmt));
    }

    fn scan_stmt_inner(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::Assign { target, value, .. } => {
                // Handle chained assignments `a <- b <- function(...) ...`.
                let mut targets = vec![target];
                let mut rhs = value;
                while let Expr::BinOp {
                    op: BinOpKind::Assign,
                    lhs,
                    rhs: inner_rhs,
                    ..
                } = rhs
                {
                    targets.push(lhs);
                    rhs = inner_rhs;
                }
                for target in &targets {
                    if let Some(name) = binding_name(target) {
                        self.note_helper_binding(name, Some(rhs), false);
                    }
                }
                if self.is_top_level()
                    && let Expr::Function { params, body, .. } = rhs
                {
                    let mut bound_named = false;
                    let mut has_indirect_target = false;
                    for target in targets {
                        if let Some(name) = binding_name(target) {
                            self.scan_named_function(name, params, body);
                            bound_named = true;
                        } else {
                            has_indirect_target = true;
                            self.scan_expr(target);
                        }
                    }
                    if !bound_named || has_indirect_target {
                        self.scan_anonymous_function(params, body, false);
                    }
                } else {
                    for target in targets {
                        if binding_name(target).is_none() {
                            self.scan_expr(target);
                        }
                    }
                    self.scan_expr(rhs);
                }
            }
            Stmt::FunctionDef { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Stmt::Return { value, .. } => {
                if let Some(expr) = value {
                    self.scan_expr(expr);
                }
            }
            Stmt::Expr(expr) => self.scan_expr(expr),
            Stmt::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_stmts(then);
                if let Some(else_) = else_ {
                    self.scan_stmts(else_);
                }
            }
            Stmt::For {
                name, iter, body, ..
            } => {
                self.note_helper_binding(name, None, false);
                self.scan_expr(iter);
                self.scan_stmts(body);
            }
            Stmt::While { cond, body, .. } => {
                self.scan_expr(cond);
                self.scan_stmts(body);
            }
        }
    }

    fn scan_expr(&mut self, expr: &Expr) {
        ry_core::stack::grow(|| self.scan_expr_inner(expr));
    }

    fn scan_expr_inner(&mut self, expr: &Expr) {
        match expr {
            Expr::Ident { name, .. } => {
                if let Some(target) = classify_value_ident(name) {
                    self.note_target(target);
                }
            }
            Expr::Call { func, args, .. } => self.scan_call_with_args(func, args, args, false),
            Expr::Function { params, body, .. } => {
                self.scan_anonymous_function(params, body, false);
            }
            Expr::BinOp { op, lhs, rhs, .. } => {
                if is_pipe_op(*op)
                    && let Expr::Call { func, args, .. } = rhs.as_ref()
                    && let Expr::Ident { name, .. } = func.as_ref()
                    && (is_any_installer_name(name) || is_do_call(name))
                {
                    self.scan_expr(lhs);
                    let (effective, prepended) = expand_piped_args(*op, lhs, args);
                    self.scan_call_with_args(func, &effective, args, prepended);
                    return;
                }
                if matches!(op, BinOpKind::Assign | BinOpKind::SuperAssign) {
                    let is_super = *op == BinOpKind::SuperAssign;
                    if let Some(name) = binding_name(lhs) {
                        self.note_helper_binding(name, Some(rhs), is_super);
                    }
                    if self.is_top_level()
                        && !is_super
                        && let Expr::Function { params, body, .. } = rhs.as_ref()
                        && let Some(name) = binding_name(lhs)
                    {
                        self.scan_named_function(name, params, body);
                        return;
                    }
                    if binding_name(lhs).is_none() {
                        self.scan_expr(lhs);
                    }
                } else {
                    self.scan_expr(lhs);
                }
                self.scan_expr(rhs);
            }
            Expr::UnaryOp { expr, .. } => self.scan_expr(expr),
            Expr::Index {
                base, kind, args, ..
            } => {
                self.scan_expr(base);
                if *kind != IndexKind::Dollar {
                    for arg in args {
                        self.scan_expr(&arg.value);
                    }
                }
            }
            Expr::Block { body, .. } => self.scan_stmts(body),
            Expr::If {
                cond, then, else_, ..
            } => {
                self.scan_expr(cond);
                self.scan_expr(then);
                if let Some(else_) = else_ {
                    self.scan_expr(else_);
                }
            }
            Expr::String(value, _) => {
                self.note_string(value);
            }
            Expr::Integer(..)
            | Expr::Double(..)
            | Expr::Logical(..)
            | Expr::Null(..)
            | Expr::Na(..)
            | Expr::Missing(..)
            | Expr::Unknown(..) => {}
        }
    }

    fn scan_call_with_args(
        &mut self,
        func: &Expr,
        classify_args: &[Arg],
        raw_args: &[Arg],
        prepended: bool,
    ) {
        if self.is_top_level()
            && let Expr::Function { params, body, .. } = func
        {
            self.scan_anonymous_function(params, body, true);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        let Expr::Ident { name, .. } = func else {
            self.scan_expr(func);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        };
        let mut used_helpers = Vec::new();
        if let Some((target, skip_arg_indices)) =
            classify_installer_call(name, classify_args, &mut used_helpers)
        {
            self.note_used_helpers(&used_helpers);
            self.note_callee(name);
            self.note_target(target);
            for (raw_index, arg) in raw_args.iter().enumerate() {
                let effective_index = if prepended { raw_index + 1 } else { raw_index };
                if skip_arg_indices.contains(&effective_index) && is_direct_env_accessor(&arg.value)
                {
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            return;
        }
        if is_do_call(name) {
            self.note_callee(name);
            self.scan_do_call(classify_args, raw_args, prepended);
            return;
        }
        if is_readonly_env_consumer(name) {
            self.note_callee(name);
            let mut suppressed_env_arg = false;
            for arg in raw_args {
                if is_direct_env_accessor(&arg.value) {
                    suppressed_env_arg = true;
                    self.scan_env_arg_children(&arg.value);
                } else {
                    self.scan_expr(&arg.value);
                }
            }
            if suppressed_env_arg {
                used_helpers.clear();
                record_bare_helper(name, &mut used_helpers);
                self.note_used_helpers(&used_helpers);
            }
            return;
        }
        used_helpers.clear();
        if let Some(target) =
            classify_standalone_accessor_call(name, classify_args, &mut used_helpers)
        {
            self.note_used_helpers(&used_helpers);
            self.note_callee(name);
            self.note_target(target);
            for arg in raw_args {
                self.scan_expr(&arg.value);
            }
            return;
        }
        self.note_callee(name);
        for arg in raw_args {
            self.scan_expr(&arg.value);
        }
    }

    fn scan_do_call(&mut self, classify_args: &[Arg], raw_args: &[Arg], prepended: bool) {
        let matched = match_arguments(&["what", "args", "quote", "envir"], classify_args);
        let what_index = matched.arg_for_param(0);
        let envir_index = matched.arg_for_param(3);
        let mut safe_external = false;
        if has_dots_arg(classify_args) {
            self.note_target(InstallerTarget::AnyFrame);
        } else {
            match what_index.map(|index| &classify_args[index].value) {
                Some(Expr::String(s, _)) => {
                    if is_any_installer_name(s) {
                        self.note_target(InstallerTarget::AnyFrame);
                    } else {
                        self.note_callee(s);
                    }
                }
                Some(Expr::Ident { name, .. })
                    if is_safe_external_qualified_callee(name, self.source_package) =>
                {
                    self.note_callee(name);
                    safe_external = true;
                }
                _ => {
                    self.note_target(InstallerTarget::AnyFrame);
                }
            }
            // An explicit `envir` changes the evaluation frame of `what`, so a
            // caller-frame or top-level `envir` propagates through `do.call`.
            if !safe_external && let Some(env_idx) = envir_index {
                let mut used_helpers = Vec::new();
                let env_target =
                    classify_env_expr(&classify_args[env_idx].value, &mut used_helpers);
                self.note_used_helpers(&used_helpers);
                if !matches!(
                    env_target,
                    InstallerTarget::Fresh | InstallerTarget::OwnFrame
                ) {
                    self.note_target(env_target);
                }
            }
        }
        for (raw_index, arg) in raw_args.iter().enumerate() {
            let effective_index = if prepended { raw_index + 1 } else { raw_index };
            if what_index == Some(effective_index)
                && matches!(&arg.value, Expr::String(..) | Expr::Ident { .. })
            {
                continue;
            }
            if envir_index == Some(effective_index) && is_direct_env_accessor(&arg.value) {
                self.scan_env_arg_children(&arg.value);
            } else {
                self.scan_expr(&arg.value);
            }
        }
    }

    /// Walk sub-arguments of an already-classified direct env accessor without
    /// re-triggering the top-level accessor node itself, while preserving any
    /// project call edge if the accessor name is masked.
    fn scan_env_arg_children(&mut self, expr: &Expr) {
        if let Expr::Call { func, args, .. } = expr {
            if let Expr::Ident { name, .. } = func.as_ref() {
                self.note_callee(name);
            }
            for arg in args {
                self.scan_expr(&arg.value);
            }
        }
    }
}

/// Whether `expr` provably evaluates to a non-function value, which R's
/// function-mode lookup skips when resolving bare calls (`env()`, `quote()`).
fn is_non_callable_expr<'a>(expr: &'a Expr, relied_helpers: &mut Vec<&'a str>) -> bool {
    match expr {
        Expr::Integer(..)
        | Expr::Double(..)
        | Expr::Logical(..)
        | Expr::String(..)
        | Expr::Null(..)
        | Expr::Na(..) => true,
        Expr::Call { func, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return false;
            };
            let known_non_fn = matches!(
                base_bare_name(name),
                Some(
                    "new.env"
                        | "environment"
                        | "parent.frame"
                        | "sys.frame"
                        | "globalenv"
                        | "emptyenv"
                        | "baseenv"
                        | "topenv"
                        | "asNamespace"
                        | "getNamespace"
                        | "as.environment"
                        | "pos.to.env"
                        | "list"
                        | "c"
                        | "data.frame"
                )
            ) || matches!(
                rlang_bare_name(name),
                Some(
                    "new_environment"
                        | "env"
                        | "current_env"
                        | "caller_env"
                        | "global_env"
                        | "ns_env"
                        | "empty_env"
                        | "base_env"
                )
            );
            if known_non_fn {
                record_bare_helper(name, relied_helpers);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn record_bare_helper<'a>(name: &'a str, out: &mut Vec<&'a str>) {
    let semantic = semantic_argument_name(name);
    if !semantic.contains("::") {
        out.push(semantic);
    }
}

/// Whether `name` looks like an S3 method (`<generic>.<class>`) whose
/// `<generic>` prefix appears in `generics`.
fn s3_generic_in_set(name: &str, generics: &FxSet<String>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

fn s3_generic_in_str_set(name: &str, generics: &FxSet<&str>) -> bool {
    name.match_indices('.')
        .any(|(idx, _)| idx > 0 && generics.contains(&name[..idx]))
}

fn is_safe_external_qualified_callee(callee: &str, source_package: Option<&str>) -> bool {
    let semantic = semantic_argument_name(callee);
    matches!(
        Callee::parse(semantic),
        Callee::Qualified { package, .. } if source_package != Some(package)
    ) && !is_any_installer_name(callee)
}

fn is_pipe_op(op: BinOpKind) -> bool {
    matches!(
        op,
        BinOpKind::PipeNative | BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign
    )
}

/// Expand `lhs |> f(args)` / `lhs %>% f(args)` into `(effective_args, prepended)`.
/// `prepended` is true when `lhs` was inserted at index 0 rather than replacing
/// a placeholder in place.
fn expand_piped_args(op: BinOpKind, lhs: &Expr, args: &[Arg]) -> (Vec<Arg>, bool) {
    // A nested pipe LHS is a computed call result, never a direct env/literal
    // expression, so avoid deep recursive cloning on long pipe chains.
    let lhs_value = if matches!(lhs, Expr::BinOp { op, .. } if is_pipe_op(*op)) {
        Expr::Unknown(Span::default())
    } else {
        lhs.clone()
    };
    let mut out = Vec::with_capacity(args.len() + 1);
    let mut substituted = false;
    for arg in args {
        let is_placeholder = match op {
            BinOpKind::PipeNative => {
                arg.name.is_some() && matches!(&arg.value, Expr::Ident { name, .. } if name == "_")
            }
            BinOpKind::PipeForward | BinOpKind::PipeTee | BinOpKind::PipeAssign => {
                matches!(&arg.value, Expr::Ident { name, .. } if name == ".")
            }
            _ => false,
        };
        if is_placeholder {
            substituted = true;
            out.push(Arg {
                name: arg.name.clone(),
                value: lhs_value.clone(),
                span: arg.span,
            });
        } else {
            out.push(arg.clone());
        }
    }
    if !substituted {
        out.insert(
            0,
            Arg {
                name: None,
                value: lhs_value,
                span: Span::default(),
            },
        );
        (out, true)
    } else {
        (out, false)
    }
}

/// Base bare name if `name` is bare or `base::`/`base:::`.
fn base_bare_name(name: &str) -> Option<&str> {
    let name = semantic_argument_name(name);
    if let Some(stripped) = strip_package(name, "base") {
        Some(stripped)
    } else if !name.contains("::") {
        Some(name)
    } else {
        None
    }
}

/// Rlang bare name if `name` is bare or `rlang::`/`rlang:::`.
fn rlang_bare_name(name: &str) -> Option<&str> {
    let name = semantic_argument_name(name);
    if let Some(stripped) = strip_package(name, "rlang") {
        Some(stripped)
    } else if !name.contains("::") {
        Some(name)
    } else {
        None
    }
}

fn is_do_call(name: &str) -> bool {
    base_bare_name(name) == Some("do.call")
}

fn is_any_installer_name(name: &str) -> bool {
    matches!(
        base_bare_name(name),
        Some(
            "load"
                | "source"
                | "sys.source"
                | "eval.parent"
                | "list2env"
                | "eval"
                | "evalq"
                | "assign"
                | "delayedAssign"
                | "makeActiveBinding"
                | "rm"
                | "remove"
        )
    ) || matches!(rlang_bare_name(name), Some("eval_bare"))
}

/// Read-only base/rlang functions that commonly receive `.GlobalEnv`,
/// `globalenv()`, or `topenv()` without mutating them.
fn is_readonly_env_consumer(name: &str) -> bool {
    matches!(
        base_bare_name(name),
        Some(
            "new.env"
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
        )
    ) || matches!(
        rlang_bare_name(name),
        Some("env_has" | "env_get" | "env_names" | "env_parent" | "is_environment")
    )
}

fn is_direct_env_accessor(expr: &Expr) -> bool {
    match expr {
        Expr::Ident { name, .. } => base_bare_name(name) == Some(".GlobalEnv"),
        Expr::Call { func, .. } => matches!(
            func.as_ref(),
            Expr::Ident { name, .. }
                if matches!(
                    base_bare_name(name),
                    Some("globalenv" | "topenv" | "sys.frame" | "as.environment" | "pos.to.env")
                )
        ),
        _ => false,
    }
}

/// Classify a non-callee identifier reference (e.g. `f <- list2env`, `.GlobalEnv$G <- ...`).
fn classify_value_ident(name: &str) -> Option<InstallerTarget> {
    if let Some(bare) = base_bare_name(name) {
        let base_result = match bare {
            ".GlobalEnv" => Some(InstallerTarget::GlobalEnv),
            "load" | "source" | "sys.source" | "eval.parent" | "list2env" | "eval" | "evalq"
            | "assign" | "delayedAssign" | "makeActiveBinding" | "rm" | "remove" | "do.call"
            | "globalenv" | "sys.frame" | "as.environment" | "pos.to.env" | "topenv" => {
                Some(InstallerTarget::AnyFrame)
            }
            _ => None,
        };
        if let Some(found) = base_result {
            return Some(found);
        }
    }
    if rlang_bare_name(name) == Some("eval_bare") {
        return Some(InstallerTarget::AnyFrame);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvCallPosition {
    /// Passed directly as an argument to a closure installer (e.g.
    /// `list2env(x, envir = pos.to.env(-1))`), where R's lazy evaluation forces
    /// `pos.to.env(-1)` / `as.environment(-1)` inside the installer's frame.
    InstallerArg,
    /// Evaluated directly in the enclosing function's frame (e.g.
    /// `e <- pos.to.env(-1)`), where `-1` resolves to that function's caller.
    Standalone,
}

/// Classify a standalone call to an environment accessor (`globalenv()`,
/// `topenv()`, `sys.frame(-1)`, `as.environment(...)`, `pos.to.env(...)`).
fn classify_standalone_accessor_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    used_helpers: &mut Vec<&'a str>,
) -> Option<InstallerTarget> {
    let bare = base_bare_name(name)?;
    if !matches!(
        bare,
        "globalenv" | "topenv" | "sys.frame" | "as.environment" | "pos.to.env"
    ) {
        return None;
    }
    Some(classify_env_call(
        name,
        args,
        EnvCallPosition::Standalone,
        used_helpers,
    ))
}

fn has_dots_arg(args: &[Arg]) -> bool {
    args.iter()
        .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."))
}

fn literal_int(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Integer(n, _) => Some(*n),
        Expr::Double(n, _)
            if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 =>
        {
            Some(*n as i64)
        }
        Expr::UnaryOp {
            op: UnaryOpKind::Neg,
            expr,
            ..
        } => literal_int(expr).and_then(i64::checked_neg),
        Expr::UnaryOp {
            op: UnaryOpKind::Pos,
            expr,
            ..
        } => literal_int(expr),
        _ => None,
    }
}

/// Whether `expr` is `quote(body)` / `base::quote(body)`.
fn quoted_body<'a>(expr: &'a Expr, used_helpers: &mut Vec<&'a str>) -> Option<&'a Expr> {
    let Expr::Call { func, args, .. } = expr else {
        return None;
    };
    if let Expr::Ident { name, .. } = func.as_ref()
        && base_bare_name(name) == Some("quote")
    {
        record_bare_helper(name, used_helpers);
        args.first().map(|arg| &arg.value)
    } else {
        None
    }
}

fn contains_superassign(expr: &Expr) -> bool {
    let mut found = false;
    let _ = walk_expr(expr, Walk::ALL, |node, _| -> ControlFlow<(), Descend> {
        if matches!(
            node,
            AstNode::Expr(Expr::BinOp {
                op: BinOpKind::SuperAssign,
                ..
            })
        ) {
            found = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(Descend::Into)
    });
    found
}

/// Classify an environment expression passed as `envir` / `local` / `env`.
fn classify_env_expr<'a>(expr: &'a Expr, used_helpers: &mut Vec<&'a str>) -> InstallerTarget {
    match expr {
        Expr::Ident { name, .. } => match base_bare_name(name) {
            Some(".GlobalEnv") => InstallerTarget::GlobalEnv,
            _ => InstallerTarget::AnyFrame,
        },
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return InstallerTarget::AnyFrame;
            };
            classify_env_call(name, args, EnvCallPosition::InstallerArg, used_helpers)
        }
        _ => InstallerTarget::AnyFrame,
    }
}

fn classify_env_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    position: EnvCallPosition,
    used_helpers: &mut Vec<&'a str>,
) -> InstallerTarget {
    if let Some(bare) = base_bare_name(name) {
        let base_match = match bare {
            "environment" if args.is_empty() => Some(InstallerTarget::OwnFrame),
            "parent.frame" => Some(match args {
                [] => InstallerTarget::CallerFrame,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("n")
                    ) && literal_int(&arg.value) == Some(1) =>
                {
                    InstallerTarget::CallerFrame
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "sys.frame" => Some(match args {
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("which")
                    ) =>
                {
                    match literal_int(&arg.value) {
                        Some(-1) => InstallerTarget::CallerFrame,
                        Some(0) => InstallerTarget::GlobalEnv,
                        _ => InstallerTarget::AnyFrame,
                    }
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "globalenv" if args.is_empty() => Some(InstallerTarget::GlobalEnv),
            "topenv" => Some(match args {
                [] => InstallerTarget::Namespace,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("envir")
                    ) =>
                {
                    InstallerTarget::Namespace
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "asNamespace" | "getNamespace" => Some(InstallerTarget::Namespace),
            "new.env" | "list" | "emptyenv" | "baseenv" => Some(InstallerTarget::Fresh),
            "as.environment" | "pos.to.env" => Some(match args {
                [arg] => match literal_int(&arg.value) {
                    // When evaluated directly in a function (`e <- pos.to.env(-1)`),
                    // `-1` resolves to the function's caller (`CallerFrame`). When
                    // passed lazily as `envir = pos.to.env(-1)` to a closure
                    // installer (`list2env`, `assign`, `eval`, ...), R forces it
                    // inside the installer's frame, so `-1` resolves to the
                    // enclosing function's own frame (`OwnFrame`).
                    Some(-1) => match position {
                        EnvCallPosition::Standalone => InstallerTarget::CallerFrame,
                        EnvCallPosition::InstallerArg => InstallerTarget::OwnFrame,
                    },
                    Some(1) => InstallerTarget::GlobalEnv,
                    None if matches!(&arg.value, Expr::String(s, _) if s.starts_with("package:")) => {
                        InstallerTarget::Namespace
                    }
                    _ => InstallerTarget::AnyFrame,
                },
                _ => InstallerTarget::AnyFrame,
            }),
            _ => None,
        };
        if let Some(target) = base_match {
            record_bare_helper(name, used_helpers);
            return target;
        }
    }
    if let Some(bare) = rlang_bare_name(name) {
        let rlang_match = match bare {
            "current_env" if args.is_empty() => Some(InstallerTarget::OwnFrame),
            "caller_env" => Some(match args {
                [] => InstallerTarget::CallerFrame,
                [arg]
                    if matches!(
                        arg.name.as_deref().map(semantic_argument_name),
                        None | Some("n")
                    ) && literal_int(&arg.value) == Some(1) =>
                {
                    InstallerTarget::CallerFrame
                }
                _ => InstallerTarget::AnyFrame,
            }),
            "global_env" if args.is_empty() => Some(InstallerTarget::GlobalEnv),
            "ns_env" => Some(InstallerTarget::Namespace),
            "new_environment" | "env" | "empty_env" | "base_env" => Some(InstallerTarget::Fresh),
            _ => None,
        };
        if let Some(target) = rlang_match {
            record_bare_helper(name, used_helpers);
            return target;
        }
    }
    InstallerTarget::AnyFrame
}

/// Classify a call to a recognized binding installer. Returns `Some((target,
/// env_arg_indices))` when `name` is an installer call that may bind unknown
/// names; `env_arg_indices` lists argument positions already classified as the
/// target environment so the caller does not double-count their top-level
/// accessor.
fn classify_installer_call<'a>(
    name: &'a str,
    args: &'a [Arg],
    used_helpers: &mut Vec<&'a str>,
) -> Option<(InstallerTarget, Vec<usize>)> {
    if let Some(bare) = base_bare_name(name) {
        let base_result = match bare {
            "list2env" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["x", "envir", "parent", "hash", "size"], args);
                let Some(env_idx) = matched.arg_for_param(1) else {
                    return Some((InstallerTarget::Fresh, Vec::new()));
                };
                let target = match &args[env_idx].value {
                    Expr::Null(_) => InstallerTarget::Fresh,
                    other => classify_env_expr(other, used_helpers),
                };
                Some((target, vec![env_idx]))
            }
            "load" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["file", "envir", "verbose"], args);
                match matched.arg_for_param(1) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::OwnFrame, Vec::new())),
                }
            }
            "source" | "sys.source" => {
                // Sourced files run opaque code not visible in the AST (e.g.
                // `G <<- ...` or `assign(..., topenv())`) even with `local = TRUE`.
                return Some((InstallerTarget::AnyFrame, Vec::new()));
            }
            "eval" => Some(classify_eval_call(args, false, used_helpers)),
            "evalq" => Some(classify_eval_call(args, true, used_helpers)),
            "eval.parent" => {
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let matched = match_arguments(&["expr", "n"], args);
                // Opaque evaluated code may run arbitrary mutations (`<<-`,
                // `assign(..., topenv())`); only a literal `quote(...)` body is
                // syntactically visible to the scanner.
                let Some(body) = matched
                    .arg_for_param(0)
                    .and_then(|i| quoted_body(&args[i].value, used_helpers))
                else {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                };
                if contains_superassign(body) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                let target = match matched.arg_for_param(1) {
                    None => InstallerTarget::CallerFrame,
                    Some(n_idx) if literal_int(&args[n_idx].value) == Some(1) => {
                        InstallerTarget::CallerFrame
                    }
                    Some(_) => InstallerTarget::AnyFrame,
                };
                return Some((target, Vec::new()));
            }
            "assign" => {
                let matched = match_arguments(
                    &["x", "value", "pos", "envir", "inherits", "immediate"],
                    args,
                );
                // Literal string targets are already tracked by name in `R6Inventory::uses`.
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if matched
                    .arg_for_param(4)
                    .is_some_and(|i| !matches!(args[i].value, Expr::Logical(false, _)))
                {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if let Some(env_idx) = matched.arg_for_param(3) {
                    return Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    ));
                }
                if let Some(pos_idx) = matched.arg_for_param(2) {
                    let target = match literal_int(&args[pos_idx].value) {
                        Some(-1) => InstallerTarget::OwnFrame,
                        Some(1) => InstallerTarget::GlobalEnv,
                        _ => InstallerTarget::AnyFrame,
                    };
                    return Some((target, Vec::new()));
                }
                Some((InstallerTarget::OwnFrame, Vec::new()))
            }
            "delayedAssign" => {
                let matched = match_arguments(&["x", "value", "eval.env", "assign.env"], args);
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                match matched.arg_for_param(3) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::OwnFrame, Vec::new())),
                }
            }
            "makeActiveBinding" => {
                let matched = match_arguments(&["sym", "fun", "env"], args);
                if matched
                    .arg_for_param(0)
                    .is_some_and(|i| string_literal(&args[i].value).is_some())
                {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                match matched.arg_for_param(2) {
                    Some(env_idx) => Some((
                        classify_env_expr(&args[env_idx].value, used_helpers),
                        vec![env_idx],
                    )),
                    None => Some((InstallerTarget::AnyFrame, Vec::new())),
                }
            }
            "rm" | "remove" => {
                let mut writes = WriteSet::default();
                collect_callable_binding_write(
                    &Expr::Ident {
                        name: name.to_string(),
                        span: Span::default(),
                    },
                    args,
                    &mut writes,
                );
                if !writes.opaque {
                    return None;
                }
                if has_dots_arg(args) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                if args.iter().any(|arg| {
                    arg.name.as_deref().map(semantic_argument_name) == Some("inherits")
                        && !matches!(arg.value, Expr::Logical(false, _))
                }) {
                    return Some((InstallerTarget::AnyFrame, Vec::new()));
                }
                for (index, arg) in args.iter().enumerate() {
                    if arg.name.as_deref().map(semantic_argument_name) == Some("envir") {
                        return Some((classify_env_expr(&arg.value, used_helpers), vec![index]));
                    }
                }
                for arg in args {
                    if arg.name.as_deref().map(semantic_argument_name) == Some("pos") {
                        let target = match literal_int(&arg.value) {
                            Some(-1) => InstallerTarget::OwnFrame,
                            Some(1) => InstallerTarget::GlobalEnv,
                            _ => InstallerTarget::AnyFrame,
                        };
                        return Some((target, Vec::new()));
                    }
                }
                Some((InstallerTarget::OwnFrame, Vec::new()))
            }
            _ => None,
        };
        if let Some(found) = base_result {
            return Some(found);
        }
    }
    if rlang_bare_name(name) == Some("eval_bare") {
        if has_dots_arg(args) {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        }
        let matched = match_arguments(&["expr", "env"], args);
        let Some(body) = matched
            .arg_for_param(0)
            .and_then(|i| quoted_body(&args[i].value, used_helpers))
        else {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        };
        if contains_superassign(body) {
            return Some((InstallerTarget::AnyFrame, Vec::new()));
        }
        return match matched.arg_for_param(1) {
            Some(env_idx) => Some((
                classify_env_expr(&args[env_idx].value, used_helpers),
                vec![env_idx],
            )),
            None => Some((InstallerTarget::OwnFrame, Vec::new())),
        };
    }
    None
}

fn classify_eval_call<'a>(
    args: &'a [Arg],
    is_evalq: bool,
    used_helpers: &mut Vec<&'a str>,
) -> (InstallerTarget, Vec<usize>) {
    if has_dots_arg(args) {
        return (InstallerTarget::AnyFrame, Vec::new());
    }
    let matched = match_arguments(&["expr", "envir", "enclos"], args);
    let expr_arg = matched.arg_for_param(0).map(|i| &args[i].value);
    // Opaque evaluated code (e.g. `eval(parse(...))` or `eval(setup_code, ...)`)
    // can execute arbitrary mutations not visible in the AST. Only `evalq(body, ...)`
    // and `eval(quote(body), ...)` expose their body to static scanning.
    let body = if is_evalq {
        expr_arg
    } else {
        expr_arg.and_then(|expr| quoted_body(expr, used_helpers))
    };
    let Some(body) = body else {
        return (InstallerTarget::AnyFrame, Vec::new());
    };
    if contains_superassign(body) {
        // `eval()` ignores `enclos` for an environment `envir`, and `<<-` can
        // assign outside the evaluation frame (including `.GlobalEnv` when
        // unbound in the chain).
        return (InstallerTarget::AnyFrame, Vec::new());
    }
    let mut skip = Vec::new();
    let env_target = match matched.arg_for_param(1) {
        Some(env_idx) => {
            skip.push(env_idx);
            classify_env_expr(&args[env_idx].value, used_helpers)
        }
        None => InstallerTarget::OwnFrame,
    };
    if let Some(idx) = matched.arg_for_param(2) {
        skip.push(idx);
    }
    (env_target, skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r6_codes(src: &str) -> Vec<String> {
        let file = crate::tests::parse_file("installers_test.R", src);
        let mut checker = Checker::new("installers_test.R");
        checker.check(&file);
        checker
            .diagnostics
            .into_iter()
            .map(|d| d.code.to_string())
            .collect()
    }

    #[test]
    fn piped_opaque_eval_do_call_factory_masked_and_eval_bare_stay_silent() {
        let cases = [
            // S1: piped list2env into parent.frame()
            r#"
G <- R6::R6Class("A")
configure <- function() list(G = R6::R6Class(public = list(answer = function() 42L))) |> list2env(parent.frame())
invisible(configure())
x <- G$new()
x$answer()
"#,
            // S3: opaque eval() variable even with envir = new.env()
            r#"
G <- R6::R6Class("A")
run_setup <- function(code) eval(code, envir = new.env())
x <- G$new()
x$answer()
"#,
            // S4: unresolved do.call(var, ...)
            r#"
G <- R6::R6Class("A")
run_it <- function(fn, args) do.call(fn, args)
x <- G$new()
x$answer()
"#,
            // S5: factory returning a closure that writes to parent.frame()
            r#"
G <- R6::R6Class("A")
make_setter <- function() function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
setter <- make_setter()
setter()
x <- G$new()
x$answer()
"#,
            // S6: project-masked list2env wrapper writing to globalenv()
            r#"
G <- R6::R6Class("A")
list2env <- function(x, envir) base::list2env(x, globalenv())
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), new.env()))
x <- G$new()
x$answer()
"#,
            // S7: bare eval_bare()
            r#"
G <- R6::R6Class("A")
run_bare <- function(expr) eval_bare(expr)
x <- G$new()
x$answer()
"#,
            // S2: string-named callback reaching topenv()
            r#"
G <- R6::R6Class("A")
configure <- function(i) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = topenv())
.onLoad <- function(libname, pkgname) lapply(1L, "configure")
x <- G$new()
x$answer()
"#,
            // S3: masked quote() returning opaque code
            r#"
G <- R6::R6Class("A")
quote <- function(x) as.call(list(as.symbol("<<-"), as.symbol("G"), R6::R6Class(public = list(answer = function() 42L))))
eval(quote(NULL), new.env())
x <- G$new()
x$answer()
"#,
            // S4: do.call with literal string and envir = parent.frame()
            r#"
G <- R6::R6Class("A")
install <- function(vals) list2env(vals, parent.frame())
setup <- function() do.call("install", list(list(G = R6::R6Class(public = list(answer = function() 42L)))), envir = parent.frame())
invisible(setup())
x <- G$new()
x$answer()
"#,
            // S5: anonymous caller-frame closure escaping through top-level local()
            r#"
G <- R6::R6Class("A")
setter <- local(function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()))
setter()
x <- G$new()
x$answer()
"#,
            // S6: masked env() helper in envir argument
            r#"
G <- R6::R6Class("A")
env <- function() globalenv()
invisible(list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), envir = env()))
x <- G$new()
x$answer()
"#,
            // S9: evalq enclos expression executing a caller-frame helper
            r#"
G <- R6::R6Class("A")
configure <- function() { list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame()); emptyenv() }
evalq(NULL, list(), configure())
x <- G$new()
x$answer()
"#,
            // S10: source(local = TRUE) running opaque code
            r#"
G <- R6::R6Class("A")
helper <- function(path) source(path, local = TRUE)
x <- G$new()
x$answer()
"#,
            // S11: mixed assignment chain storing caller-frame closure indirectly
            r#"
G <- R6::R6Class("A")
callbacks <- list()
fn <- callbacks[[1L]] <- function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), parent.frame())
callbacks[[1L]]()
x <- G$new()
x$answer()
"#,
            // S12: topenv(matchThisEnv = environment()) targeting local frame
            r#"
G <- R6::R6Class("A", public = list(initialize = function(value) value + 1))
f <- function() {
  list2env(list(G = R6::R6Class("B", public = list(initialize = function(extra) extra + 1))),
           envir = topenv(matchThisEnv = environment()))
  invisible(G$new(extra = 1))
}
f()
"#,
            // S13: S3 dispatch from top level invoking a top-level-writing method
            r#"
G <- R6::R6Class("A")
print.trigger <- function(x, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
            // S14: transitive S3 dispatch (print -> print.trigger -> summary -> summary.setup)
            r#"
G <- R6::R6Class("A")
summary.setup <- function(object, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
print.trigger <- function(x, ...) summary(structure(1L, class = "setup"))
print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
            // S15: qualified base generic dispatching to script S3 method
            r#"
G <- R6::R6Class("A")
print.trigger <- function(x, ...) list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
base::print(structure(1L, class = "trigger"))
x <- G$new()
x$answer()
"#,
            // S16: script-defined `get` masking read-only env consumer
            r#"
G <- R6::R6Class("A")
get <- function(key, envir) envir[[key]] <- R6::R6Class(public = list(answer = function() 42L))
get("G", globalenv())
x <- G$new()
x$answer()
"#,
            // S17: rm() with `envir = new.env()` before `inherits = TRUE`
            r#"
G <- R6::R6Class("A")
keys <- c("G")
rm(list = keys, envir = new.env(), inherits = TRUE)
x <- G$new()
x$answer()
"#,
            // S18: return-walk inference respects own-frame installer in named function
            r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
build <- function() {
  list2env(replacements(), envir = environment())
  G$new()
}
x <- build()
x$answer()
"#,
            // S19: return-walk inference respects own-frame installer in closure literal
            r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
make_it <- function() {
  f <- function() {
    list2env(replacements(), envir = environment())
    G$new()
  }
  f()
}
x <- make_it()
x$answer()
"#,
            // S20: higher-order callback diagnostic walk respects own-frame installer
            r#"
G <- R6::R6Class("A")
replacements <- function() list(G = R6::R6Class(public = list(answer = function() 42L)))
lapply(1L, function(i) {
  list2env(replacements(), envir = environment())
  x <- G$new()
  x$answer()
})
"#,
        ];
        for (idx, src) in cases.iter().enumerate() {
            let codes = r6_codes(src);
            assert!(
                !codes
                    .iter()
                    .any(|c| c == "RY070" || c == "RY090" || c == "RY091"),
                "case {idx} emitted R6 diagnostic: {codes:?}"
            );
        }
    }

    #[test]
    fn eval_superassign_into_fresh_env_with_emptyenv_enclos_is_any_frame() {
        let superassign = crate::tests::parse_file(
            "eval_super.R",
            "eval(quote(other <<- 1L), new.env(), emptyenv())\n",
        );
        let inv = collect_file_installers(&superassign.stmts, None);
        assert!(
            inv.any_frame,
            "superassignment in eval() must set any_frame"
        );

        let plain = crate::tests::parse_file(
            "eval_plain.R",
            "eval(quote(other <- 1L), new.env(), emptyenv())\n",
        );
        let plain_inv = collect_file_installers(&plain.stmts, None);
        assert!(!plain_inv.any_frame);
        assert!(!plain_inv.top_level_writes_top);
    }

    #[test]
    fn qualified_external_call_does_not_invoke_same_named_local_fn() {
        let src = r#"
G <- R6::R6Class("A")
helper <- function() list2env(list(G = R6::R6Class(public = list(answer = function() 42L))), globalenv())
otherpkg::helper()
x <- G$new()
x$missing_member()
"#;
        let codes = r6_codes(src);
        assert!(
            codes.iter().any(|c| c == "RY070"),
            "external qualified call should not mark local helper called: {codes:?}"
        );
    }

    #[test]
    fn qualified_base_get_keeps_readonly_shortcut_and_rm_inherits_false_stays_fresh() {
        let base_get_src = r#"
G <- R6::R6Class("A")
get <- function(key, envir) envir[[key]] <- 1L
invisible(base::get("G", globalenv()))
x <- G$new()
x$missing_member()
"#;
        assert!(r6_codes(base_get_src).iter().any(|c| c == "RY070"));

        let rm_fresh_src = r#"
G <- R6::R6Class("A")
keys <- c("other")
rm(list = keys, envir = new.env(), inherits = FALSE)
x <- G$new()
x$missing_member()
"#;
        assert!(r6_codes(rm_fresh_src).iter().any(|c| c == "RY070"));
    }
}
