//! Typeshed and package signature/value resolution, plus the checker's
//! diagnostic emit helpers.

use super::*;
use crate::infer::{dispatch_result, json_rtype_to_rtype};

/// Namespace qualifier operator in `pkg::sym` vs `pkg:::sym`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QualifierOp {
    /// `pkg::sym`: exported symbols and lazydata only.
    DoubleColon,
    /// `pkg:::sym`: exported symbols and namespace internals (excludes lazydata).
    TripleColon,
}

/// R's standard packages, which share ry's embedded base stub database:
/// a qualified lookup in any of them resolves against `typeshed` itself
/// subject to per-package export/namespace ownership (#1066).
pub(crate) const BASE_DATABASE_PACKAGES: &[&str] = &[
    "base",
    "stats",
    "utils",
    "graphics",
    "grDevices",
    "methods",
    "datasets",
];

/// Which database a stub lookup found its answer in.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemaProvider {
    Base,
    Package,
}

/// What a stub resolution walk resolves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StubLookup {
    /// Signatures, values, and predicates.
    Ordinary,
    /// Declarative verbs. Attached packages come from the project-wide
    /// `loaded` union, and a qualified name reads its package stub before
    /// the base database.
    Schema,
}

/// Extra argument-matching flexibility contributed by in-scope S3 methods
/// for an unqualified generic call (#346).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum S3MethodAritySupport {
    /// No in-scope S3 methods exist for this generic name.
    None,
    /// At least one in-scope S3 method accepts `...` or is an external
    /// registration whose formals are not statically known.
    Open,
    /// All in-scope S3 methods have closed, statically known formal lists.
    Methods(Vec<Vec<String>>),
}

/// Whether a direct call may use package-specific inference.
pub(crate) enum SpecialCallProvenance {
    Proven,
    Ordinary,
    /// Ambient data-mask or search-path metadata cannot establish identity.
    AmbientUncertainty,
    Unknown,
}

impl Checker {
    /// Spelling aliases and uncertain bindings cannot prove a captured callable.
    /// Known custom contracts keep the ordinary call path instead.
    pub(crate) fn special_call_provenance(
        &self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        package: &str,
        scope: &Scope,
    ) -> SpecialCallProvenance {
        self.special_call_provenance_after_effects(
            original_name,
            original_callee,
            semantic_name,
            lookup_name,
            package,
            scope,
            false,
        )
    }

    /// [`Self::special_call_provenance`] where `effects_unknown` means an
    /// earlier call may have rebound the callee or `::`. A visible binding
    /// to another function still decides a bare name.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn special_call_provenance_after_effects(
        &self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        package: &str,
        scope: &Scope,
        effects_unknown: bool,
    ) -> SpecialCallProvenance {
        if original_name != semantic_name
            || (matches!(original_callee, Expr::String(_, _))
                && crate::semantic_lists::has_double_colon(semantic_name))
        {
            return SpecialCallProvenance::Unknown;
        }
        if let Some((prefix, _)) = crate::semantic_lists::rsplit_double_colon(semantic_name) {
            if effects_unknown
                || self.literal_bindings_may_be_shadowed(
                    ["::", "`::`", ":::", "`:::`"],
                    &HashSet::new(),
                    scope,
                )
            {
                return SpecialCallProvenance::Unknown;
            }
            if prefix.trim_end_matches(':') != package {
                // Only an actual package contract can describe another
                // callable with this spelling; avoid the shared standard
                // package database lending it a base signature.
                return if self
                    .package_typeshed(prefix.trim_end_matches(':'))
                    .is_some_and(|typeshed| typeshed.functions.contains_key(lookup_name))
                {
                    SpecialCallProvenance::Ordinary
                } else {
                    SpecialCallProvenance::Unknown
                };
            }
        } else {
            if scope.is_parameter(semantic_name) {
                // An untyped callable formal must not fall back to a base stub.
                return SpecialCallProvenance::Unknown;
            }
            // Known custom functions keep the ordinary call path.
            if self.fn_table.functions.binds(semantic_name)
                || scope
                    .get(semantic_name)
                    .is_some_and(|ty| ty.fn_sig.is_some())
            {
                return SpecialCallProvenance::Ordinary;
            }
            if let Some(imported) = self.imported_from.get(semantic_name)
                && imported != package
            {
                return if self
                    .package_typeshed(imported)
                    .is_some_and(|typeshed| typeshed.functions.contains_key(semantic_name))
                {
                    SpecialCallProvenance::Ordinary
                } else {
                    SpecialCallProvenance::Unknown
                };
            }
            if effects_unknown
                || crate::infer::with_quoted(b'`', semantic_name, |quoted| {
                    self.literal_bindings_may_shadow_package(
                        [semantic_name, quoted],
                        &HashSet::new(),
                        scope,
                        package,
                    )
                })
            {
                return SpecialCallProvenance::Unknown;
            }
            if BASE_DATABASE_PACKAGES.contains(&package)
                && package != "base"
                && self.in_package_r_namespace()
                && !self.base_database_symbol_visible_bare(lookup_name, StubLookup::Ordinary)
            {
                return SpecialCallProvenance::Ordinary;
            }
            let explicit_import = self
                .imported_from
                .get(semantic_name)
                .is_some_and(|pkg| pkg == package);
            if scope.data_mask_unknown
                || (!explicit_import && self.search_path_may_mask_base_name(lookup_name, scope))
            {
                return SpecialCallProvenance::AmbientUncertainty;
            }
        }
        if ry_typeshed::has_user_stub(&self.user_stubs, package)
            || ry_typeshed::has_user_stub(&self.user_stubs, "base")
        {
            return SpecialCallProvenance::Ordinary;
        }
        SpecialCallProvenance::Proven
    }

    /// Cheap conservative prefilter: whether any stub reachable for
    /// `semantic_name` may declare a `network_call` tag (#1022).
    pub(crate) fn may_have_network_call_stub(&self, semantic_name: &str) -> bool {
        if self.user_stubs_have_network_call || ry_typeshed::base_has_network_call() {
            return true;
        }
        match Callee::parse(semantic_name) {
            Callee::Qualified { package, .. } => {
                ry_typeshed::package_has_network_call(package.trim_end_matches(':'))
            }
            Callee::Bare(_) => {
                self.imported_from
                    .get(semantic_name)
                    .is_some_and(|pkg| ry_typeshed::package_has_network_call(pkg))
                    || self
                        .bare_loaded
                        .iter()
                        .any(|pkg| ry_typeshed::package_has_network_call(pkg))
            }
        }
    }

    /// Cheap conservative prefilter: whether any stub reachable for
    /// `semantic_name` may declare a `format_template` tag (#1022).
    pub(crate) fn may_have_format_template_stub(&self, semantic_name: &str) -> bool {
        if self.user_stubs_have_format_template || ry_typeshed::base_has_format_template() {
            return true;
        }
        match Callee::parse(semantic_name) {
            Callee::Qualified { package, .. } => {
                ry_typeshed::package_has_format_template(package.trim_end_matches(':'))
            }
            Callee::Bare(_) => {
                self.bare_has_format_template_package
                    || self
                        .imported_from
                        .get(semantic_name)
                        .is_some_and(|pkg| ry_typeshed::package_has_format_template(pkg))
            }
        }
    }

    /// Shared provenance proof for calls whose special behavior comes from a
    /// declarative stub tag (`network_call` for RY124, `format_template` for
    /// RY125; #1022).
    ///
    /// Unlike `special_call_provenance` — which downgrades calls to `Ordinary`
    /// when a user stub is installed so built-in Rust rules defer to the stub —
    /// declarative tags *are* the stub's own contract. User stubs remain
    /// provable here while keeping every local-shadowing, import-ownership,
    /// data-masking, and search-path-masking guard intact.
    pub(crate) fn stub_tag_call_proven(
        &self,
        original_name: &str,
        original_callee: &Expr,
        semantic_name: &str,
        lookup_name: &str,
        package: &str,
        scope: &Scope,
    ) -> bool {
        let qualified = Callee::parse(semantic_name).is_qualified();
        if qualified || BASE_DATABASE_PACKAGES.contains(&package) {
            let provenance = self.special_call_provenance(
                original_name,
                original_callee,
                semantic_name,
                lookup_name,
                package,
                scope,
            );
            if matches!(provenance, SpecialCallProvenance::Proven) {
                return true;
            }
            if !matches!(provenance, SpecialCallProvenance::Ordinary) {
                return false;
            }
            // `special_call_provenance` returns `Ordinary` both when a user
            // stub is active (accepted for declarative tags) and when a bare
            // head is bound locally, imported from another package, or from a
            // non-`base` standard package that is not visible bare in a
            // package `R/` namespace (must be rejected).
            return qualified
                || ((package == "base"
                    || !self.in_package_r_namespace()
                    || self.base_database_symbol_visible_bare(lookup_name, StubLookup::Ordinary))
                    && !self.call_head_bound_locally(lookup_name, scope)
                    && !scope.is_parameter(lookup_name)
                    && !self
                        .imported_from
                        .get(lookup_name)
                        .is_some_and(|imported| imported != package));
        }
        let package_in_scope = match self.imported_from.get(lookup_name) {
            Some(imported) => imported == package,
            None => {
                self.bare_loaded.contains(package)
                    && self.package_may_attach_name(package, lookup_name, StubLookup::Ordinary)
            }
        };
        original_name == semantic_name
            && package_in_scope
            && !scope.data_mask_unknown
            && !scope.is_parameter(lookup_name)
            && !self.call_head_bound_locally(lookup_name, scope)
            && !crate::infer::with_quoted(b'`', semantic_name, |quoted| {
                self.literal_bindings_may_shadow_package(
                    [semantic_name, quoted],
                    &HashSet::new(),
                    scope,
                    package,
                )
            })
    }

    /// Whether this file runs inside a package's `R/` namespace with a
    /// `NAMESPACE` file, where only `base` lives in `baseenv()` and the
    /// other six standard packages require `importFrom`/`import`/`Depends:`.
    pub(crate) fn in_package_r_namespace(&self) -> bool {
        self.package_facts.source_package.is_some()
            && self.package_facts.namespace_imports.is_some()
    }

    /// Package-specific stub when it may supply `package::member` / `package:::member`.
    /// A custom `base` override carries the shared seven-package database, so it
    /// must pass the same per-package ownership check as `self.typeshed` (#1066).
    pub(crate) fn package_typeshed_owns_qualified(
        &self,
        package: &str,
        member: &str,
        op: QualifierOp,
    ) -> Option<&Typeshed> {
        self.package_typeshed(package).filter(|typeshed| {
            if package != "base" {
                return true;
            }
            let flags = typeshed.standard_symbol_flags(member);
            let owned = match op {
                QualifierOp::DoubleColon => flags.has_export(package),
                QualifierOp::TripleColon => flags.has_namespace_member(package),
            };
            owned
                || (typeshed.standard_packages.is_empty()
                    && flags.export_owner().is_none()
                    && !flags.is_any_namespace_member())
        })
    }

    /// Whether the shared base database resolves `package::member` or
    /// `package:::member` for one of [`BASE_DATABASE_PACKAGES`] (#1066).
    ///
    /// `::` permits only exported symbols and lazydata of `package`;
    /// `:::` permits exported symbols and namespace internals (excluding
    /// lazydata, which in R is not bound inside `asNamespace(package)`).
    pub(crate) fn base_database_owns_qualified(
        &self,
        package: &str,
        member: &str,
        op: QualifierOp,
    ) -> bool {
        if !BASE_DATABASE_PACKAGES.contains(&package) {
            return false;
        }
        match op {
            QualifierOp::DoubleColon => self.typeshed.standard_package_has_export(package, member),
            QualifierOp::TripleColon => self
                .typeshed
                .standard_package_has_namespace_member(package, member),
        }
    }

    /// Whether an unqualified (bare) symbol from the shared base database is
    /// visible in the current file (#1066).
    ///
    /// Outside package `R/` with a `NAMESPACE` file (scripts, tests,
    /// vignettes, or packages without `NAMESPACE`), all seven standard
    /// packages are attached on R's default search path. Inside package `R/`,
    /// only `base` lives in `baseenv()`; symbols owned by `stats`, `utils`,
    /// `methods`, `grDevices`, `graphics`, or `datasets` are visible bare
    /// only via `importFrom`, whole-package `import`, or `Depends:` /
    /// in-file attachment.
    pub(crate) fn base_database_symbol_visible_bare(&self, name: &str, lookup: StubLookup) -> bool {
        let flags = self.typeshed.standard_symbol_flags(name);
        self.base_visibility_from_flags(name, flags, lookup).visible
    }

    /// Compute all three base-database placement booleans from ONE O(1)
    /// [`ry_typeshed::StandardSymbolFlags`] lookup.
    #[inline]
    fn base_visibility_from_flags(
        &self,
        name: &str,
        flags: ry_typeshed::StandardSymbolFlags,
        lookup: StubLookup,
    ) -> BasePlacement {
        if flags.is_base_export() {
            return BasePlacement {
                visible: true,
                ahead: false,
                in_r_search_path: false,
            };
        }
        let Some(owner) = flags.export_owner() else {
            // Non-exported namespace internals (e.g. `stats:::diff.ts`) are
            // never visible bare anywhere; custom synthetic symbols or
            // runtime ambient globals (`.Random.seed`, `.data`, `.env`) stay
            // visible.
            return BasePlacement {
                visible: !flags.is_any_namespace_member(),
                ahead: false,
                in_r_search_path: false,
            };
        };
        if !self.in_package_r_namespace() {
            return BasePlacement {
                visible: true,
                ahead: false,
                in_r_search_path: false,
            };
        }
        if self.imported_from.get(name).is_some_and(|pkg| pkg == owner) {
            return BasePlacement {
                visible: true,
                ahead: false,
                in_r_search_path: true,
            };
        }
        if self
            .package_facts
            .namespace_imports
            .as_ref()
            .is_some_and(|imports| {
                imports.contains_key(owner) && !self.namespace_import_excludes(owner, name)
            })
        {
            return BasePlacement {
                visible: true,
                ahead: true,
                in_r_search_path: false,
            };
        }
        let attached = if lookup == StubLookup::Schema {
            &self.loaded
        } else {
            &self.bare_loaded
        };
        let visible = attached.contains(owner)
            && !self.excluded_namespace_import(owner, name)
            && self.package_may_attach_name(owner, name, lookup);
        BasePlacement {
            visible,
            ahead: false,
            in_r_search_path: visible,
        }
    }

    /// Effective [`ry_workspace::AttachmentSelection`] governing `package` at
    /// the current program point.
    pub(crate) fn package_selection(
        &self,
        package: &str,
        lookup: StubLookup,
    ) -> &ry_workspace::AttachmentSelection {
        use ry_workspace::AttachmentSelection;
        if let Some(sel) = self.executed_attachments.get(package) {
            return sel;
        }
        if self.package_facts.pre_attached.contains(package) {
            return self
                .package_facts
                .pre_attached_selections
                .get(package)
                .unwrap_or(&AttachmentSelection::All);
        }
        if let Some(sel) = self.bare_selections.get(package) {
            return sel;
        }
        if lookup == StubLookup::Schema
            && !self.bare_loaded.contains(package)
            && let Some(sel) = self.loaded_selections.get(package)
        {
            return sel;
        }
        &AttachmentSelection::All
    }

    /// Whether `package`'s attachment may place `name` onto the search path.
    pub(crate) fn package_may_attach_name(
        &self,
        package: &str,
        name: &str,
        lookup: StubLookup,
    ) -> bool {
        self.package_selection(package, lookup).may_attach(name)
    }

    /// Whether `package`'s attachment definitely places `name` ahead of `base`.
    pub(crate) fn package_must_attach_name(
        &self,
        package: &str,
        name: &str,
        lookup: StubLookup,
    ) -> bool {
        self.package_selection(package, lookup).must_attach(name)
    }

    /// Whether `name` was explicitly included by a closed `include.only = ...`
    /// attachment on this file's search path (even when the package has no
    /// stub or is partial).
    pub(crate) fn is_selectively_attached_binding(&self, name: &str) -> bool {
        self.selective_attached_bindings.contains(name)
            || self.bare_loaded.iter().any(|package| {
                self.package_selection(package, StubLookup::Ordinary)
                    .is_closed_include_only()
                    .is_some_and(|included| included.contains(name))
            })
            || self.executed_attachments.values().any(|selection| {
                selection
                    .is_closed_include_only()
                    .is_some_and(|included| included.contains(name))
            })
    }

    #[inline]
    fn search_path_slice(&self, lookup: StubLookup) -> &[String] {
        let slice = if lookup == StubLookup::Schema {
            self.loaded_search_path.as_slice()
        } else {
            self.bare_search_path.as_slice()
        };
        #[cfg(debug_assertions)]
        {
            let attached = if lookup == StubLookup::Schema {
                &self.loaded
            } else {
                &self.bare_loaded
            };
            debug_assert_eq!(
                slice,
                self.compute_search_path(attached).as_slice(),
                "cached search path drifted from attached/attach_order/user_stubs"
            );
        }
        slice
    }

    #[inline]
    fn package_masks_base(&self, package: &str, name: &str, lookup: StubLookup) -> bool {
        match &self.package_facts.namespace_imports {
            // Namespace code: `import(pkg)` puts every non-excluded export
            // above base from load time, whatever this file's own `library()`
            // calls have done.
            Some(imports) => {
                imports.contains_key(package) && !self.namespace_import_excludes(package, name)
            }
            // A script (or testthat file): pre-attached packages (`ry.toml`,
            // DESCRIPTION `Depends`, testthat helpers) already sit ahead of
            // `base` before the file starts; any `library()` call that has
            // already executed on the current path masks `base`; and inside a
            // function body, top-level eager attachments also mask `base`
            // because the function runs after the file is sourced (without
            // promoting uncalled sibling functions' `library()` calls).
            None => {
                (self.package_facts.pre_attached.contains(package)
                    || self.executed_attachments.contains_key(package)
                    || (!self.runs_eagerly() && self.eager_attachments.contains(package)))
                    && self.package_must_attach_name(package, name, lookup)
            }
        }
    }

    /// Whether `package` belongs to the post-base fallback rung for `name`:
    /// it did not already run ahead of `base`, is not excluded by a
    /// namespace-only `import(pkg, except = ...)` directive, and its
    /// attachment selection may attach `name`.
    #[inline]
    fn package_in_fallback_rung(&self, package: &str, name: &str, lookup: StubLookup) -> bool {
        !self.package_masks_base(package, name, lookup)
            && !self.excluded_namespace_import(package, name)
            && self.package_may_attach_name(package, name, lookup)
    }

    /// Borrow a signature from `package` as a zero-clone `'static` [`StubSig`]
    /// when served from an embedded stub, falling back to `Owned` only for
    /// user-override stubs.
    #[inline]
    fn package_sig_fast(
        &self,
        package: &str,
        member: &str,
    ) -> Option<(StubSig, std::borrow::Cow<'static, str>)> {
        if let Some(user_stub) = self.user_stubs.get(package) {
            user_stub.functions.get(member).map(|sig| {
                (
                    StubSig::Owned(Box::new(sig.clone())),
                    std::borrow::Cow::Owned(package.to_owned()),
                )
            })
        } else {
            let static_pkg = ry_typeshed::load_package(package)?;
            let sig = static_pkg.functions.get(member)?;
            let pkg_name = static_pkg
                .package
                .as_deref()
                .map(std::borrow::Cow::Borrowed)
                .unwrap_or_else(|| std::borrow::Cow::Owned(package.to_owned()));
            Some((StubSig::Static(sig), pkg_name))
        }
    }

    /// Borrow a signature from `self.typeshed` as a zero-clone `'static`
    /// [`StubSig`] when using the embedded base database.
    #[inline]
    fn base_sig_fast(&self, member: &str) -> Option<StubSig> {
        if self.typeshed_is_embedded_base {
            ry_typeshed::load_base_cached()
                .ok()
                .and_then(|base| base.functions.get(member))
                .map(StubSig::Static)
        } else {
            self.typeshed
                .functions
                .get(member)
                .map(|sig| StubSig::Owned(Box::new(sig.clone())))
        }
    }

    /// Attached packages and the base database in R's search-path order.
    /// base database. Ordinary lookup reads this file's own search path,
    /// `bare_loaded`. Schema lookup reads `loaded`, the project-wide union,
    /// so declarative verbs resolve everywhere, like the dplyr NSE gating
    /// they share inference with.
    fn open_stubs<'s, 'n>(
        &'s self,
        name: &'n str,
        lookup: StubLookup,
    ) -> impl Iterator<Item = (&'s Typeshed, SchemaProvider, Option<&'s str>)> + use<'s, 'n> {
        let search = self.search_path_slice(lookup);
        let masks_base = move |package: &&str| self.package_masks_base(package, name, lookup);
        let fallback_rung =
            move |package: &&str| self.package_in_fallback_rung(package, name, lookup);
        let stub = |package: &'s str| {
            self.package_typeshed(package)
                .map(move |typeshed| (typeshed, SchemaProvider::Package, Some(package)))
        };
        let flags = self.typeshed.standard_symbol_flags(name);
        let placement = self.base_visibility_from_flags(name, flags, lookup);
        let base_ahead = placement.ahead;
        let base_in_r_search_path = placement.in_r_search_path;
        let base_at_baseenv = placement.visible && !base_ahead && !base_in_r_search_path;
        search
            .iter()
            .map(String::as_str)
            .filter(masks_base)
            .filter_map(stub)
            .chain(base_ahead.then_some((self.typeshed.as_ref(), SchemaProvider::Base, None)))
            .chain(base_at_baseenv.then_some((self.typeshed.as_ref(), SchemaProvider::Base, None)))
            .chain(
                search
                    .iter()
                    .map(String::as_str)
                    .filter(fallback_rung)
                    .filter_map(stub),
            )
            .chain(base_in_r_search_path.then_some((
                self.typeshed.as_ref(),
                SchemaProvider::Base,
                None,
            )))
    }

    /// Whether the file's namespace `import(package, except = ...)` statically
    /// excludes `name`, independent of search-path attachment state.
    fn namespace_import_excludes(&self, package: &str, name: &str) -> bool {
        self.package_facts
            .namespace_imports
            .as_ref()
            .and_then(|imports| imports.get(package))
            .is_some_and(|excluded| excluded.contains(name))
    }

    /// Whether `package` is a namespace-only `import(pkg, except = ...)` that
    /// excludes `name` (not also independently attached on the search path).
    pub(crate) fn excluded_namespace_import(&self, package: &str, name: &str) -> bool {
        self.namespace_import_excludes(package, name)
            && !self.package_facts.pre_attached.contains(package)
            && !self
                .attach_order
                .iter()
                .any(|seen| seen == package && !self.attachment_pending(seen))
    }

    /// Whether eager code is running before this file's own `library()`
    /// call for `package` has executed, so R has not attached it yet.
    pub(crate) fn attachment_pending(&self, package: &str) -> bool {
        self.runs_eagerly()
            && !self.package_facts.pre_attached.contains(package)
            && self.eager_attachments.contains(package)
            && !self.executed_attachments.contains_key(package)
    }

    /// Whether the code being inferred runs as the file is sourced, rather
    /// than in a function body that may run after every attachment.
    pub(crate) fn runs_eagerly(&self) -> bool {
        self.enclosing_formals.is_empty() && self.inferring.is_empty()
    }

    /// The `attached` packages in R's search-path order, most recently
    /// attached first: this file's `library()` calls in reverse source
    /// order, then the packages attached before the file runs (`ry.toml`,
    /// DESCRIPTION, testthat helpers), whose relative order ry cannot see,
    /// in the fixed [`Self::available_package_names`] order. Each package
    /// appears once.
    pub(crate) fn search_path<'s>(
        &'s self,
        attached: &'s HashSet<String>,
    ) -> impl Iterator<Item = &'s str> + 's {
        let in_file = |package: &str| self.attach_order.iter().any(|seen| seen == package);
        self.attach_order
            .iter()
            .rev()
            .map(String::as_str)
            .filter(|package| attached.contains(*package))
            .chain(
                self.available_package_names()
                    .filter(move |package| attached.contains(*package) && !in_file(package)),
            )
    }

    /// Every package with a stub, for scans that may reach an unattached
    /// package: this file's search path first, so an attached package masks
    /// the others as in R, then the rest in the fixed order.
    #[cfg(test)]
    pub(crate) fn package_scan_order(&self) -> impl Iterator<Item = &str> + '_ {
        let attached: &HashSet<String> = &self.bare_loaded;
        // An in-file attachment that has not run yet keeps its fixed-order
        // place, as on main, rather than outranking the packages before it.
        let prioritized =
            move |package: &str| attached.contains(package) && !self.attachment_pending(package);
        self.search_path_slice(StubLookup::Ordinary)
            .iter()
            .map(String::as_str)
            .filter(move |package| !self.attachment_pending(package))
            .chain(
                self.available_package_names()
                    .filter(move |package| !prioritized(package)),
            )
    }

    /// Resolve only signatures that declare checker schema semantics. Unlike
    /// ordinary call resolution, a same-named base function without an effect
    /// does not mask an attached package's declarative verb. Skips search-path
    /// and standard-package lookups completely when no loaded package declares
    /// `schema_effect` and `name` is not one of the four base schema verbs.
    pub(crate) fn resolve_schema_sig(&self, name: &str) -> Option<(StubSig, SchemaProvider)> {
        let exact =
            |pkg: &str, member: &str, op: QualifierOp| -> Option<(StubSig, SchemaProvider)> {
                if self.package_may_have_schema_effect(pkg)
                    && self
                        .package_typeshed_owns_qualified(pkg, member, op)
                        .is_some()
                    && let Some((sig, _)) = self.package_sig_fast(pkg, member)
                    && has_schema_semantics(&sig)
                {
                    return Some((sig, SchemaProvider::Package));
                }
                if self.typeshed.has_schema_effect_fn(member)
                    && self.base_database_owns_qualified(pkg, member, op)
                    && let Some(sig) = self.base_sig_fast(member)
                    && has_schema_semantics(&sig)
                {
                    return Some((sig, SchemaProvider::Base));
                }
                None
            };
        if let Some((pkg, member, op)) = split_qualified_op(name) {
            return exact(pkg, member, op);
        }
        if let Some(pkg) = self.imported_from.get(name) {
            return exact(pkg, name, QualifierOp::DoubleColon);
        }
        let base_candidate = self.typeshed.has_schema_effect_fn(name);
        if !self.loaded_has_schema_effect_package && !base_candidate {
            return None;
        }
        let search = self.search_path_slice(StubLookup::Schema);
        if self.loaded_has_schema_effect_package {
            for pkg in search {
                let pkg = pkg.as_str();
                if self.package_may_have_schema_effect(pkg)
                    && self.package_masks_base(pkg, name, StubLookup::Schema)
                    && let Some((sig, _)) = self.package_sig_fast(pkg, name)
                    && has_schema_semantics(&sig)
                {
                    return Some((sig, SchemaProvider::Package));
                }
            }
        }
        let placement = if base_candidate {
            let flags = self.typeshed.standard_symbol_flags(name);
            Some(self.base_visibility_from_flags(name, flags, StubLookup::Schema))
        } else {
            None
        };
        if let Some(placement) = placement
            && placement.visible
            && !placement.in_r_search_path
            && let Some(sig) = self.base_sig_fast(name)
            && has_schema_semantics(&sig)
        {
            return Some((sig, SchemaProvider::Base));
        }
        if self.loaded_has_schema_effect_package {
            for pkg in search {
                let pkg = pkg.as_str();
                if self.package_may_have_schema_effect(pkg)
                    && self.package_in_fallback_rung(pkg, name, StubLookup::Schema)
                    && let Some((sig, _)) = self.package_sig_fast(pkg, name)
                    && has_schema_semantics(&sig)
                {
                    return Some((sig, SchemaProvider::Package));
                }
            }
        }
        if let Some(placement) = placement
            && placement.in_r_search_path
            && let Some(sig) = self.base_sig_fast(name)
            && has_schema_semantics(&sig)
        {
            return Some((sig, SchemaProvider::Base));
        }
        None
    }

    /// Resolve a predicate declaration with exact callee provenance. Bare
    /// package helpers are accepted only when their predicate declaration is
    /// unambiguous across the candidate packages.
    pub(crate) fn resolve_predicate_sig(&self, name: &str) -> Option<FunctionSig> {
        let is_predicate = |signature: &&FunctionSig| signature.predicate.is_some();
        if crate::semantic_lists::has_double_colon(name) {
            return self
                .resolve_typeshed_sig(name)
                .filter(|signature| signature.predicate.is_some());
        }
        // An importFrom binding is one exact origin. Ambiguity counts
        // distinct origins, not the rungs that reach the same declaration.
        if let Some(package) = self.imported_from.get(name) {
            if let Some(sig) = self
                .package_typeshed_owns_qualified(package, name, QualifierOp::DoubleColon)
                .and_then(|typeshed| typeshed.functions.get(name))
            {
                return sig.predicate.is_some().then(|| sig.clone());
            }
            if self.base_database_owns_qualified(package, name, QualifierOp::DoubleColon) {
                return self
                    .typeshed
                    .functions
                    .get(name)
                    .filter(is_predicate)
                    .cloned();
            }
            return None;
        }
        // Each package appears once on the search path, so one declaration
        // cannot count twice.
        let mut predicates = self
            .open_stubs(name, StubLookup::Ordinary)
            .filter_map(|(typeshed, _, _)| typeshed.functions.get(name))
            .filter(is_predicate);
        let first = predicates.next()?;
        predicates.next().is_none().then(|| first.clone())
    }

    #[inline]
    fn package_may_have_datasets(&self, pkg: &str) -> bool {
        self.user_stubs.contains_key(pkg) || ry_typeshed::package_has_datasets(pkg)
    }

    /// Resolve a typed package value under the same provenance rules as
    /// function signatures. The legacy `datasets` map stores typed exported
    /// values as well as package datasets; unlike `functions`, these names are
    /// never callable.
    pub(crate) fn resolve_typeshed_value(&self, name: &str) -> Option<RType> {
        let exact = |pkg: &str, member: &str, op: QualifierOp| -> Option<&JsonRType> {
            if self.package_may_have_datasets(pkg)
                && let Some(val) = self
                    .package_typeshed_owns_qualified(pkg, member, op)
                    .and_then(|typeshed| typeshed.datasets.get(member))
            {
                return Some(val);
            }
            if let Some(val) = self.typeshed.datasets.get(member)
                && self.base_database_owns_qualified(pkg, member, op)
            {
                return Some(val);
            }
            None
        };
        if let Some((pkg, member, op)) = split_qualified_op(name) {
            return exact(pkg, member, op).map(json_rtype_to_rtype);
        }
        if let Some(pkg) = self.imported_from.get(name).map(String::as_str) {
            return exact(pkg, name, QualifierOp::DoubleColon).map(json_rtype_to_rtype);
        }
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_may_have_datasets(pkg)
                && self.package_masks_base(pkg, name, StubLookup::Ordinary)
                && let Some(val) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.datasets.get(name))
            {
                return Some(json_rtype_to_rtype(val));
            }
        }
        let base_val = self.typeshed.datasets.get(name);
        let placement = base_val.map(|_| {
            let flags = self.typeshed.standard_symbol_flags(name);
            self.base_visibility_from_flags(name, flags, StubLookup::Ordinary)
        });
        if let (Some(val), Some(p)) = (base_val, placement)
            && p.visible
            && !p.in_r_search_path
        {
            return Some(json_rtype_to_rtype(val));
        }
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_may_have_datasets(pkg)
                && self.package_in_fallback_rung(pkg, name, StubLookup::Ordinary)
                && let Some(val) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.datasets.get(name))
            {
                return Some(json_rtype_to_rtype(val));
            }
        }
        if let (Some(val), Some(p)) = (base_val, placement)
            && p.in_r_search_path
        {
            return Some(json_rtype_to_rtype(val));
        }
        None
    }

    /// Resolve a function signature by name in R's provenance order.
    /// Returns `None` when no stub knows the name.
    pub(crate) fn resolve_typeshed_sig(&self, name: &str) -> Option<FunctionSig> {
        self.resolve_typeshed_sig_ref(name).cloned()
    }

    /// [`Self::resolve_typeshed_sig`] without the clone, for read-only use.
    pub(crate) fn resolve_typeshed_sig_ref<'s>(&'s self, name: &str) -> Option<&'s FunctionSig> {
        let exact = |pkg: &str, member: &str, op: QualifierOp| {
            if let Some(sig) = self
                .package_typeshed_owns_qualified(pkg, member, op)
                .and_then(|typeshed| typeshed.functions.get(member))
            {
                return Some(sig);
            }
            if self.base_database_owns_qualified(pkg, member, op)
                && let Some(sig) = self.typeshed.functions.get(member)
            {
                return Some(sig);
            }
            None
        };
        if let Some((pkg, member, op)) = split_qualified_op(name) {
            return exact(pkg, member, op);
        }
        if let Some(pkg) = self.imported_from.get(name).map(String::as_str) {
            return exact(pkg, name, QualifierOp::DoubleColon);
        }
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_masks_base(pkg, name, StubLookup::Ordinary)
                && let Some(sig) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.functions.get(name))
            {
                return Some(sig);
            }
        }
        let base_sig = self.typeshed.functions.get(name);
        let placement = base_sig.map(|_| {
            let flags = self.typeshed.standard_symbol_flags(name);
            self.base_visibility_from_flags(name, flags, StubLookup::Ordinary)
        });
        if let (Some(sig), Some(p)) = (base_sig, placement)
            && p.visible
            && !p.in_r_search_path
        {
            return Some(sig);
        }
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_in_fallback_rung(pkg, name, StubLookup::Ordinary)
                && let Some(sig) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.functions.get(name))
            {
                return Some(sig);
            }
        }
        if let (Some(sig), Some(p)) = (base_sig, placement)
            && p.in_r_search_path
        {
            return Some(sig);
        }
        None
    }

    /// Zero-clone owned/static signature lookup returning both the resolved
    /// [`StubSig`] and the owning package name (`None` for the shared base
    /// database). Skips `standard_symbol_flags` completely when `member` is
    /// absent from `self.typeshed.functions`.
    pub(crate) fn resolve_typeshed_sig_fast(
        &self,
        name: &str,
    ) -> Option<(StubSig, Option<std::borrow::Cow<'static, str>>)> {
        let exact = |pkg: &str, member: &str, op: QualifierOp| {
            if self
                .package_typeshed_owns_qualified(pkg, member, op)
                .is_some()
                && let Some((sig, owner)) = self.package_sig_fast(pkg, member)
            {
                return Some((sig, Some(owner)));
            }
            if self.base_database_owns_qualified(pkg, member, op)
                && let Some(sig) = self.base_sig_fast(member)
            {
                return Some((sig, None));
            }
            None
        };
        if let Some((pkg, member, op)) = split_qualified_op(name) {
            return exact(pkg, member, op);
        }
        if let Some(pkg) = self.imported_from.get(name) {
            return exact(pkg, name, QualifierOp::DoubleColon);
        }
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_masks_base(pkg, name, StubLookup::Ordinary)
                && let Some((sig, owner)) = self.package_sig_fast(pkg, name)
            {
                return Some((sig, Some(owner)));
            }
        }
        let base_sig = self.base_sig_fast(name);
        let placement = base_sig.as_ref().map(|_| {
            let flags = self.typeshed.standard_symbol_flags(name);
            self.base_visibility_from_flags(name, flags, StubLookup::Ordinary)
        });
        if let (Some(sig), Some(p)) = (&base_sig, placement)
            && p.visible
            && !p.in_r_search_path
        {
            return Some((sig.clone(), None));
        }
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_in_fallback_rung(pkg, name, StubLookup::Ordinary)
                && let Some((sig, owner)) = self.package_sig_fast(pkg, name)
            {
                return Some((sig, Some(owner)));
            }
        }
        if let (Some(sig), Some(p)) = (base_sig, placement)
            && p.in_r_search_path
        {
            return Some((sig, None));
        }
        None
    }

    /// Resolve a function signature together with the package stub that owns
    /// it (`None` for the shared base database).
    pub(crate) fn resolve_typeshed_sig_with_package<'a>(
        &'a self,
        name: &'a str,
    ) -> Option<(&'a FunctionSig, Option<&'a str>)> {
        let exact = |pkg: &'a str, member: &'a str, op: QualifierOp| {
            if let Some(sig) = self
                .package_typeshed_owns_qualified(pkg, member, op)
                .and_then(|typeshed| typeshed.functions.get(member))
            {
                return Some((sig, Some(pkg)));
            }
            if self.base_database_owns_qualified(pkg, member, op)
                && let Some(sig) = self.typeshed.functions.get(member)
            {
                return Some((sig, None));
            }
            None
        };
        if let Some((pkg, member, op)) = split_qualified_op(name) {
            return exact(pkg, member, op);
        }
        if let Some(pkg) = self.imported_from.get(name).map(String::as_str) {
            return exact(pkg, name, QualifierOp::DoubleColon);
        }
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_masks_base(pkg, name, StubLookup::Ordinary)
                && let Some(sig) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.functions.get(name))
            {
                return Some((sig, Some(pkg)));
            }
        }
        let base_sig = self.typeshed.functions.get(name);
        let placement = base_sig.map(|_| {
            let flags = self.typeshed.standard_symbol_flags(name);
            self.base_visibility_from_flags(name, flags, StubLookup::Ordinary)
        });
        if let (Some(sig), Some(p)) = (base_sig, placement)
            && p.visible
            && !p.in_r_search_path
        {
            return Some((sig, None));
        }
        for pkg in search {
            let pkg = pkg.as_str();
            if self.package_in_fallback_rung(pkg, name, StubLookup::Ordinary)
                && let Some(sig) = self
                    .package_typeshed(pkg)
                    .and_then(|typeshed| typeshed.functions.get(name))
            {
                return Some((sig, Some(pkg)));
            }
        }
        if let (Some(sig), Some(p)) = (base_sig, placement)
            && p.in_r_search_path
        {
            return Some((sig, None));
        }
        None
    }

    /// Visit `embedded_candidates` (which must be sorted in `known_packages()`
    /// byte order) merged with `self.user_stubs` in exact
    /// [`Self::available_package_names`] order: all eligible known packages
    /// (embedded candidates plus known-package user overrides) in sorted order
    /// first, followed by unknown user-stub packages in sorted order.
    ///
    /// When `self.user_stubs` is empty, iterates `embedded_candidates` directly
    /// with zero allocation or extra checks.
    pub(crate) fn find_in_available_packages<T>(
        &self,
        embedded_candidates: &[&'static str],
        mut f: impl FnMut(&str) -> Option<T>,
    ) -> Option<T> {
        if self.user_stubs.is_empty() {
            for &pkg in embedded_candidates {
                if let Some(found) = f(pkg) {
                    return Some(found);
                }
            }
            return None;
        }
        let mut emb_idx = 0;
        let mut known_overrides = self
            .user_stubs
            .keys()
            .map(String::as_str)
            .filter(|pkg| *pkg != "base" && ry_typeshed::is_known_package(pkg))
            .peekable();
        while emb_idx < embedded_candidates.len() || known_overrides.peek().is_some() {
            let next_pkg = match (
                embedded_candidates.get(emb_idx).copied(),
                known_overrides.peek().copied(),
            ) {
                (Some(e), Some(u)) => match e.cmp(u) {
                    std::cmp::Ordering::Less => {
                        emb_idx += 1;
                        e
                    }
                    std::cmp::Ordering::Greater => {
                        known_overrides.next();
                        u
                    }
                    std::cmp::Ordering::Equal => {
                        emb_idx += 1;
                        known_overrides.next();
                        e
                    }
                },
                (Some(e), None) => {
                    emb_idx += 1;
                    e
                }
                (None, Some(u)) => {
                    known_overrides.next();
                    u
                }
                (None, None) => unreachable!(),
            };
            if let Some(found) = f(next_pkg) {
                return Some(found);
            }
        }
        for pkg in self.user_stubs.keys().map(String::as_str) {
            if pkg != "base"
                && !ry_typeshed::is_known_package(pkg)
                && let Some(found) = f(pkg)
            {
                return Some(found);
            }
        }
        None
    }

    /// Inherit declarative NSE metadata when a source package defines an S3
    /// method without a static NAMESPACE import or registration. Packages such
    /// as dtplyr install several methods dynamically during `.onLoad()`, but a
    /// `<generic>.<class>` definition is still enough to connect the method to
    /// a unique shipped generic signature.
    pub(crate) fn resolve_user_s3_inherited_sig_fast(&self, generic: &str) -> Option<StubSig> {
        let has_method = self.fn_table.functions.has_method_prefix(generic)
            || self
                .fn_table
                .s3_methods
                .keys()
                .any(|(registered_generic, _)| registered_generic == generic)
            || self
                .external_s3_methods
                .iter()
                .any(|(registered_generic, _)| registered_generic == generic);
        if !has_method {
            return None;
        }
        let embedded_candidates = ry_typeshed::embedded_eval_packages_for(generic);
        if embedded_candidates.is_empty() && self.user_stubs.is_empty() {
            return None;
        }
        // Check attached (non-pending) packages in search-path order first,
        // matching `package_scan_order()`, while skipping stubs that cannot
        // declare a non-empty `eval` map for `generic`.
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            if self.attachment_pending(pkg) {
                continue;
            }
            if !self.user_stubs.contains_key(pkg)
                && embedded_candidates.binary_search(&pkg).is_err()
            {
                continue;
            }
            if let Some((sig, _)) = self.package_sig_fast(pkg, generic)
                && !sig.eval.is_empty()
            {
                return Some(sig);
            }
        }
        // Then scan remaining embedded candidates and user stubs in exact
        // `available_package_names()` order: known packages in sorted order
        // (merging known-package overrides), then unknown user stubs.
        let is_prioritized =
            |pkg: &str| self.bare_loaded.contains(pkg) && !self.attachment_pending(pkg);
        self.find_in_available_packages(embedded_candidates, |pkg| {
            if is_prioritized(pkg) {
                return None;
            }
            self.package_sig_fast(pkg, generic)
                .map(|(sig, _)| sig)
                .filter(|sig| !sig.eval.is_empty())
        })
    }

    // Whether any package (base, loaded, or explicitly qualified)
    // provides a function named `name`. Used by the RY070 path to
    // implement R's function/value namespace separation (a non-function
    // binding is skipped at a call site if a same-named function exists
    // somewhere). Mirrors [`resolve_typeshed_sig`] plus the FnTable.
    pub(crate) fn has_function_anywhere(&self, name: &str) -> bool {
        self.has_external_function(name)
            || self.fn_table.functions.binds(name)
            || self.fn_table.callable_vars.contains(name)
            || self.fn_table.functions.s4().may_bind_generic(name)
    }

    /// Function candidates outside the current project's execution frame.
    pub(crate) fn has_external_function(&self, name: &str) -> bool {
        // A qualified name reads its package's own stub without the base
        // database mapping. Its full spelling still reaches the open rungs,
        // where base defines `::` and `:::`.
        split_qualified_op(name).is_some_and(|(package, member, op)| {
            self.package_typeshed_owns_qualified(package, member, op)
                .is_some_and(|typeshed| typeshed.functions.contains_key(member))
                || (self.base_database_owns_qualified(package, member, op)
                    && (self.typeshed.functions.contains_key(member)
                        || self.typeshed.has_ambient_function(member)))
        }) || (self.typeshed.has_ambient_function(name)
            && self.base_database_symbol_visible_bare(name, StubLookup::Ordinary))
            // Treat externally supplied names, including NAMESPACE imports,
            // as possible function candidates outside the local value
            // namespace.
            || self.external_bindings.contains(name)
            || self.is_selectively_attached_binding(name)
            || (self.typeshed.functions.contains_key(name)
                && self.base_database_symbol_visible_bare(name, StubLookup::Ordinary))
            || self.open_search_path_has_function(name)
    }

    fn open_search_path_has_function(&self, name: &str) -> bool {
        let search = self.search_path_slice(StubLookup::Ordinary);
        for pkg in search {
            let pkg = pkg.as_str();
            let masks = self.package_masks_base(pkg, name, StubLookup::Ordinary);
            if (masks
                || (!self.excluded_namespace_import(pkg, name)
                    && self.package_may_attach_name(pkg, name, StubLookup::Ordinary)))
                && self
                    .package_typeshed(pkg)
                    .is_some_and(|typeshed| typeshed.functions.contains_key(name))
            {
                return true;
            }
        }
        false
    }

    pub(crate) fn resolves_user_s3_dispatch(&self, generic: &str, first: &RType) -> bool {
        self.user_s3_dispatch_return(generic, first).is_some()
    }

    /// Extra argument-matching flexibility contributed by in-scope S3 methods
    /// for an unqualified generic call (#346).
    ///
    /// When a project or its `NAMESPACE` defines/registers S3 methods for a
    /// generic whose same-named base stub has no `...` (such as
    /// `generics::intersect` with `intersect.tbl_lazy(x, y, copy = "none", ..., all = FALSE)`),
    /// an unqualified call may dispatch to those methods instead of base.
    pub(crate) fn s3_method_arity_support(&self, generic: &str) -> S3MethodAritySupport {
        let mut method_formals: Vec<Vec<String>> = Vec::new();
        let mut seen = HashSet::new();
        let prefix = format!("{generic}.");

        let inspect_fn = |name: &str,
                          seen: &mut HashSet<String>,
                          out: &mut Vec<Vec<String>>,
                          open: &mut bool,
                          require_fn: bool| {
            if !seen.insert(name.to_string()) {
                return;
            }
            if let Some(user_fn) = self.fn_table.functions.live_by_raw(name) {
                if user_fn.params.iter().any(|p| p.name == "...") {
                    *open = true;
                } else {
                    out.push(user_fn.params.iter().map(|p| p.name.clone()).collect());
                }
            } else if require_fn {
                // External S3method() registration whose implementation is not
                // a live project function: its formals may accept `...` or
                // method-specific arguments.
                *open = true;
            }
        };

        let mut open = false;
        for (reg_generic, class) in self.fn_table.s3_methods.keys() {
            if reg_generic == generic {
                let name = format!("{generic}.{class}");
                inspect_fn(&name, &mut seen, &mut method_formals, &mut open, true);
                if open {
                    return S3MethodAritySupport::Open;
                }
            }
        }
        for (reg_generic, class) in &self.external_s3_methods {
            if reg_generic == generic {
                let explicit = self
                    .external_s3_method_functions
                    .get(&(reg_generic.clone(), class.clone()));
                let fallback;
                let name = match explicit {
                    Some(fun) => fun.as_str(),
                    None => {
                        fallback = format!("{generic}.{class}");
                        fallback.as_str()
                    }
                };
                inspect_fn(name, &mut seen, &mut method_formals, &mut open, true);
                if open {
                    return S3MethodAritySupport::Open;
                }
            }
        }
        for registered in &self.fn_table.registered_s3_methods {
            if registered.starts_with(&prefix) {
                inspect_fn(registered, &mut seen, &mut method_formals, &mut open, true);
                if open {
                    return S3MethodAritySupport::Open;
                }
            }
        }
        if method_formals.is_empty() {
            S3MethodAritySupport::None
        } else {
            S3MethodAritySupport::Methods(method_formals)
        }
    }

    /// Check literal binding names without interpreting `::` as qualification.
    /// Escaped spellings stay conservative until the parser decodes them.
    pub(crate) fn literal_bindings_may_be_shadowed<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        assigned: &HashSet<String>,
        scope: &Scope,
    ) -> bool {
        self.literal_bindings_may_shadow_package(names, assigned, scope, "base")
    }

    pub(crate) fn literal_bindings_may_shadow_package<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        assigned: &HashSet<String>,
        scope: &Scope,
        expected_package: &str,
    ) -> bool {
        if self.fn_table.has_escaped_binding_names
            || self.escaped_external_bindings
            || scope.bindings.has_escaped_names()
            || assigned.iter().any(|name| name.contains('\\'))
        {
            return true;
        }
        names.into_iter().any(|name| {
            assigned.contains(name)
                || scope.get(name).is_some()
                || self.fn_table.functions.binds(name)
                || self.fn_table.known_vars.contains(name)
                || self
                    .imported_from
                    .get(name)
                    .is_some_and(|package| package != expected_package)
                || (self.external_bindings.contains(name) && !self.imported_from.contains_key(name))
        })
    }

    /// Whether an attached package may supply `name` ahead of base.
    /// Package `R/` code without whole-package imports looks up base before
    /// the search path, so there only an unknown search path can.
    pub(crate) fn search_path_may_mask_base_name(&self, name: &str, scope: &Scope) -> bool {
        scope.has_open_search_path()
            || self.selective_attached_bindings.contains(name)
            || (!self.package_facts.base_before_search_path
                && self
                    .bare_loaded
                    .iter()
                    .any(|pkg| self.package_may_attach_name(pkg, name, StubLookup::Ordinary)))
    }

    /// Lenient variant of [`Self::resolves_to_base`]: same resolution
    /// order minus the search-path guard, because a loaded package rarely
    /// redefines `list` or `length`.
    pub(crate) fn resolves_to_base_lenient(&self, name: &str, scope: &Scope) -> bool {
        self.resolves_to_base_impl(name, scope, false)
    }

    /// [`Self::resolves_to_base_lenient`] for a built-in guard callee
    /// (`is.null`, `length`, ...), extended to quoted bindings, which that
    /// check matches only by raw spelling, and to top-level bindings ry
    /// cannot show hold data.
    pub(crate) fn guard_callee_resolves_to_base(&self, name: &str, scope: &Scope) -> bool {
        if crate::semantic_lists::has_double_colon(name) {
            return self.resolves_to_base_lenient(name, scope);
        }
        crate::infer::with_quoted(b'`', name, |quoted| {
            self.resolves_to_base_lenient(name, scope)
                && self.resolves_to_base_lenient(quoted, scope)
                && !self.top_level_binding_may_be_function([name, quoted], scope)
        })
    }

    /// Whether a top-level binding of a symbol, under either of its
    /// `spellings` (`length`, `` `length` ``), may hold a function. R skips a
    /// binding that holds data when it looks up a call head, so only a value
    /// ry knows to be data is safe.
    fn top_level_binding_may_be_function(&self, spellings: [&str; 2], scope: &Scope) -> bool {
        use ry_core::types::Mode;
        let table = &self.fn_table;
        if !spellings
            .iter()
            .any(|spelling| table.known_vars.contains(*spelling))
        {
            return false;
        }
        let mut values = spellings
            .iter()
            .filter_map(|spelling| scope.get(spelling))
            .peekable();
        spellings
            .iter()
            .any(|spelling| table.callable_vars.contains(*spelling))
            || values.peek().is_none()
            || values.any(|ty| {
                !matches!(
                    ty.mode,
                    Mode::Logical
                        | Mode::Integer
                        | Mode::Double
                        | Mode::Complex
                        | Mode::Character
                        | Mode::Raw
                        | Mode::List
                        | Mode::Null
                        | Mode::Environment
                        | Mode::Language
                )
            })
    }

    /// Whether the callee `name` resolves to `base::bare_name` at this call
    /// site, given the current lexical scope and project metadata.
    ///
    /// The canonical base-call resolution operation: callers ask this
    /// method instead of duplicating the lookup order.
    ///
    /// Lookup order (first match decides):
    ///
    /// 1. `base::name` or `base:::name` → resolves to base (explicit).
    /// 2. `otherpkg::name` → does not resolve to base.
    /// 3. A lexical parameter binding of `name` → shadowed.
    /// 4. A lexical function binding of `name` → shadowed.
    /// 5. A project `fn_table` definition of `name` → shadowed.
    /// 6. `importFrom(base, name)` → resolves to base.
    /// 7. Any other external binding or `importFrom` source → shadowed.
    /// 8. A search path that may mask base (see
    ///    [`Self::search_path_may_mask_base`]) → cannot prove base resolution.
    /// 9. Otherwise the bare name falls through to base.
    pub(crate) fn resolves_to_base(&self, name: &str, scope: &Scope) -> bool {
        self.resolves_to_base_impl(name, scope, true)
    }

    /// Whether a local or project binding of the bare call head `name` may be
    /// the function R calls, ahead of any same-named package function: the
    /// call-head rule ([`Scope::binding_may_be_callee`]) plus nested and
    /// project function definitions, which call-head resolution selects
    /// separately.
    pub(crate) fn call_head_bound_locally(&self, name: &str, scope: &Scope) -> bool {
        scope.is_lexical_function(name)
            || scope.binding_may_be_callee(name)
            || self.fn_table.functions.binds(name)
    }

    /// Whether this checker's file namespace (`NAMESPACE` `importFrom` or
    /// external bindings) may mask a bare base function `name` (#996, #1007,
    /// #1014).
    pub(crate) fn namespace_may_mask_base(&self, name: &str) -> bool {
        self.imported_from
            .get(name)
            .is_some_and(|package| package != "base")
            || (self.external_bindings.contains(name)
                && self.imported_from.get(name).map(String::as_str) != Some("base"))
    }

    /// Whether this checker's file namespace (`NAMESPACE` `importFrom` or
    /// external bindings) may mask bare `return(...)` (#1007).
    pub(crate) fn namespace_may_mask_return(&self) -> bool {
        self.namespace_may_mask_base("return")
    }

    /// Whether a project or namespace binding may mask bare `return(...)` at
    /// run time (#1007).
    pub(crate) fn return_may_be_masked(&self) -> bool {
        let superassigned = self
            .namespace_superassigned
            .as_deref()
            .unwrap_or(&self.fn_table.superassigned);
        let bound_in = |set: &HashSet<String>| set.contains("return") || set.contains("`return`");
        bound_in(&self.known_vars)
            || bound_in(superassigned)
            || self.fn_table.capture_writes.names.contains("return")
            || self.fn_table.capture_writes.names.contains("`return`")
            || self.namespace_may_mask_return()
    }

    /// Whether bare `return(...)` may be masked in the defining environment of
    /// a callable from `source_package` (a package's `R/` namespace when
    /// `Some`, or the current script/checker environment when `None`) (#1007).
    pub(crate) fn return_may_be_masked_for(&self, source_package: Option<&str>) -> bool {
        if let (Some(package), Some(masked_packages)) =
            (source_package, &self.return_masked_packages)
        {
            return masked_packages.contains(package);
        }
        self.return_may_be_masked()
    }

    /// Whether a call head selects a local or project binding instead of a
    /// package function: [`Self::call_head_bound_locally`] for a bare head
    /// under its plain or backquoted spelling. `` `f`(...) `` arrives as
    /// "`f`" and a plain `f <- function()` binds "f", so both spellings are
    /// derived from the plain symbol. R selects the head before any builtin
    /// semantics apply, so a masked head is an ordinary call (#933).
    pub(crate) fn call_head_binding(
        &self,
        semantic_name: &str,
        lookup_name: &str,
        scope: &Scope,
    ) -> CallHeadBinding {
        let plain = lookup_name.trim_matches('`');
        let local = !crate::semantic_lists::has_double_colon(semantic_name)
            && (self.call_head_bound_locally(plain, scope)
                || ((scope.has_quoted_bindings()
                    || self.fn_table.functions.has_quoted_spelling(plain))
                    && crate::infer::with_quoted(b'`', plain, |quoted| {
                        self.call_head_bound_locally(quoted, scope)
                    })));
        if local {
            CallHeadBinding::Local
        } else {
            CallHeadBinding::Unmasked
        }
    }

    /// Whether any local or project binding under a qualified spelling
    /// (`` `pkg::f` ``) may be what an access selects instead of the
    /// namespace member, in value or call position alike (RY123): the
    /// union of the lexical-definition and call-head rules, so both
    /// syntactic positions suppress on the same evidence.
    pub(crate) fn qualified_name_bound_locally(&self, name: &str, scope: &Scope) -> bool {
        scope.lexical_definition(name).is_some() || self.call_head_bound_locally(name, scope)
    }

    /// Shared body of the two base-resolution predicates. `guard_search_path`
    /// toggles step 8 of the documented lookup order: the strict variant
    /// refuses to conclude base resolution while an attached package may
    /// mask base, the lenient one allows it.
    fn resolves_to_base_impl(&self, name: &str, scope: &Scope, guard_search_path: bool) -> bool {
        // (a) Explicit base:: qualification.
        if crate::semantic_lists::has_double_colon(name) {
            return crate::semantic_lists::is_base_qualified(name);
        }

        // (b) Lexical shadowing: only callable or parameter bindings shadow
        // a base function at a call site. R's call-position lookup would
        // error on a non-function parameter, but the checker conservatively
        // treats parameters as potentially callable. A non-parameter data
        // binding does not shadow — `c <- 1L; c(a = 1)` still calls base::c
        // (mirrors infer_call's existing skip-non-function-binding rule).
        if scope.is_lexical_function(name) {
            return false;
        }
        if let Some(ty) = scope.get(name)
            && (matches!(ty.mode, ry_core::types::Mode::Function) || scope.is_parameter(name))
        {
            return false;
        }

        // (c) fn_table shadowing.
        if self.fn_table.functions.binds(name) {
            return false;
        }

        // (d) external_bindings / imported_from.
        // An explicit importFrom(base, name) is authoritative.
        if let Some(pkg) = self.imported_from.get(name) {
            return pkg == "base";
        }
        if self.external_bindings.contains(name) {
            return false;
        }

        // (e) An attached or unknown package may shadow.
        if guard_search_path && self.search_path_may_mask_base_name(name, scope) {
            return false;
        }

        // The bare name falls through to base.
        true
    }

    /// Whether `generic` names a project function whose whole body is
    /// `UseMethod("<generic>")`, so it dispatches on its first argument.
    pub(crate) fn is_user_generic(&self, generic: &str) -> bool {
        self.fn_table
            .functions
            .live_named(generic)
            .is_some_and(|function| {
                matches!(&*function.body, [Stmt::Expr(Expr::Call { args, .. })] if args.len() == 1)
                    && usemethod_generic_name(&function.body).as_deref() == Some(generic)
            })
    }

    /// Whether the project binds any `<generic>.<class>` method for a
    /// project generic, which makes the project own its dispatch surface.
    pub(crate) fn has_user_generic_method(&self, generic: &str) -> bool {
        self.is_user_generic(generic)
            && self
                .fn_table
                .functions
                .names()
                .chain(&self.fn_table.known_vars)
                .any(|name| {
                    name.strip_prefix(generic)
                        .and_then(|rest| rest.strip_prefix('.'))
                        .is_some_and(|class| !class.is_empty())
                })
    }

    /// Whether R's dispatcher runs the literal bound to `name` at `span` as an
    /// S3 method, giving it [`crate::infer::insert_s3_dispatch_context`]. Its
    /// name is `generic.class` for a base, operator, or NAMESPACE-registered
    /// generic, or a top-level `evalqOnLoad()` registration names `name`,
    /// whose only binding is this global literal (#348). The proof ignores
    /// writes no name summarizes (`do.call()`, `eval()`), which lubridate
    /// makes elsewhere.
    pub(crate) fn runs_as_s3_method(&self, name: &str, path: &str, span: Span) -> bool {
        let name = semantic_argument_name(name);
        let method_of = |generic: &str| {
            name.strip_prefix(generic)
                .and_then(|rest| rest.strip_prefix('.'))
                .filter(|class| !class.is_empty())
        };
        let table = &self.fn_table;
        let key = (path.to_string(), span.start, span.end);
        split_s3_method_name(name, &self.typeshed.globals).is_some()
            || semantic_lists::OPERATORS
                .iter()
                .chain(&["!", "&", "|", "%*%", "[", "[[", "$", "[<-", "[[<-", "$<-"])
                .any(|generic| method_of(generic).is_some())
            || self
                .external_s3_methods
                .iter()
                .any(|(generic, class)| method_of(generic) == Some(class))
            || self
                .external_s3_method_functions
                .values()
                .any(|fun| fun == name)
            || (table.registered_s3_methods.contains(name)
                && !["registerS3method", ".S3method", "evalqOnLoad"]
                    .iter()
                    .any(|function| table.known_vars.contains(*function))
                && table.functions.has_single_definition(name)
                && !table.unrecorded_global_literals.contains(name)
                // `` `hel\x70er` `` may rebind `helper` unseen.
                && !table.has_escaped_binding_names
                && table
                    .capture_literal_bindings
                    .get(name)
                    .is_some_and(|literals| literals.len() == 1 && literals.contains(&key)))
    }

    pub(crate) fn user_s3_dispatch_return(&self, generic: &str, first: &RType) -> Option<RType> {
        self.user_s3_dispatch(generic, first)
            .map(|(result, _)| result)
    }

    /// [`Self::user_s3_dispatch_return`] with the project method the
    /// receiver's class selects, when a project literal is selected.
    pub(crate) fn user_s3_dispatch(
        &self,
        generic: &str,
        first: &RType,
    ) -> Option<(RType, Option<SelectedMethod<'_>>)> {
        for (class_index, class) in first
            .class
            .names
            .iter()
            .take(first.class.len as usize)
            .enumerate()
            .filter_map(|(index, class)| class.as_deref().map(|class| (index, class)))
        {
            if let Some(custom_fun) = self
                .external_s3_method_functions
                .get(&(generic.to_string(), class.to_string()))
            {
                // When 3-arg `S3method(generic, class, fun)` names an explicit
                // function, R dispatches to `fun` rather than `generic.class`.
                // Never fall back to `generic.class` if `fun` is unavailable.
                let function = self.fn_table.functions.live_named(custom_fun);
                let result = function.map_or_else(RType::unknown, |function| {
                    self.read_return_slot(function.return_slot)
                });
                let selected = function.map(|function| SelectedMethod {
                    name: std::borrow::Cow::Borrowed(custom_fun),
                    site: MethodSite::Literal(function),
                    class_index,
                });
                return Some((dispatch_result(first.class.guarded, result), selected));
            }
            let name = format!("{generic}.{class}");
            if let Some(function) = self.fn_table.functions.live_named(&name) {
                let result = self.read_return_slot(function.return_slot);
                let selected = SelectedMethod {
                    name: std::borrow::Cow::Owned(name),
                    site: MethodSite::Literal(function),
                    class_index,
                };
                return Some((dispatch_result(first.class.guarded, result), Some(selected)));
            }
            if let Some(slot) = self
                .fn_table
                .s3_methods
                .get(&(generic.to_string(), class.to_string()))
            {
                let result = self.read_return_slot(*slot);
                let selected = SelectedMethod {
                    name: std::borrow::Cow::Owned(name),
                    site: MethodSite::Slot(*slot),
                    class_index,
                };
                return Some((dispatch_result(first.class.guarded, result), Some(selected)));
            }
        }
        // A registration proves that a method exists, not that this receiver
        // selects it. Even a single registered method can coexist with a
        // default method or methods outside the analyzed package.
        self.external_s3_methods
            .iter()
            .any(|(registered_generic, _)| registered_generic == generic)
            .then(|| (RType::unknown(), None))
    }

    /// The one project literal whose return is `slot`; `None` when no
    /// literal or several share it. One literal bound under several names
    /// (`f <- g <- function() ...`) counts once. Scans the function table,
    /// so only the use capture calls it.
    pub(crate) fn function_with_return_slot(
        &self,
        slot: usize,
    ) -> Option<&crate::fn_table::UserFn> {
        let mut functions = self
            .fn_table
            .functions
            .names()
            .filter_map(|name| self.fn_table.functions.live_named(name))
            .filter(|function| function.return_slot == slot);
        let function = functions.next()?;
        functions
            .all(|other| {
                other.source_path == function.source_path
                    && other.definition_span == function.definition_span
            })
            .then_some(function)
    }

    pub(crate) fn emit(
        &mut self,
        severity: Severity,
        span: Span,
        code: &'static str,
        msg: impl Into<String>,
    ) {
        self.emit_related(severity, span, code, msg, Vec::new());
    }

    /// Whether a finding at `span` with `severity` sits inside an
    /// assertion probe that demotes it (#344): any containing
    /// error-assertion probe, or a warning-assertion probe for a
    /// non-error finding (a warning assertion does not catch an
    /// error, so a proven error inside it stays full confidence).
    pub(crate) fn probe_demotes(&self, span: Span, severity: Severity) -> bool {
        self.assertion_probe_spans.iter().any(|(probe, kind)| {
            probe.start <= span.start && span.end <= probe.end && kind.demotes(severity)
        })
    }

    /// [`Checker::emit`] with secondary locations the caller has proven.
    pub(crate) fn emit_related(
        &mut self,
        severity: Severity,
        span: Span,
        code: &'static str,
        msg: impl Into<String>,
        related: Vec<crate::Related>,
    ) {
        if self.discarding || self.in_dead_arm {
            // Pass 2 (fixpoint) and closure-signature building run the
            // single inference engine in "discarding" mode: types are
            // computed but no diagnostics are recorded. This keeps pass 2
            // from double-emitting (diagnostics are produced in pass 3
            // against the refined FnTable). A literal `if`'s untaken arm
            // is walked for its bindings but R never evaluates it.
            return;
        }
        let mut diagnostic =
            Diagnostic::new(severity, span, &self.path, code, msg).with_related(related);
        // An intentional error probe (`expect_error(1 + "")`, issue #344)
        // makes the finding true but unactionable: demote it one
        // confidence tier, as non-source paths are demoted in
        // post-processing. Severity is unchanged, so the finding stays
        // visible until a `--min-confidence` threshold filters it. Only
        // a span inside the probe argument counts; the wrapper call
        // itself and its other arguments keep full confidence.
        if self.probe_demotes(diagnostic.span, severity) {
            diagnostic.confidence = diagnostic.confidence.demote();
        }
        self.diagnostics.push(diagnostic);
    }

    /// Slice the exact parser input. Messages that quote source spelling
    /// (e.g. RY102's `"name" = ...` hint) use AST spans and this source
    /// seam; they never recover text from a diagnostic message field or
    /// attempt to pretty-print an AST.
    pub(crate) fn source_text(&self, span: Span) -> Option<&str> {
        self.source.get(span.start..span.end)
    }

    // Surface report-input boundaries (RY120/RY121) as warnings, then
    // parse errors collected by `RParser` as `RY000` (syntax-error)
    // diagnostics. Each tree-sitter `ERROR` / `MISSING`
    // node becomes one diagnostic, and each native-pipe right-hand side
    // that base R's parser rejects (tree-sitter accepts it; see
    // `SourceFile::syntax_violations`) becomes one more. Always emitted,
    // regardless of the checker's other findings: a broken region of
    // input is the primary signal that the file is malformed.
    // Conversely, when any parse error exists, `emit_diagnostics`
    // suppresses the semantic rules' output for the whole file:
    // diagnostics derived from a recovered tree are artifacts of parser
    // repair, and RY000 already covers the file (issue #380). Syntax
    // violations are collected from error-free trees, so the file's other
    // diagnostics remain real, except for the `misparsed` ones (#841)
    // where the tree itself misreads the region.
    pub(crate) fn emit_parse_errors(&mut self, file: &SourceFile) {
        for issue in &file.input_issues {
            self.emit(
                Severity::Warning,
                issue.span,
                issue.code,
                issue.message.clone(),
            );
        }
        for span in &file.parse_errors {
            self.emit(
                Severity::Error,
                *span,
                "RY000",
                "syntax error: unparseable region (recovered tree may be unreliable)",
            );
        }
        for violation in &file.syntax_violations {
            self.emit(
                Severity::Error,
                violation.span,
                "RY000",
                violation.message.clone(),
            );
        }
    }

    // Surface encoding problems found while decoding the file from disk
    // as `RY000` (encoding) diagnostics, mirroring R's parser. Returns
    // whether the file was flagged, so `emit_diagnostics` can suppress
    // the semantic rules for it exactly like it does for recovered trees
    // (#380).
    //
    // A leading UTF-8 BOM comes first (#474): the BOM is valid UTF-8
    // (the decoded text keeps it as a leading U+FEFF character), but R's
    // parser still rejects the file with "unexpected input" at 1:1 in
    // every execution context except `parse(keep.source = TRUE)`. Unlike
    // invalid bytes, position is everything: a U+FEFF anywhere else in
    // the file is an ordinary character R accepts, so this is a flag on
    // the file rather than a span to tolerate per-site. Even a
    // comment-only file is rejected (verified against R 4.6.1), so no
    // comment tolerance applies. R reports the BOM before anything else,
    // so it takes precedence over invalid-UTF-8 spans in the same file:
    // one RY000 per file, at 1:1.
    //
    // Invalid UTF-8 (#376) otherwise mirrors `parse()` in R failing with
    // "invalid multibyte character in parser" instead of checking clean.
    // R's lexer scans comments and `%...%` special-operator tokens as
    // raw bytes without multibyte validation, so spans contained in
    // either do not count; a legacy file whose non-ASCII bytes only
    // decorate comments or accented user operators stays clean, exactly
    // like R. One diagnostic per file at the first surviving span: R
    // reports the first invalid multibyte character and stops, and a
    // transcoded file can otherwise produce one span per legacy byte.
    pub(crate) fn emit_encoding_diagnostics(&mut self, file: &SourceFile) -> bool {
        if file.leading_bom {
            // The BOM occupies decoded bytes 0..3 on row 0, column 0.
            // Withhold the fix when the file also has invalid UTF-8 bytes
            // because CLI `--fix` refuses to rewrite transcoded files.
            let allow_fix = file.invalid_utf8.is_empty();
            self.emit_fixable(
                Severity::Error,
                Span::new(0, 3, 0, 0),
                "RY000",
                "unexpected input at 1:1: file starts with a UTF-8 byte order mark (R's parser rejects it)".to_string(),
                Vec::new(),
                |source, path| allow_fix.then(|| crate::fixes::remove_bom(source, path)).flatten(),
            );
            return true;
        }
        let Some(span) = file
            .invalid_utf8
            .iter()
            .find(|span| !tolerated_by_rs_lexer(file, **span))
        else {
            return false;
        };
        self.emit(
            Severity::Error,
            *span,
            "RY000",
            "invalid multibyte character: source file is not valid UTF-8 (R's parser rejects it)",
        );
        true
    }
}

fn has_schema_semantics(signature: &FunctionSig) -> bool {
    let has_mask_eval = signature
        .eval
        .values()
        .any(|mode| matches!(mode, EvalMode::DataMask | EvalMode::TidySelect));
    has_mask_eval
        || matches!(
            signature.schema_effect,
            Some(SchemaEffect::Join | SchemaEffect::Pivot)
        )
}

/// Zero-clone handle to a resolved typeshed [`FunctionSig`]: embedded base and
/// package stubs return `'static` references, while custom user stubs own a
/// boxed copy.
#[derive(Debug, Clone)]
pub(crate) enum StubSig {
    Static(&'static FunctionSig),
    Owned(Box<FunctionSig>),
}

impl std::ops::Deref for StubSig {
    type Target = FunctionSig;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Static(sig) => sig,
            Self::Owned(sig) => sig,
        }
    }
}

#[derive(Clone, Copy)]
struct BasePlacement {
    visible: bool,
    ahead: bool,
    in_r_search_path: bool,
}

/// What a call head selects, decided once before any builtin stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallHeadBinding {
    /// No local or project binding masks the name; builtin and package
    /// semantics may apply. Not evidence of where the call resolves.
    Unmasked,
    /// A local or project binding masks the name: an ordinary call.
    Local,
}

impl CallHeadBinding {
    pub(crate) fn is_local(self) -> bool {
        self == Self::Local
    }
}

/// Split `pkg::fun` / `pkg:::fun` into `(package, member)`. The triple-
/// colon form splits as `("pkg:", "fun")`, so trailing colons are
/// trimmed to recover the package name.
pub(crate) fn split_qualified_op(name: &str) -> Option<(&str, &str, QualifierOp)> {
    let (pkg_raw, member) = crate::semantic_lists::rsplit_double_colon(name)?;
    if let Some(pkg) = pkg_raw.strip_suffix(':') {
        Some((pkg, member, QualifierOp::TripleColon))
    } else {
        Some((pkg_raw, member, QualifierOp::DoubleColon))
    }
}

pub(crate) fn split_qualified(name: &str) -> Option<(&str, &str)> {
    split_qualified_op(name).map(|(pkg, member, _)| (pkg, member))
}

/// Whether a byte span sits where R's lexer does no multibyte
/// validation: inside a comment or inside a `%...%` special-operator
/// token. gram.y's `SkipComment` and `SpecialValue` scan these as raw
/// bytes, so `parse()` in R accepts files whose only invalid bytes live
/// there; ry agrees to hold the clean-iff-R-parses invariant in both
/// directions.
fn tolerated_by_rs_lexer(file: &SourceFile, span: Span) -> bool {
    inside_comment(file, span) || inside_special_operator(file, span)
}

/// Whether a byte span sits inside an R comment. A comment runs from its
/// `#` to the end of the line, so the span is contained exactly when a
/// lexically collected comment starts at or before it on the same line.
/// Both `Comment::col` and `Span::col` are byte columns over the same
/// decoded source text, so the comparison is direct. Comments are
/// collected sorted by line and at most one comment starts per line, so
/// a binary search finds the only candidate; a dense legacy file can
/// carry one invalid span per non-ASCII byte, and a linear scan per
/// span made that quadratic.
fn inside_comment(file: &SourceFile, span: Span) -> bool {
    let index = file
        .comments
        .partition_point(|comment| comment.line <= span.line);
    file.comments
        .get(index.wrapping_sub(1))
        .is_some_and(|comment| comment.line == span.line && comment.col <= span.col)
}

/// Whether a byte span sits inside a `%...%` special-operator token.
/// The tokens are collected sorted by start offset and never overlap,
/// so the only containment candidate is the last one starting at or
/// before the span.
fn inside_special_operator(file: &SourceFile, span: Span) -> bool {
    let index = file
        .special_operators
        .partition_point(|operator| operator.start <= span.start);
    file.special_operators
        .get(index.wrapping_sub(1))
        .is_some_and(|operator| span.start >= operator.start && span.end <= operator.end)
}

/// The project method a dispatch selected. Borrowed, so the batch path
/// that only needs the result pays nothing for it.
pub(crate) struct SelectedMethod<'a> {
    pub name: std::borrow::Cow<'a, str>,
    pub site: MethodSite<'a>,
    /// The receiver class that selected it.
    pub class_index: usize,
}

/// Where a selected method's definition is found.
pub(crate) enum MethodSite<'a> {
    /// The literal bound under the method's name.
    Literal(&'a crate::fn_table::UserFn),
    /// A method-table entry, known by its return slot.
    Slot(usize),
}
