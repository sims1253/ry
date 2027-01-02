//! Built-in database of base R function signatures, embedded at compile time.
//!
//! Signatures are intentionally underspecified: many use abstract slots
//! like "arg0" (type mirrors the first positional argument) or "unknown".
//! The checker resolves these slots when applying a signature.

use serde::{Deserialize, Serialize};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use thiserror::Error;

mod codec;
mod compiled;
mod drift;
mod schema;
mod standard_packages;

pub use drift::{DegradedMark, DriftLevel, audited_version, drift_level};
pub use schema::*;
pub use standard_packages::{FxHasher, STANDARD_PACKAGES, StandardSymbolFlags};

use compiled::{
    EMBEDDED_CAPTURES_PROMISE_FUNCTIONS, EMBEDDED_EVAL_FUNCTIONS, PACKAGE_SPECS,
    PACKAGES_WITH_INJECTS, PACKAGES_WITH_S3_METHODS, StubFlags, StubSpec, find_package_spec,
};
use schema::RawFile;

pub const SOURCE: &str = include_str!("../vendor/SOURCE");

pub fn known_packages() -> impl Iterator<Item = &'static str> {
    PACKAGE_SPECS.iter().map(|spec| spec.name)
}

pub fn packages_with_injects() -> &'static [&'static str] {
    PACKAGES_WITH_INJECTS
}

pub fn packages_with_s3_methods() -> &'static [&'static str] {
    PACKAGES_WITH_S3_METHODS
}

/// Embedded non-base packages whose stub declares a non-empty `eval` map for
/// `function`, in sorted package-name order. Computed at build time so S3
/// generic metadata inheritance never materializes unrelated stubs.
#[inline]
pub fn embedded_eval_packages_for(function: &str) -> &'static [&'static str] {
    EMBEDDED_EVAL_FUNCTIONS
        .binary_search_by_key(&function, |&(name, _)| name)
        .ok()
        .map_or(&[], |index| EMBEDDED_EVAL_FUNCTIONS[index].1)
}

/// Embedded packages (including `"base"`) whose stub declares at least one
/// `EvalMode::CapturesPromise` parameter for `function`, computed at build
/// time so callers never materialize unrelated stubs just to check whether a
/// bare call may capture promises.
#[inline]
pub fn embedded_captures_promise_packages_for(function: &str) -> &'static [&'static str] {
    EMBEDDED_CAPTURES_PROMISE_FUNCTIONS
        .binary_search_by_key(&function, |&(name, _)| name)
        .ok()
        .map_or(&[], |index| EMBEDDED_CAPTURES_PROMISE_FUNCTIONS[index].1)
}

// ---- Zero-parse compile-time embedded lookup API ----

/// O(1) static FxHash lookup of [`StandardSymbolFlags`] for the embedded base
/// database, with zero heap allocation and zero stub materialization.
#[inline]
pub fn embedded_base_standard_symbol_flags(symbol: &str) -> StandardSymbolFlags {
    compiled::base_standard_symbol_flags(symbol)
}

/// Whether `package::symbol` is exported (or lazydata) by the standard
/// package `package` in the embedded base database.
#[inline]
pub fn embedded_base_standard_package_has_export(package: &str, symbol: &str) -> bool {
    compiled::base_standard_symbol_flags(symbol).has_export(package)
}

/// Whether `package:::symbol` exists inside the standard package `package`'s
/// namespace in the embedded base database.
#[inline]
pub fn embedded_base_standard_package_has_namespace_member(package: &str, symbol: &str) -> bool {
    compiled::base_standard_symbol_flags(symbol).has_namespace_member(package)
}

/// All exported and lazydata symbols belonging to standard package `package`
/// in the embedded base database.
pub fn embedded_base_standard_package_exports(package: &str) -> Vec<&'static str> {
    compiled::base_standard_package_exports(package)
}

#[inline]
pub fn embedded_base_has_ambient(name: &str) -> bool {
    compiled::base_has_ambient(name)
}

#[inline]
pub fn embedded_base_has_ambient_function(name: &str) -> bool {
    compiled::base_has_ambient_function(name)
}

#[inline]
pub fn embedded_base_has_s3_generic(name: &str) -> bool {
    compiled::base_has_s3_generic(name)
}

#[inline]
pub fn embedded_base_has_s3_split_denylist(name: &str) -> bool {
    compiled::base_has_s3_split_denylist(name)
}

#[inline]
pub fn embedded_base_s3_generics() -> &'static [&'static str] {
    compiled::BASE_S3_GENERICS
}

#[inline]
pub fn embedded_base_s3_split_denylist() -> &'static [&'static str] {
    compiled::BASE_S3_SPLIT_DENYLIST
}

#[inline]
pub fn embedded_base_has_schema_semantics_fn(name: &str) -> bool {
    compiled::base_has_schema_semantics_fn(name)
}

#[inline]
pub fn embedded_base_has_function(name: &str) -> bool {
    compiled::base_has_function(name)
}

#[inline]
pub fn embedded_base_has_dataset(name: &str) -> bool {
    compiled::base_has_dataset(name)
}

/// Look up a single embedded base [`FunctionSig`] on demand without
/// materializing the full base database. Decoded once per function and cached
/// lock-free for the life of the process.
#[inline]
pub fn embedded_base_function(name: &str) -> Option<&'static FunctionSig> {
    compiled::base_function(name)
}

/// Look up a single embedded base dataset [`JsonRType`] on demand without
/// materializing the full base database.
#[inline]
pub fn embedded_base_dataset(name: &str) -> Option<&'static JsonRType> {
    compiled::base_dataset(name)
}

#[inline]
pub fn embedded_base_has_s3_method(generic: &str, class: &str) -> bool {
    compiled::base_has_s3_method(generic, class)
}

/// Look up a single embedded base S3 method [`FunctionSig`] on demand without
/// materializing the full base database.
#[inline]
pub fn embedded_base_s3_method(generic: &str, class: &str) -> Option<&'static FunctionSig> {
    compiled::base_s3_method(generic, class)
}

/// Whether the embedded stub for non-base `package` declares a function named
/// `name`, checked via binary search over static tables with zero decoding.
#[inline]
pub fn embedded_package_has_function(package: &str, name: &str) -> bool {
    compiled::package_has_function(package, name)
}

/// Look up a single [`FunctionSig`] from an embedded non-base package on
/// demand without materializing the rest of the package.
#[inline]
pub fn embedded_package_function(package: &str, name: &str) -> Option<&'static FunctionSig> {
    compiled::package_function(package, name)
}

/// Like [`embedded_package_function`], also returning the static package name.
#[inline]
pub fn embedded_package_function_with_name(
    package: &str,
    name: &str,
) -> Option<(&'static FunctionSig, &'static str)> {
    compiled::package_function_with_name(package, name)
}

/// Look up a single [`FunctionSig`] from either `"base"` or an embedded
/// non-base package on demand.
#[inline]
pub fn embedded_function(package: &str, name: &str) -> Option<&'static FunctionSig> {
    if package == "base" {
        compiled::base_function(name)
    } else {
        compiled::package_function(package, name)
    }
}

/// Whether the embedded stub for non-base `package` declares a dataset named
/// `name`, checked via binary search over static tables with zero decoding.
#[inline]
pub fn embedded_package_has_dataset(package: &str, name: &str) -> bool {
    compiled::package_has_dataset(package, name)
}

/// Look up a single dataset [`JsonRType`] from an embedded non-base package on
/// demand without materializing the rest of the package.
#[inline]
pub fn embedded_package_dataset(package: &str, name: &str) -> Option<&'static JsonRType> {
    compiled::package_dataset(package, name)
}

/// Look up a single S3 method [`FunctionSig`] from an embedded non-base
/// package on demand without materializing the rest of the package.
#[inline]
pub fn embedded_package_s3_method(
    package: &str,
    generic: &str,
    class: &str,
) -> Option<&'static FunctionSig> {
    compiled::package_s3_method(package, generic, class)
}

/// All binding names (functions, datasets, ambient functions) exported by an
/// embedded non-base package, yielded directly from the compile-time string
/// pool with zero signature decoding.
pub fn embedded_package_binding_names(package: &str) -> Option<impl Iterator<Item = &'static str>> {
    compiled::package_binding_names(package)
}

/// Packages that attaching an embedded package also attaches (e.g.
/// `tidyverse`), read directly from compile-time static metadata.
#[inline]
pub fn embedded_package_attaches(package: &str) -> &'static [&'static str] {
    find_package_spec(package).map_or(&[], |spec| spec.attaches)
}

/// Version string of an embedded non-base package, read directly from
/// compile-time static metadata.
#[inline]
pub fn embedded_package_version(package: &str) -> Option<&'static str> {
    find_package_spec(package).map(|spec| spec.version)
}

/// Look up a function signature for `package` (user override or embedded
/// on-demand decode) without materializing embedded package stubs.
#[inline]
pub fn package_function<'a>(
    user_stubs: &'a BTreeMap<String, Typeshed>,
    package: &str,
    name: &str,
) -> Option<&'a FunctionSig> {
    match user_stubs.get(package) {
        Some(stub) => stub.functions.get(name),
        None => embedded_package_function(package, name),
    }
}

#[derive(Debug, Error)]
pub enum TypeshedError {
    #[error("failed to read typeshed `{path}`: {source}", path = path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("typeshed parse error in `{path}`: {source}", path = path.display())]
    JsonAtPath {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported typeshed schema version `{schema_version}` in `{path}`", path = path.display())]
    UnsupportedSchema {
        path: PathBuf,
        schema_version: String,
    },
    #[error("duplicate S3 method `{generic}.{class}` in `{path}", path = path.display())]
    DuplicateMethod {
        path: PathBuf,
        generic: String,
        class: String,
    },
}

/// Lazily initialized FxHash indexes over a frozen [`Typeshed`]'s
/// `globals` lists (`ambient`, `ambient_functions`, `s3_generics`) and
/// schema-effect function names.
#[derive(Debug)]
struct GlobalsIndex {
    ambient: standard_packages::FxHashSet<String>,
    ambient_functions: standard_packages::FxHashSet<String>,
    s3_generics: standard_packages::FxHashSet<String>,
    schema_semantics_fns: standard_packages::FxHashSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct TypeshedIndexCache {
    /// Set only on process-cached embedded stubs behind `&'static` or shared
    /// static `Arc` handles that cannot be mutated. Clones reset this to
    /// `false` and clear cached indexes so callers can mutate public fields on
    /// owned or cloned `Typeshed` values without reading stale answers.
    frozen: bool,
    /// Set only on the immutable process-cached embedded base stub so its
    /// membership queries use the compile-time static FxHash table directly
    /// without allocating runtime `GlobalsIndex` or `standard` maps.
    is_embedded_base: bool,
    standard: OnceLock<Box<standard_packages::FxHashMap<String, StandardSymbolFlags>>>,
    globals: OnceLock<Box<GlobalsIndex>>,
}

impl Clone for TypeshedIndexCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Typeshed {
    /// File-format version. Absent in legacy stubs.
    #[serde(default)]
    pub schema_version: Option<String>,
    /// Package namespace supplied by standalone r-typeshed files.
    #[serde(default)]
    pub package: Option<String>,
    pub version: String,
    /// Whether this stub intentionally lists only a subset of the package's
    /// exports. Consumers treat partial stubs as open namespaces so
    /// unstubbed exports do not trigger unbound-variable diagnostics, while
    /// still applying the declared signatures and metadata.
    #[serde(default)]
    pub partial: bool,
    /// Optional default provenance tier for entries in this file (#994).
    /// Omitted means `authored`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceTier>,
    /// Whether this stub's combined `functions` (+ `aliases`) and `datasets`
    /// have been audited as a complete export + lazydata inventory (#1063),
    /// enabling missing-export diagnostics (`RY118`) for `box::use()`.
    #[serde(default)]
    pub exports_complete: bool,
    pub functions: std::collections::BTreeMap<String, FunctionSig>,
    /// Optional checker-wide name and S3 metadata. This normally comes
    /// from the base stub and is replaced with it by runtime overrides.
    #[serde(default)]
    pub globals: Globals,
    /// Built-in datasets (`mtcars`, `iris`, ...) typed as list-typed
    /// values. These resolve in the checker when an identifier is not
    /// bound by user code or function scope.
    #[serde(default)]
    pub datasets: std::collections::BTreeMap<String, JsonRType>,
    /// Built-in S3 methods keyed by `(generic, class)`. The checker
    /// consults this during S3 dispatch; a `default` entry is a valid
    /// fallback for any class without a more specific method.
    #[serde(default)]
    pub s3_methods: std::collections::BTreeMap<(String, String), FunctionSig>,
    /// Packages that attaching this one also attaches, as a meta-package
    /// such as tidyverse attaches its core packages.
    #[serde(default)]
    pub attaches: Vec<String>,
    /// Optional per-package export/lazydata/internal ownership across R's
    /// seven standard packages bundled in `base.json` (#1066). When absent on
    /// the base stub, [`Typeshed::standard_package_has_export`] and siblings
    /// fall back to the embedded base stub's inventories.
    #[serde(default)]
    pub standard_packages: BTreeMap<String, PackageNamespaceInventory>,
    /// Set on an embedded stub degraded for version drift (#811). Such a
    /// stub stands in for the embedded one in the user-stub map, but it is
    /// not a user stub: see [`has_user_stub`].
    #[serde(skip)]
    pub degraded: bool,
    #[serde(skip)]
    indexes: TypeshedIndexCache,
}

impl Typeshed {
    pub(crate) fn freeze_immutable(&mut self) {
        self.indexes.frozen = true;
    }

    fn freeze_embedded_base(&mut self) {
        self.indexes.frozen = true;
        self.indexes.is_embedded_base = true;
    }

    fn uses_builtin_standard_tables(&self) -> bool {
        matches!(self.package.as_deref(), None | Some("base"))
    }

    fn globals_index(&self) -> &GlobalsIndex {
        self.indexes.globals.get_or_init(|| {
            let to_set = |items: &[String]| {
                let mut set = standard_packages::FxHashSet::with_capacity_and_hasher(
                    items.len(),
                    std::hash::BuildHasherDefault::default(),
                );
                for item in items {
                    set.insert(item.clone());
                }
                set
            };
            let mut schema_semantics_fns = standard_packages::FxHashSet::default();
            for (name, sig) in &self.functions {
                if sig.has_schema_semantics() {
                    schema_semantics_fns.insert(name.clone());
                }
            }
            Box::new(GlobalsIndex {
                ambient: to_set(&self.globals.ambient),
                ambient_functions: to_set(&self.globals.ambient_functions),
                s3_generics: to_set(&self.globals.s3_generics),
                schema_semantics_fns,
            })
        })
    }

    /// O(1) membership check in `self.globals.ambient` for process-cached
    /// stubs, falling back to a direct read on mutable/cloned instances.
    #[inline]
    pub fn has_ambient(&self, name: &str) -> bool {
        if self.indexes.is_embedded_base {
            return compiled::base_has_ambient(name);
        }
        if self.globals.ambient.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().ambient.contains(name)
        } else {
            self.globals.ambient.iter().any(|item| item == name)
        }
    }

    /// O(1) membership check in `self.globals.ambient_functions` for
    /// process-cached stubs, falling back to a direct read on mutable/cloned
    /// instances.
    #[inline]
    pub fn has_ambient_function(&self, name: &str) -> bool {
        if self.indexes.is_embedded_base {
            return compiled::base_has_ambient_function(name);
        }
        if self.globals.ambient_functions.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().ambient_functions.contains(name)
        } else {
            self.globals
                .ambient_functions
                .iter()
                .any(|item| item == name)
        }
    }

    /// O(1) membership check in `self.globals.s3_generics` for process-cached
    /// stubs, falling back to a direct read on mutable/cloned instances.
    #[inline]
    pub fn has_s3_generic(&self, name: &str) -> bool {
        if self.indexes.is_embedded_base {
            return compiled::base_has_s3_generic(name);
        }
        if self.globals.s3_generics.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().s3_generics.contains(name)
        } else {
            self.globals.s3_generics.iter().any(|item| item == name)
        }
    }

    /// O(1) check whether `self.functions` defines `name` with
    /// [`FunctionSig::has_schema_semantics`] on process-cached stubs, falling
    /// back to a direct lookup on mutable/cloned instances.
    #[inline]
    pub fn has_schema_semantics_fn(&self, name: &str) -> bool {
        if self.indexes.is_embedded_base {
            return compiled::base_has_schema_semantics_fn(name);
        }
        if self.indexes.frozen {
            self.globals_index().schema_semantics_fns.contains(name)
        } else {
            self.functions
                .get(name)
                .is_some_and(FunctionSig::has_schema_semantics)
        }
    }

    /// O(1) membership bitmask for `symbol` across all seven standard packages
    /// on process-cached stubs, falling back to live `standard_packages` reads
    /// on mutable/cloned instances.
    #[inline]
    pub fn standard_symbol_flags(&self, symbol: &str) -> StandardSymbolFlags {
        if self.indexes.is_embedded_base {
            return compiled::base_standard_symbol_flags(symbol);
        }
        if self.standard_packages.is_empty() {
            if self.uses_builtin_standard_tables() {
                return standard_packages::builtin_symbol_flags(symbol);
            }
            return StandardSymbolFlags::EMPTY;
        }
        if !self.indexes.frozen {
            return standard_packages::symbol_flags_from_map(
                &self.standard_packages,
                self.uses_builtin_standard_tables(),
                symbol,
            );
        }
        let index = self.indexes.standard.get_or_init(|| {
            Box::new(standard_packages::build_custom_index(
                &self.standard_packages,
                self.uses_builtin_standard_tables(),
            ))
        });
        index
            .get(symbol)
            .copied()
            .unwrap_or(StandardSymbolFlags::EMPTY)
    }

    /// Whether `package::symbol` is exported (or lazydata) by the standard
    /// package `package` in this base database.
    pub fn standard_package_has_export(&self, package: &str, symbol: &str) -> bool {
        if standard_packages::package_bit(package).is_some() {
            return self.standard_symbol_flags(symbol).has_export(package);
        }
        self.standard_packages
            .get(package)
            .is_some_and(|inv| inv.exports.contains(symbol) || inv.lazydata.contains(symbol))
    }

    /// Whether `package:::symbol` exists inside the standard package
    /// `package`'s namespace (exported or internal, excluding lazydata).
    pub fn standard_package_has_namespace_member(&self, package: &str, symbol: &str) -> bool {
        if standard_packages::package_bit(package).is_some() {
            return self
                .standard_symbol_flags(symbol)
                .has_namespace_member(package);
        }
        self.standard_packages
            .get(package)
            .is_some_and(|inv| inv.exports.contains(symbol) || inv.internals.contains(symbol))
    }

    /// Which of the seven standard packages exports (or provides as lazydata)
    /// `symbol`, if any.
    pub fn standard_package_export_owner(&self, symbol: &str) -> Option<&str> {
        self.standard_symbol_flags(symbol).export_owner()
    }

    fn standard_inventory(&self, package: &str) -> Option<&PackageNamespaceInventory> {
        self.standard_packages.get(package).or_else(|| {
            self.uses_builtin_standard_tables()
                .then(|| standard_packages::builtin_inventory(package))
                .flatten()
        })
    }

    /// All exported and lazydata symbols belonging to standard package
    /// `package`, for `box::use(stats[...])`-style inventories.
    pub fn standard_package_exports<'a>(&'a self, package: &str) -> Vec<&'a str> {
        self.standard_inventory(package)
            .map(|inv| {
                inv.exports
                    .iter()
                    .chain(inv.lazydata.iter())
                    .map(String::as_str)
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub fn load_base() -> Result<Typeshed, TypeshedError> {
    Ok(compiled::materialize_stub(&compiled::BASE_SPEC, true))
}

fn parse_typeshed(json: &str, path: &Path) -> Result<Typeshed, TypeshedError> {
    let raw: RawFile = serde_json::from_str(json).map_err(|source| TypeshedError::JsonAtPath {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(schema_version) = raw.schema_version.as_deref()
        && !matches!(schema_version, "1" | "2")
    {
        return Err(TypeshedError::UnsupportedSchema {
            path: path.to_path_buf(),
            schema_version: schema_version.to_string(),
        });
    }
    let mut s3_methods = BTreeMap::new();
    for m in raw.s3_methods {
        match s3_methods.entry((m.generic, m.class)) {
            Entry::Vacant(slot) => {
                slot.insert(m.signature);
            }
            Entry::Occupied(slot) => {
                let (generic, class) = slot.key();
                return Err(TypeshedError::DuplicateMethod {
                    path: path.to_path_buf(),
                    generic: generic.clone(),
                    class: class.clone(),
                });
            }
        }
    }
    Ok(Typeshed {
        schema_version: raw.schema_version,
        package: raw.package,
        version: raw.version,
        partial: raw.partial,
        provenance: raw.provenance,
        exports_complete: raw.exports_complete,
        functions: raw.functions.0,
        globals: raw.globals,
        datasets: raw.datasets,
        s3_methods,
        attaches: raw.attaches,
        standard_packages: raw.standard_packages,
        degraded: false,
        indexes: TypeshedIndexCache::default(),
    })
}

fn base_cache() -> &'static Arc<Typeshed> {
    static CACHE: OnceLock<Arc<Typeshed>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut base = compiled::materialize_stub(&compiled::BASE_SPEC, true);
        base.freeze_embedded_base();
        Arc::new(base)
    })
}

/// Load the base typeshed and cache it for the life of the process.
///
/// The base typeshed is compile-time-embedded and never changes, so
/// parsing it on every `Checker::new` (once per file in a `Project`, and
/// once per keystroke in the LSP) is wasted work.
///
/// Callers that mutate the typeshed should `.clone()` the returned
/// reference rather than mutating the cache.
pub fn load_base_cached() -> Result<&'static Typeshed, TypeshedError> {
    Ok(base_cache().as_ref())
}

/// Shared `Arc` handle to the process-cached embedded base typeshed.
pub fn load_base_arc() -> Result<Arc<Typeshed>, TypeshedError> {
    Ok(Arc::clone(base_cache()))
}

/// Whether `typeshed` points to the immutable process-cached embedded base
/// database (allowing zero-clone `'static` borrows of its entries). Because
/// this compares `Arc` identity directly, `Arc::make_mut` on a caller's copy
/// immediately returns `false`.
#[inline]
pub fn is_embedded_base_arc(typeshed: &Arc<Typeshed>) -> bool {
    Arc::ptr_eq(typeshed, base_cache())
}

/// Load a non-base package's typeshed. Returns `None` for an unknown
/// package name (the checker treats that as "no signatures available",
/// i.e. opaque). The known packages are those in `PACKAGE_SPECS`; each
/// maps one-to-one to a vendored JSON file.
///
/// Packages parse lazily and independently: requesting one package
/// parses only that package's JSON, never the others. Each result is
/// cached for the life of the process (the JSON documents are
/// compile-time-embedded and never change), so repeated lookups are
/// cheap.
pub fn load_package(name: &str) -> Option<&'static Typeshed> {
    find_package_spec(name)
        // The specs live in a `static`, so the materialized reference is
        // `'static` for the caller.
        .map(StubSpec::load)
}

/// The stub for `package`. A user stub replaces the embedded one wholesale.
pub fn package_stub<'a>(
    user_stubs: &'a BTreeMap<String, Typeshed>,
    package: &str,
) -> Option<&'a Typeshed> {
    user_stubs.get(package).or_else(|| load_package(package))
}

/// Whether the user supplied the stub for `package`, which replaces both
/// the embedded stub and ry's built-in modelling of the package. A stub
/// degraded for version drift (#811) is the embedded one with fewer type
/// claims, so it keeps the built-in modelling.
pub fn has_user_stub(user_stubs: &BTreeMap<String, Typeshed>, package: &str) -> bool {
    user_stubs.get(package).is_some_and(|stub| !stub.degraded)
}

/// Whether a package name is known to ry's embedded typeshed. Used by
/// the checker to decide whether a `library(pkg)` contributes
/// signatures (unknown packages are still recorded as loaded for NSE
/// gating, e.g. `forcats`, but contribute no function signatures).
pub fn is_known_package(name: &str) -> bool {
    find_package_spec(name).is_some()
}

/// Prefilter flags for the embedded stub of `name`, or `None` for an
/// unknown package. Computed at build time with zero runtime inflation.
fn embedded_stub_flags(name: &str) -> Option<StubFlags> {
    find_package_spec(name).map(|spec| spec.flags)
}

/// Conservative prefilter: whether the embedded stub for `name` mentions
/// an `injects` field.
///
/// The `package_has_*` prefilters share this contract. `false` guarantees
/// that no signature in the package carries the field, so callers can skip
/// the package without parsing it (keeping [`load_package`] lazy). `true`
/// may be a false alarm, for example an empty list, which only costs one
/// unnecessary parse. Unknown packages return `false`. User-supplied stubs
/// are not consulted. Callers that resolve through their own stubs must
/// check those separately.
pub fn package_has_injects(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.injects)
}

/// Whether the embedded stub for `name` mentions an `s3_methods` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_s3_methods(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.s3_methods)
}

/// Whether the embedded stub for `name` mentions a `network_call` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_network_call(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.network_call)
}

/// Whether the embedded stub for `name` mentions a `format_template` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_format_template(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.format_template)
}

/// Whether the embedded stub for `name` may declare schema semantics
/// (`schema_effect`, `data_mask`, or `tidy_select`). Same contract as
/// [`package_has_injects`].
pub fn package_has_schema_semantics(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.schema_semantics)
}

/// Whether the embedded stub for `name` mentions an `attaches` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_attaches(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.attaches)
}

/// Whether the embedded stub for `name` mentions a `datasets` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_datasets(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.datasets)
}

/// Whether the embedded base database declares any `network_call` tag.
#[inline]
pub fn base_has_network_call() -> bool {
    compiled::BASE_HAS_NETWORK_CALL
}

/// Whether the embedded base database declares any `format_template` tag.
#[inline]
pub fn base_has_format_template() -> bool {
    compiled::BASE_HAS_FORMAT_TEMPLATE
}

/// Whether `package`'s active stub (user override or embedded) is marked
/// `partial: true`.
#[inline]
pub fn package_is_partial(user_stubs: &BTreeMap<String, Typeshed>, package: &str) -> bool {
    match user_stubs.get(package) {
        Some(typeshed) => typeshed.partial,
        None => find_package_spec(package).is_some_and(|spec| spec.partial),
    }
}

/// Whether `package` has a stub that claims a complete export inventory
/// (i.e. a stub exists and is not marked `partial: true`).
#[inline]
pub fn package_has_complete_exports(
    user_stubs: &BTreeMap<String, Typeshed>,
    package: &str,
) -> bool {
    match user_stubs.get(package) {
        Some(typeshed) => !typeshed.partial,
        None => find_package_spec(package).is_some_and(|spec| !spec.partial),
    }
}

/// Load stub files from a user-supplied directory. Both flat
/// (`<dir>/<pkg>.json`) and nested (`<dir>/<folder>/<pkg>.json`) layouts are
/// accepted. The `package` header names the package; legacy files fall back
/// to their file stem. A user package replaces an embedded package wholesale.
pub fn load_stub_dir(dir: &Path) -> Result<BTreeMap<String, Typeshed>, TypeshedError> {
    let (stubs, errors) = load_stub_dir_with_warnings(dir)?;
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(stubs)
}

/// Tolerant variant used by long-running and batch frontends. Valid files are
/// retained while each malformed file is returned for warning emission.
pub fn load_stub_dir_with_warnings(
    dir: &Path,
) -> Result<(BTreeMap<String, Typeshed>, Vec<TypeshedError>), TypeshedError> {
    let paths = discover_stub_files(dir)?;

    let mut stubs = BTreeMap::new();
    let mut errors = Vec::new();
    for path in paths {
        match load_stub_file(&path) {
            Ok(typeshed) => {
                let package = typeshed.package.clone().or_else(|| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                });
                if let Some(package) = package {
                    stubs.insert(package, typeshed);
                }
            }
            Err(error) => errors.push(error),
        }
    }
    Ok((stubs, errors))
}

/// Discover the files accepted by [`load_stub_dir`], in both flat and
/// nested layouts.
fn discover_stub_files(dir: &Path) -> Result<Vec<PathBuf>, TypeshedError> {
    let mut directories = vec![dir.to_path_buf()];
    let mut paths = Vec::new();
    while let Some(directory) = directories.pop() {
        let io_error = |source| TypeshedError::Io {
            path: directory.clone(),
            source,
        };
        for entry in std::fs::read_dir(&directory).map_err(io_error)? {
            let path = entry.map_err(io_error)?.path();
            if path.is_dir() {
                if directory == dir {
                    directories.push(path);
                }
            } else if path.extension().is_some_and(|ext| ext == "json") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    Ok(paths)
}

/// Load one stub through the normative parser used by the runtime loader.
fn load_stub_file(path: &Path) -> Result<Typeshed, TypeshedError> {
    let json = std::fs::read_to_string(path).map_err(|source| TypeshedError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_typeshed(&json, path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationProblem {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct ValidationReport {
    pub files: usize,
    pub problems: Vec<ValidationProblem>,
}

impl ValidationReport {
    pub fn error_count(&self) -> usize {
        self.problems.len()
    }
}

/// Validate repository conventions on top of the normative runtime parser.
pub fn validate_stub_dirs(dirs: &[PathBuf]) -> ValidationReport {
    let mut report = ValidationReport::default();
    for dir in dirs {
        let paths = match discover_stub_files(dir) {
            Ok(paths) => paths,
            Err(error) => {
                report.problems.push(ValidationProblem {
                    path: dir.clone(),
                    message: validation_error_message(&error),
                });
                continue;
            }
        };
        if paths.is_empty() {
            report.problems.push(ValidationProblem {
                path: dir.clone(),
                message: "no stub files found".to_string(),
            });
            continue;
        }
        for path in paths {
            report.files += 1;
            validate_stub_file(&path, &mut report);
        }
    }
    report
}

fn validation_error_message(error: &TypeshedError) -> String {
    match error {
        TypeshedError::DuplicateMethod { generic, class, .. } => {
            format!("duplicate S3 method `{generic}.{class}`")
        }
        TypeshedError::Io { source, .. } => format!("failed to read typeshed: {source}"),
        TypeshedError::JsonAtPath { source, .. } => format!("typeshed parse error: {source}"),
        TypeshedError::UnsupportedSchema { schema_version, .. } => {
            format!("unsupported typeshed schema version `{schema_version}`")
        }
    }
}

fn validate_stub_file(path: &Path, report: &mut ValidationReport) {
    let typeshed = match load_stub_file(path) {
        Ok(parsed) => parsed,
        Err(error) => {
            report.problems.push(ValidationProblem {
                path: path.to_path_buf(),
                message: validation_error_message(&error),
            });
            return;
        }
    };

    if typeshed.schema_version.is_none() {
        validation_error(report, path, "missing required `schema_version` field");
    }
    let expected_package = path.file_stem().and_then(|stem| stem.to_str());
    match (typeshed.package.as_deref(), expected_package) {
        (None, _) => validation_error(report, path, "missing required `package` field"),
        (Some(actual), Some(expected)) if actual != expected => validation_error(
            report,
            path,
            format!("package `{actual}` does not match file name `{expected}.json`"),
        ),
        _ => {}
    }

    if typeshed.partial && typeshed.exports_complete {
        validation_error(
            report,
            path,
            "`exports_complete: true` cannot be combined with `partial: true`",
        );
    }

    for (index, attached) in typeshed.attaches.iter().enumerate() {
        if attached.is_empty()
            || typeshed.package.as_ref() == Some(attached)
            || typeshed.attaches[..index].contains(attached)
        {
            validation_error(
                report,
                path,
                format!("attaches[{index}]: `{attached}` must name another package once"),
            );
        }
    }

    if !typeshed.standard_packages.is_empty()
        && !matches!(typeshed.package.as_deref(), None | Some("base"))
    {
        validation_error(
            report,
            path,
            format!(
                "standard_packages: only valid on base stubs, not package {:?}",
                typeshed.package
            ),
        );
    }
    for (std_pkg, inventory) in &typeshed.standard_packages {
        if !STANDARD_PACKAGES.contains(&std_pkg.as_str()) {
            validation_error(
                report,
                path,
                format!("standard_packages.{std_pkg}: unknown standard package"),
            );
        }
        for (kind, entries) in [
            ("exports", &inventory.exports),
            ("lazydata", &inventory.lazydata),
            ("internals", &inventory.internals),
        ] {
            if entries.iter().any(String::is_empty) {
                validation_error(
                    report,
                    path,
                    format!("standard_packages.{std_pkg}.{kind}: symbol names must be non-empty"),
                );
            }
        }
        for (kind_a, set_a, kind_b, set_b) in [
            (
                "exports",
                &inventory.exports,
                "lazydata",
                &inventory.lazydata,
            ),
            (
                "exports",
                &inventory.exports,
                "internals",
                &inventory.internals,
            ),
            (
                "lazydata",
                &inventory.lazydata,
                "internals",
                &inventory.internals,
            ),
        ] {
            let shared: Vec<&str> = set_a.intersection(set_b).map(String::as_str).collect();
            if !shared.is_empty() {
                validation_error(
                    report,
                    path,
                    format!(
                        "standard_packages.{std_pkg}: symbols appear in both {kind_a} and {kind_b}: {}",
                        shared.join(", ")
                    ),
                );
            }
        }
    }

    let mut owners: HashMap<&str, &str> = typeshed
        .functions
        .keys()
        .map(|name| (name.as_str(), name.as_str()))
        .collect();
    for (name, signature) in &typeshed.functions {
        validate_signature(report, path, &format!("functions.{name}"), signature);
        for alias in &signature.aliases {
            if let Some(owner) = owners.insert(alias, name) {
                validation_error(
                    report,
                    path,
                    format!(
                        "duplicate function name `{alias}` after alias expansion (`{owner}` and `{name}`)"
                    ),
                );
            }
        }
    }
    for (name, rtype) in &typeshed.datasets {
        validate_rtype(report, path, &format!("datasets.{name}"), rtype);
    }
    for ((generic, class), signature) in &typeshed.s3_methods {
        validate_signature(
            report,
            path,
            &format!("s3_methods[{generic}.{class}]"),
            signature,
        );
    }
}

fn validation_error(report: &mut ValidationReport, path: &Path, message: impl Into<String>) {
    report.problems.push(ValidationProblem {
        path: path.to_path_buf(),
        message: message.into(),
    });
}

fn validate_signature(
    report: &mut ValidationReport,
    path: &Path,
    location: &str,
    signature: &FunctionSig,
) {
    for (index, param) in signature.params.iter().enumerate() {
        let param_location = format!("{location}.params[{index}]");
        if param.name.is_empty() {
            validation_error(
                report,
                path,
                format!("{param_location}.name: must not be empty"),
            );
        }
        if signature.params[..index]
            .iter()
            .any(|previous| previous.name == param.name)
        {
            validation_error(
                report,
                path,
                format!(
                    "{param_location}.name: duplicate parameter `{}`",
                    param.name
                ),
            );
        }
        if param.name == "..." && (param.required || param.type_.is_some()) {
            validation_error(
                report,
                path,
                format!("{param_location}: `...` cannot be required or typed"),
            );
        }
        if param.required && param.default == Some(true) {
            validation_error(
                report,
                path,
                format!("{param_location}: a required parameter cannot have a default"),
            );
        }
        if let Some(rtype) = &param.type_ {
            validate_rtype(report, path, &format!("{param_location}.type"), rtype);
        }
    }
    if let ReturnSpec::Concrete(rtype) = &signature.return_ {
        validate_rtype(report, path, &format!("{location}.return"), rtype);
    }
    if let Some(FunctionProvenance::Claims(claims)) = &signature.provenance
        && claims.return_type.is_none()
        && claims.params.is_none()
    {
        validation_error(
            report,
            path,
            format!(
                "{location}.provenance: claim provenance object must specify at least one of `return` or `params`"
            ),
        );
    }
    if let Some(higher_order) = &signature.higher_order
        && let Some(mode) = higher_order.result.mode.as_deref()
        && !JsonMode::parse(mode).is_some_and(JsonMode::is_higher_order_result)
    {
        validation_error(
            report,
            path,
            format!("{location}.higher_order.result.mode: invalid mode `{mode}`"),
        );
    }
    if let Some(higher_order) = &signature.higher_order {
        if higher_order
            .callback_return_mode
            .as_deref()
            .is_some_and(|mode| {
                !matches!(
                    JsonMode::parse(mode),
                    Some(
                        JsonMode::Logical
                            | JsonMode::Integer
                            | JsonMode::Double
                            | JsonMode::Character
                    )
                )
            })
        {
            validation_error(
                report,
                path,
                format!(
                    "{location}.higher_order.callback_return_mode: expected a typed atomic mode"
                ),
            );
        }
        for (field, index) in [
            ("length_arg", higher_order.result.length_arg),
            ("source_arg", higher_order.result.source_arg),
            ("template_position", higher_order.result.template_position),
        ] {
            if index.is_some_and(|index| index >= signature.params.len()) {
                validation_error(
                    report,
                    path,
                    format!(
                        "{location}.higher_order.result.{field}: must identify a formal parameter"
                    ),
                );
            }
        }
    }
    validate_function_semantics(report, path, location, signature);
}

fn validate_function_semantics(
    report: &mut ValidationReport,
    path: &Path,
    location: &str,
    signature: &FunctionSig,
) {
    let has_param = |name: &str| signature.params.iter().any(|param| param.name == name);
    let validate_param = |report: &mut ValidationReport, field: &str, name: &str| {
        if !has_param(name) {
            validation_error(
                report,
                path,
                format!("{location}.{field}: unknown parameter `{name}`"),
            );
        }
    };
    if let Some(ForceSpec::SoleArgument { param, allow_named }) = &signature.force {
        validate_param(report, "force.param", param);
        if signature.params.first().map(|formal| &formal.name) != Some(param) {
            validation_error(
                report,
                path,
                format!("{location}.force.param: must be the first formal"),
            );
        }
        if param == "..." && *allow_named {
            validation_error(
                report,
                path,
                format!("{location}.force.allow_named: must be false for `...`"),
            );
        }
        if signature
            .params
            .iter()
            .skip(1)
            .any(|formal| formal.required)
        {
            validation_error(
                report,
                path,
                format!("{location}.force: other formals must not be required"),
            );
        }
        if signature
            .eval
            .get(param)
            .is_some_and(|mode| *mode != EvalMode::Normal)
        {
            validation_error(
                report,
                path,
                format!("{location}.force.param: must use normal evaluation"),
            );
        }
    }
    for param in signature.injection.keys() {
        validate_param(report, "injection", param);
    }
    if let Some(higher_order) = &signature.higher_order
        && signature
            .params
            .get(higher_order.callback_position)
            .map(|param| &param.name)
            != Some(&higher_order.callback_param)
    {
        validation_error(
            report,
            path,
            format!(
                "{location}.higher_order.callback_position: must identify callback_param `{}`",
                higher_order.callback_param
            ),
        );
    }
    if let Some(predicate) = &signature.predicate {
        validate_param(report, "predicate.subject_param", &predicate.subject_param);
        validate_rtype(
            report,
            path,
            &format!("{location}.predicate.target"),
            &predicate.target,
        );
    }
    if let Some(assertion) = &signature.assertion {
        validate_param(report, "assertion.subject_param", &assertion.subject_param);
        validate_rtype(
            report,
            path,
            &format!("{location}.assertion.target"),
            &assertion.target,
        );
        for (field, param) in [
            (
                "assertion.allow_null_param",
                assertion.allow_null_param.as_deref(),
            ),
            (
                "assertion.allow_na_param",
                assertion.allow_na_param.as_deref(),
            ),
            (
                "assertion.collect_param",
                assertion.collect_param.as_deref(),
            ),
            ("assertion.length_param", assertion.length_param.as_deref()),
            (
                "assertion.allow_missing_param",
                assertion.allow_missing_param.as_deref(),
            ),
            ("assertion.ptype_param", assertion.ptype_param.as_deref()),
            (
                "assertion.choices_param",
                assertion.choices_param.as_deref(),
            ),
        ] {
            if let Some(param) = param {
                validate_param(report, field, param);
            }
        }
        let provenance_valid = match &assertion.provenance {
            AssertionProvenance {
                kind: AssertionProvenanceKind::StandaloneTypesCheck,
                fingerprint_params,
            } => fingerprint_params
                .iter()
                .map(String::as_str)
                .eq(["arg", "call"]),
            AssertionProvenance {
                kind:
                    AssertionProvenanceKind::CheckmateAssert | AssertionProvenanceKind::VctrsAssert,
                ..
            } => true,
        };
        if !provenance_valid {
            validation_error(
                report,
                path,
                format!("{location}.assertion.provenance: unsupported provenance"),
            );
        }
        for param in &assertion.provenance.fingerprint_params {
            validate_param(report, "assertion.provenance.fingerprint_params", param);
        }
    }
    if let Some(effect) = &signature.conditional_scope_effect {
        // Schema 2 restricts this rule to a true trigger, even though the checker
        // can compare either boolean. Keep producers within the documented contract.
        if !effect.current_scope_when.equals {
            validation_error(
                report,
                path,
                format!(
                    "{location}.conditional_scope_effect.current_scope_when.equals: only `equals: true` is supported"
                ),
            );
        }
        validate_param(
            report,
            "conditional_scope_effect.current_scope_when.param",
            &effect.current_scope_when.param,
        );
    }
    match &signature.return_mode {
        Some(ReturnModeSpec::TestTemplate { test, values }) => {
            validate_param(report, "return_mode.test", test);
            if values.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.values: must not be empty"),
                );
            }
            if values.contains(test) {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode: test must not also be a value"),
                );
            }
            for param in values {
                validate_param(report, "return_mode.values", param);
            }
        }
        Some(ReturnModeSpec::InputMode {
            params,
            modes,
            drop_controls,
            ..
        }) => {
            if params.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.params: must not be empty"),
                );
            }
            for (index, param) in params.iter().enumerate() {
                if params[..index].contains(param) {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_mode.params: duplicate parameter `{param}`"),
                    );
                }
                validate_param(report, "return_mode.params", param);
            }
            if modes.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.modes: must not be empty"),
                );
            }
            for (input_mode, outcome) in modes {
                let targets = outcome.modes();
                if targets.is_empty() {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.modes.{input_mode:?}: must list at least one mode"
                        ),
                    );
                }
                for (index, target) in targets.iter().enumerate() {
                    if targets[..index].contains(target) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_mode.modes.{input_mode:?}: duplicate target mode `{target:?}`"
                            ),
                        );
                    }
                }
            }
            for (index, control) in drop_controls.iter().enumerate() {
                if control.is_empty() || control == "..." {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.drop_controls: invalid control parameter `{control}`"
                        ),
                    );
                } else if drop_controls[..index].contains(control) || params.contains(control) {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.drop_controls: duplicate or overlapping parameter `{control}`"
                        ),
                    );
                } else if !has_param("...") {
                    validate_param(report, "return_mode.drop_controls", control);
                }
            }
        }
        None => {}
    }
    if let Some(length) = &signature.return_length {
        let has_duplicates = |params: &[String]| {
            params
                .iter()
                .enumerate()
                .any(|(index, param)| params[..index].contains(param))
        };
        match length {
            ReturnLengthSpec::ParamValue { param, .. }
            | ReturnLengthSpec::SameEmptiness { param } => {
                validate_param(report, "return_length.param", param);
            }
            ReturnLengthSpec::ZeroIfAnyParamZero { params }
            | ReturnLengthSpec::ZeroIfAllParamsZero { params } => {
                if params.is_empty() || has_duplicates(params) {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_length.params: require at least one parameter, without duplicates"
                        ),
                    );
                }
                for param in params {
                    validate_param(report, "return_length.params", param);
                }
            }
            ReturnLengthSpec::RecycledValues(spec) => {
                if spec.value_params.is_empty() {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_length.value_params: must not be empty"),
                    );
                }
                for param in spec.value_params.iter().chain(&spec.control_params) {
                    validate_param(report, "return_length.params", param);
                }
                if has_duplicates(&spec.value_params)
                    || has_duplicates(&spec.control_params)
                    || spec
                        .value_params
                        .iter()
                        .any(|param| spec.control_params.contains(param))
                {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_length: value and control parameters must be disjoint and unique"
                        ),
                    );
                }
                if let Some(collapse) = &spec.collapse {
                    validate_param(report, "return_length.collapse.param", &collapse.param);
                    if !spec.control_params.contains(&collapse.param) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_length.collapse.param: must declare a control parameter"
                            ),
                        );
                    }
                    if collapse.when != "non_null" || collapse.length != "1" {
                        validation_error(
                            report,
                            path,
                            format!("{location}.return_length: unsupported recycled-values rule"),
                        );
                    }
                }
                if let Some(recycle0) = &spec.recycle0 {
                    validate_param(report, "return_length.recycle0.param", &recycle0.param);
                    if !spec.control_params.contains(&recycle0.param) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_length.recycle0.param: must declare a control parameter"
                            ),
                        );
                    }
                    if recycle0.when != "true" || recycle0.any_value_zero != "zero" {
                        validation_error(
                            report,
                            path,
                            format!("{location}.return_length: unsupported recycled-values rule"),
                        );
                    }
                }
                let all_zero_ok = spec
                    .all_values_zero
                    .as_deref()
                    .is_none_or(|value| value == "zero");
                let any_zero_ok = spec
                    .any_value_zero
                    .as_deref()
                    .is_none_or(|value| value == "zero");
                let has_zero_rule = spec.all_values_zero.is_some() || spec.any_value_zero.is_some();
                if !all_zero_ok
                    || !any_zero_ok
                    || !has_zero_rule
                    || (spec.any_value_zero.is_some()
                        && (spec.recycle0.is_some() || spec.all_values_zero.is_some()))
                {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_length: unsupported recycled-values rule"),
                    );
                }
            }
        }
    }
}

fn validate_rtype(report: &mut ValidationReport, path: &Path, location: &str, rtype: &JsonRType) {
    if JsonMode::parse(&rtype.mode).is_none() {
        validation_error(
            report,
            path,
            format!("{location}.mode: invalid mode `{}`", rtype.mode),
        );
    }
    if JsonLength::parse(&rtype.length).is_none() {
        validation_error(
            report,
            path,
            format!("{location}.length: invalid length `{}`", rtype.length),
        );
    }
    if rtype.mode == "union" {
        if rtype.members.is_empty() {
            validation_error(
                report,
                path,
                format!("{location}.members: union must not be empty"),
            );
        }
        for member in &rtype.members {
            if !matches!(
                JsonMode::parse(member),
                Some(
                    JsonMode::Character
                        | JsonMode::Complex
                        | JsonMode::Double
                        | JsonMode::Function
                        | JsonMode::Integer
                        | JsonMode::List
                        | JsonMode::Logical
                        | JsonMode::Null
                        | JsonMode::Opaque
                        | JsonMode::Raw
                )
            ) {
                validation_error(
                    report,
                    path,
                    format!("{location}.members: invalid concrete mode `{member}`"),
                );
            }
        }
    } else if !rtype.members.is_empty() {
        validation_error(
            report,
            path,
            format!("{location}.members: only `union` mode may declare members"),
        );
    }
    if let Some(openness) = rtype.class_openness {
        if rtype.class.is_empty() {
            validation_error(
                report,
                path,
                format!("{location}.class_openness: requires non-empty `class`"),
            );
        } else if openness == JsonClassOpenness::Exact && rtype.class.len() > 4 {
            validation_error(
                report,
                path,
                format!(
                    "{location}.class_openness: `exact` supports at most 4 class entries (got {})",
                    rtype.class.len()
                ),
            );
        }
    }
    if !rtype.enum_values.is_empty() {
        if rtype.mode != "character" {
            validation_error(
                report,
                path,
                format!("{location}.enum: only `character` mode may declare enum values"),
            );
        }
        if rtype.enum_values.len() > 32 {
            validation_error(
                report,
                path,
                format!("{location}.enum: at most 32 enum values are supported"),
            );
        }
        let mut seen = std::collections::HashSet::new();
        for value in &rtype.enum_values {
            if !seen.insert(value.as_str()) {
                validation_error(
                    report,
                    path,
                    format!("{location}.enum: duplicate enum value `{value}`"),
                );
            }
        }
    }
    for (name, column) in &rtype.columns {
        validate_rtype(report, path, &format!("{location}.columns.{name}"), column);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_json_loads() {
        let t = load_base().expect("loads");
        assert!(t.functions.contains_key("length"));
        assert!(t.functions.contains_key("c"));
        assert!(t.functions.len() >= 40, "typeshed has at least 40 entries");
    }

    /// `base::ifelse`'s `return_mode` spec (the data behind RY106) lives
    /// in the upstream stub. The weekly `Typeshed bump` wholesale-replaces
    /// vendor/ from the r-typeshed checkout, so this pin surfaces an
    /// upstream regression that would strip the spec from the snapshot ry
    /// embeds.
    #[test]
    fn vendored_base_carries_the_ifelse_return_mode() {
        let vendor_base = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/base/base.json"),
        )
        .expect("read vendored base stub");
        assert!(
            vendor_base.contains("\"return_mode\""),
            "vendored base.json must keep ifelse's return_mode spec (upstream base 0.0.19)"
        );
        let t = load_base().expect("loads");
        assert!(
            t.functions["ifelse"].return_mode.is_some(),
            "load_base must surface the vendored return_mode spec"
        );
    }

    /// Retired `demand_only` metadata must fail loudly everywhere a stub
    /// can enter the system, never silently degrade into ordinary type
    /// enforcement. Before the flag's removal a `demand_only: true`
    /// parameter armed RY110's demand gate while staying exempt from
    /// RY092; a loader that ignored the unknown field would keep the
    /// `type` and start asserting it as a plain requirement -- the exact
    /// false-positive the flag existed to prevent (legal cross-type
    /// `vctrs::vec_cast` calls). `deny_unknown_fields` rejects the file
    /// at parse time, so both stub directories and the tolerant loader
    /// exclude it entirely.
    #[test]
    fn stale_demand_only_metadata_is_rejected_not_silently_enforced() {
        let dir = tempfile::tempdir().expect("temp stub dir");
        let stale = r#"{
            "schema_version": "2",
            "package": "vctrs",
            "version": "stale",
            "functions": {
                "vec_cast": {
                    "params": [
                        {
                            "name": "x",
                            "type": {"mode": "double", "length": "unknown"},
                            "required": true,
                            "demand_only": true
                        },
                        {"name": "to", "required": true}
                    ],
                    "return": {"mode": "opaque", "length": "unknown"}
                }
            }
        }"#;
        let path = dir.path().join("vctrs.json");
        std::fs::write(&path, stale).expect("write stale stub");
        // The normative validator reports the unknown field by name.
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 1, "{report:?}");
        assert!(
            report.problems[0].message.contains("demand_only"),
            "error must name the retired flag: {}",
            report.problems[0].message
        );
        // The tolerant loader used by long-running frontends drops the
        // whole file (recording it for warning emission), so the stale
        // numeric type can never reach argument checking as an ordinary
        // requirement.
        let (stubs, errors) =
            load_stub_dir_with_warnings(dir.path()).expect("stub dir discovery succeeds");
        assert!(stubs.is_empty(), "stale stub must not load: {stubs:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].to_string().contains("demand_only"),
            "loader error must name the retired flag: {errors:?}"
        );
    }

    #[test]
    fn path_constructor_semantics_are_declarative() {
        let testthat = load_package("testthat").expect("testthat is known");
        assert_eq!(
            testthat.functions["test_path"].source_relative_path_arg,
            Some(0)
        );
    }

    #[test]
    fn scope_effect_is_loaded_from_function_stub() {
        let typeshed = parse_typeshed(
            r#"{"schema_version":"1","package":"effects","version":"test","functions":{"inject":{"params":[],"return":{"mode":"opaque","length":"unknown"},"scope_effect":"unknown_bindings"}}}"#,
            Path::new("effects.json"),
        )
        .expect("scope effect stub loads");
        assert_eq!(
            typeshed.functions["inject"].scope_effect,
            Some(ScopeEffect::UnknownBindings)
        );
    }

    fn fixture(package: Option<&str>, function: &str) -> String {
        let package = package
            .map(|name| format!(r#", "package": "{name}""#))
            .unwrap_or_default();
        format!(
            r#"{{"schema_version":"1"{package},"version":"test","functions":{{"{function}":{{"params":[],"return":{{"mode":"integer","length":"1"}}}}}}}}"#
        )
    }

    #[test]
    fn load_stub_dir_accepts_flat_and_nested_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [
            "flat.json",
            "nested/nested.json",
            "rcpp/Rcpp.json",
            "s7/S7.json",
        ];
        for path in paths {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let package = path.file_stem().unwrap().to_str().unwrap();
            std::fs::write(&path, fixture(Some(package), "one")).unwrap();
        }
        // Discovery stops after one directory level and ignores non-JSON files.
        std::fs::create_dir_all(dir.path().join("nested/deeper")).unwrap();
        std::fs::write(dir.path().join("nested/deeper/ignored.json"), "invalid").unwrap();
        std::fs::write(dir.path().join("nested/README.md"), "not a stub").unwrap();

        let stubs = load_stub_dir(dir.path()).unwrap();
        assert_eq!(stubs.len(), paths.len());
        for package in ["flat", "nested", "Rcpp", "S7"] {
            assert!(stubs[package].functions.contains_key("one"));
        }
        assert_eq!(
            discover_stub_files(dir.path()).unwrap(),
            paths.map(|p| dir.path().join(p))
        );
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.files, paths.len());
        assert_eq!(report.error_count(), 0, "{report:?}");
    }

    #[test]
    fn load_stub_dir_uses_file_stem_without_package_header() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("legacy.json"), fixture(None, "old")).unwrap();
        let stubs = load_stub_dir(dir.path()).unwrap();
        assert!(stubs["legacy"].functions.contains_key("old"));
    }

    #[test]
    fn user_stub_wholesale_overrides_embedded_package_and_base() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dplyr.json"),
            fixture(Some("dplyr"), "custom"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("base.json"),
            fixture(Some("base"), "custom_base"),
        )
        .unwrap();
        let stubs = load_stub_dir(dir.path()).unwrap();
        assert!(stubs["dplyr"].functions.contains_key("custom"));
        assert!(!stubs["dplyr"].functions.contains_key("filter"));
        assert!(stubs["base"].functions.contains_key("custom_base"));
        assert!(!stubs["base"].functions.contains_key("length"));
    }

    #[test]
    fn malformed_stub_error_names_the_file_and_lossy_load_keeps_valid_files() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "not json").unwrap();
        std::fs::write(dir.path().join("good.json"), fixture(Some("good"), "ok")).unwrap();

        let error = load_stub_dir(dir.path()).unwrap_err();
        assert!(error.to_string().contains(&bad.display().to_string()));
        let (stubs, errors) = load_stub_dir_with_warnings(dir.path()).unwrap();
        assert!(stubs.contains_key("good"));
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn schema_two_function_semantics_load_and_schema_one_remains_compatible() {
        let json = r#"{"schema_version":"2","package":"fixture","version":"test","functions":{"predicate":{"params":["x"],"return":{"mode":"logical","length":"1"},"predicate":{"subject_param":"x","target":{"mode":"null","length":"0"}}},"check":{"params":["x","arg","call"],"return":{"mode":"null","length":"0"},"assertion":{"subject_param":"x","target":{"mode":"character","length":"1"},"provenance":{"kind":"standalone_types_check","fingerprint_params":["arg","call"]}}}}}"#;
        let typeshed = parse_typeshed(json, Path::new("fixture.json")).unwrap();
        assert!(typeshed.functions["predicate"].predicate.is_some());
        assert!(typeshed.functions["check"].assertion.is_some());
        assert_eq!(
            parse_typeshed(&fixture(Some("legacy"), "f"), Path::new("legacy.json"))
                .unwrap()
                .schema_version
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn sole_argument_force_contracts_are_validated() {
        use serde_json::json;
        let valid = json!({"schema_version":"2", "package":"fixture", "version":"test",
            "functions":{"f":{"params":["x"], "return":"arg0",
                "force":{"kind":"sole_argument", "param":"x", "allow_named":true}}}});
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let validate = |value: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_string(value).unwrap()).unwrap();
            validate_stub_dirs(&[dir.path().to_path_buf()])
        };
        assert_eq!(validate(&valid).error_count(), 0);
        for (pointer, value, message) in [
            (
                "/functions/f/force/kind",
                json!("always"),
                "unknown variant",
            ),
            ("/functions/f/force/extra", json!(true), "unknown field"),
            (
                "/functions/f/force/param",
                json!("absent"),
                "unknown parameter",
            ),
            ("/functions/f/params", json!(["y", "x"]), "first formal"),
            (
                "/functions/f/params",
                json!(["x", {"name":"y", "required":true}]),
                "must not be required",
            ),
            (
                "/functions/f/eval",
                json!({"x":"captures_promise"}),
                "normal evaluation",
            ),
            (
                "/functions/f/eval",
                json!({"x":"quoted_expression"}),
                "normal evaluation",
            ),
            (
                "/functions/f/force/allow_named",
                json!("yes"),
                "invalid type",
            ),
        ] {
            let mut invalid = valid.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            invalid.pointer_mut(parent).unwrap()[key] = value;
            let report = validate(&invalid);
            assert!(
                report
                    .problems
                    .iter()
                    .any(|problem| problem.message.contains(message)),
                "{pointer}: {report:?}"
            );
        }
        let mut dots = valid.clone();
        dots["functions"]["f"]["params"] = json!(["..."]);
        dots["functions"]["f"]["force"]["param"] = json!("...");
        assert!(
            validate(&dots)
                .problems
                .iter()
                .any(|problem| problem.message.contains("must be false"))
        );
        dots["functions"]["f"]["force"]["allow_named"] = json!(false);
        assert_eq!(validate(&dots).error_count(), 0);
        let mut missing = valid.clone();
        missing["functions"]["f"]["force"]
            .as_object_mut()
            .unwrap()
            .remove("allow_named");
        assert!(validate(&missing).error_count() > 0);
    }

    #[test]
    fn function_semantics_contracts_are_validated() {
        use serde_json::json;
        let valid: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/function-semantics.json")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let validate = |value: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_string(value).unwrap()).unwrap();
            validate_stub_dirs(&[dir.path().to_path_buf()])
        };
        for (field, value, message) in [
            (
                "injection",
                json!({"missing": "full"}),
                "unknown parameter `missing`",
            ),
            ("injection", json!({"f": "invalid"}), "unknown variant"),
            (
                "return_length",
                json!({"kind": "param_value", "param": "missing", "default_length": 0}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "missing", "values": ["yes", "no"]}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": []}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": ["test", "no"]}),
                "test must not also be a value",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": ["yes", "missing"]}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "unsupported", "test": "test", "values": ["yes", "no"]}),
                "unknown variant",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": [], "modes": {"integer": "integer"}}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x", "x"], "modes": {"integer": "integer"}}),
                "duplicate parameter `x`",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["missing"], "modes": {"integer": "integer"}}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x"], "modes": {}}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x"], "modes": {"integer": "list"}}),
                "unknown variant",
            ),
        ] {
            let mut invalid = valid.clone();
            invalid["functions"]["apply"][field] = value;
            let report = validate(&invalid);
            assert!(
                report.problems.iter().any(|p| p.message.contains(message)),
                "{report:?}"
            );
        }
        let mut invalid = valid.clone();
        invalid["functions"]["apply"]["higher_order"]["callback_return_mode"] = json!("list");
        assert!(validate(&invalid).error_count() > 0);
        let report = validate(&valid);
        assert_eq!(report.error_count(), 0, "{report:?}");
        assert_eq!(report.files, 1);

        for (pointer, value, message) in [
            (
                "/functions/apply/params",
                json!(["f", "f"]),
                "duplicate parameter `f`",
            ),
            (
                "/functions/recycle/params",
                json!(["...", "collapse", "recycle0", "..."]),
                "duplicate parameter `...`",
            ),
            (
                "/functions/recycle/return_length/all_values_zero",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/collapse/when",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/collapse/length",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/recycle0/when",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/recycle0/any_value_zero",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/intersect_like/return_length/params",
                json!([]),
                "require at least one parameter, without duplicates",
            ),
            (
                "/functions/check_string/assertion/provenance/fingerprint_params",
                json!(["call", "arg"]),
                "unsupported provenance",
            ),
            (
                "/functions/check_string/assertion/provenance/kind",
                json!("unsupported"),
                "unknown variant",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "length_arg":99}),
                "result.length_arg: must identify a formal parameter",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "source_arg":99}),
                "result.source_arg: must identify a formal parameter",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "template_position":99}),
                "result.template_position: must identify a formal parameter",
            ),
            (
                "/functions/check_string/params",
                json!(["x", "allow_null", "allow_na", "arg"]),
                "unknown parameter `call`",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["recycle0"]),
                "collapse.param: must declare a control parameter",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["collapse"]),
                "recycle0.param: must declare a control parameter",
            ),
            (
                "/functions/intersect_like/return_length/params",
                json!(["x", "y", "x"]),
                "require at least one parameter, without duplicates",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!([]),
                "must not be empty",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!(["...", "..."]),
                "disjoint and unique",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["collapse", "recycle0", "collapse"]),
                "disjoint and unique",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!(["collapse"]),
                "disjoint and unique",
            ),
            (
                "/functions/source_like/conditional_scope_effect/current_scope_when/equals",
                json!(false),
                "only `equals: true` is supported",
            ),
            (
                "/functions/apply/higher_order/callback_position",
                json!(2),
                "callback_position",
            ),
            (
                "/functions/apply/higher_order/callback_position",
                json!(0),
                "callback_position",
            ),
            (
                "/functions/apply/higher_order/callback_param",
                json!("missing"),
                "callback_position",
            ),
            (
                "/functions/intersect_like/return_length",
                json!({"kind":"zero_if_any_param_zero", "params":["x","y"], "extra":true}),
                "unknown field",
            ),
            (
                "/functions/recycle/return_length/collapse",
                json!({"param":"collapse", "when":"non_null", "length":"1", "any_value_zero":null}),
                "unknown field",
            ),
            (
                "/functions/recycle/return_length/recycle0",
                json!({"param":"recycle0", "when":"true", "any_value_zero":"zero", "length":null}),
                "unknown field",
            ),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            let report = validate(&invalid);
            assert!(
                report
                    .problems
                    .iter()
                    .any(|problem| problem.message.contains(message)),
                "{pointer}: expected {message}: {report:?}"
            );
        }
    }

    #[test]
    fn s3_method_parameter_names_must_be_unique() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        for (params, errors) in [
            (serde_json::json!(["x", "..."]), 0),
            (serde_json::json!(["x", {"name": "x"}]), 1),
            (serde_json::json!(["...", "..."]), 1),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "s3_methods": [{
                    "generic": "print", "class": "example",
                    "params": params, "return": {"mode": "opaque", "length": "unknown", "na": false}
                }]
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
            assert_eq!(report.error_count(), errors, "{report:?}");
            if errors > 0 {
                assert!(
                    report.problems[0].message.starts_with(
                        "s3_methods[print.example].params[1].name: duplicate parameter"
                    )
                );
            }
        }
    }

    #[test]
    fn attaches_name_other_packages_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        for (attaches, errors) in [
            (serde_json::json!(["dplyr", "tidyr"]), 0),
            (serde_json::json!(["dplyr", "dplyr"]), 1),
            (serde_json::json!(["fixture"]), 1),
            (serde_json::json!([""]), 1),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "attaches": attaches
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
            assert_eq!(report.error_count(), errors, "{attaches}: {report:?}");
        }
    }

    #[test]
    fn duplicate_definitions_are_rejected_before_loading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let signature = r#"{"params": [], "return": "arg0"}"#;
        let duplicate_functions = format!(
            r#"{{"schema_version":"2","package":"fixture","version":"test","functions":{{"f":{signature},"f":{signature}}}}}"#
        );
        std::fs::write(&path, duplicate_functions).unwrap();
        assert!(
            load_stub_file(&path)
                .unwrap_err()
                .to_string()
                .contains("duplicate function `f`")
        );
        assert_eq!(
            validate_stub_dirs(&[dir.path().to_path_buf()]).error_count(),
            1
        );
        for (generic, class, errors) in [
            ("print", "example", 1),
            ("print", "other", 0),
            ("summary", "example", 0),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "s3_methods": [
                    {"generic": "print", "class": "example", "params": [], "return": "arg0"},
                    {"generic": generic, "class": class, "params": [], "return": "arg0"}
                ]
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            assert_eq!(
                validate_stub_dirs(&[dir.path().to_path_buf()]).error_count(),
                errors
            );
            if errors == 0 {
                assert_eq!(load_stub_file(&path).unwrap().s3_methods.len(), 2);
            } else {
                let error = load_stub_file(&path).unwrap_err().to_string();
                assert!(
                    error.contains("print.example") && error.contains("fixture.json"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn unsupported_schema_is_rejected_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.json");
        let json = fixture(Some("future"), "f")
            .replace(r#""schema_version":"1""#, r#""schema_version":"3""#);
        std::fs::write(&path, json).unwrap();
        let error = load_stub_dir(dir.path()).unwrap_err();
        assert!(matches!(error, TypeshedError::UnsupportedSchema { .. }));
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[test]
    fn typeshed_preserves_embedded_schema_version() {
        let t = load_base().expect("loads");
        assert_eq!(t.schema_version.as_deref(), Some("2"));
    }

    #[test]
    fn every_known_package_loads() {
        let report = validate_stub_dirs(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor")]);
        assert_eq!(report.error_count(), 0, "{report:?}");
        assert_eq!(
            report.files,
            known_packages().count() + 1,
            "every vendored package must be embedded (plus base)"
        );
        for name in known_packages() {
            assert!(load_package(name).is_some(), "{name} must load");
        }
    }

    #[test]
    fn stub_prefilters_never_miss_a_declaration() {
        // The substring prefilters back lazy loading: a gated scan skips
        // exactly the packages for which they return `false`, so a
        // `false` next to a real declaration would silently drop data.
        // Parse every stub and hold them to that guarantee.
        for name in known_packages() {
            let typeshed = load_package(name).expect("vendored stub parses");
            let declares_injects = typeshed
                .functions
                .values()
                .chain(typeshed.s3_methods.values())
                .any(|signature| !signature.injects.is_empty());
            assert!(
                !declares_injects || package_has_injects(name),
                "{name}: declares injects but the prefilter misses it"
            );
            assert!(
                typeshed.s3_methods.is_empty() || package_has_s3_methods(name),
                "{name}: declares s3_methods but the prefilter misses it"
            );
            assert!(
                !typeshed.partial || package_is_partial(&BTreeMap::new(), name),
                "{name}: declares partial but the prefilter misses it"
            );
        }
        // Pin the current inventory so a data change that flips a
        // prefilter is a deliberate one.
        for name in ["R6", "S7", "withr"] {
            assert!(package_has_injects(name), "{name} declares injects");
        }
        assert!(package_has_s3_methods("survival"));
        assert!(!package_has_injects("dplyr"));
        assert!(!package_has_s3_methods("dplyr"));
        assert!(!package_has_injects("doesnotexist"));
        assert!(!package_has_s3_methods("doesnotexist"));
    }

    #[test]
    fn literal_lengths_are_not_limited_to_the_vendored_inventory() {
        for length in [0, 1, 10, 999_999, usize::MAX] {
            assert_eq!(
                JsonLength::parse(&length.to_string()),
                Some(JsonLength::Known(length))
            );
        }
        for invalid in ["", "-1", "+1", "1.5", " 1", "184467440737095516160"] {
            assert_eq!(JsonLength::parse(invalid), None);
        }
    }

    #[test]
    fn unknown_return_slot_is_rejected() {
        let json = r#"{"params":[],"return":"arg_0"}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn params_accept_legacy_names_and_typed_objects() {
        let json = r#"{"params":["x",{"name":"trim","type":{"mode":"logical","length":"1"},"required":true,"default":false}],"return":"arg0"}"#;
        let signature: FunctionSig = serde_json::from_str(json).unwrap();
        assert_eq!(signature.params[0].name, "x");
        assert!(!signature.params[0].required);
        assert_eq!(signature.params[1].name, "trim");
        assert_eq!(signature.params[1].type_.as_ref().unwrap().mode, "logical");
        assert!(signature.params[1].required);
        assert_eq!(signature.params[1].default, Some(false));
    }

    #[test]
    fn function_injects_are_parsed() {
        let json = r#"{"params":["new","code"],"injects":[{"into":["code"],"strings_from":["new"],"names":["self"]}],"return":{"mode":"opaque","length":"unknown"}}"#;
        let signature: FunctionSig = serde_json::from_str(json).unwrap();
        assert_eq!(signature.injects.len(), 1);
        assert_eq!(signature.injects[0].into, ["code"]);
        assert_eq!(signature.injects[0].strings_from, ["new"]);
        assert_eq!(signature.injects[0].names, ["self"]);
    }

    #[test]
    fn param_objects_reject_unknown_fields() {
        let json = r#"{"params":[{"name":"x","optional":true}],"return":"arg0"}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn signatures_reject_unknown_fields() {
        let json = r#"{"params":[],"return":"arg0","returns":null}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn s3_entries_reject_unknown_fields() {
        let json = r#"{"schema_version":"1","package":"p","version":"test","functions":{},"s3_methods":[{"generic":"print","class":"foo","params":["x"],"return":"arg0","typo":true}]}"#;
        let error = parse_typeshed(json, Path::new("p.json")).unwrap_err();
        assert!(
            error.to_string().contains("unknown field `typo`"),
            "{error}"
        );
    }

    #[test]
    fn s3_entries_split_the_dispatch_key_from_the_signature() {
        let json = r#"{"schema_version":"1","package":"p","version":"test","functions":{},"s3_methods":[{"generic":"print","class":"foo","params":["x"],"no_return":true,"return":{"mode":"null","length":"0"}}]}"#;
        let typeshed = parse_typeshed(json, Path::new("p.json")).unwrap();
        let signature = &typeshed.s3_methods[&("print".to_string(), "foo".to_string())];
        assert_eq!(signature.param_names().collect::<Vec<_>>(), ["x"]);
        assert!(signature.no_return);
    }

    #[test]
    fn signatures_round_trip_through_json() {
        let base = load_base().expect("loads");
        for signature in base.functions.values().chain(base.s3_methods.values()) {
            let json = serde_json::to_string(signature).unwrap();
            assert!(
                json.contains("\"return\":"),
                "field must stay `return`: {json}"
            );
            assert!(!json.contains("\"return_\":"), "{json}");
            assert_eq!(
                &serde_json::from_str::<FunctionSig>(&json).unwrap(),
                signature
            );
        }
    }

    #[test]
    fn load_package_unknown_returns_none() {
        assert!(load_package("doesnotexist").is_none());
    }

    #[test]
    fn load_package_returns_the_cached_instance_per_package() {
        // Parsing is cached per package: repeated loads hand out the same
        // instance, and looking up one package does not require touching
        // any other package's JSON.
        assert!(std::ptr::eq(
            load_package("dplyr").expect("dplyr is known"),
            load_package("dplyr").expect("dplyr is known"),
        ));
    }

    #[test]
    fn is_known_package_recognises_known() {
        assert!(is_known_package("dplyr"));
        assert!(is_known_package("survival"));
        assert!(is_known_package("brms"));
        assert!(is_known_package("posterior"));
        assert!(!is_known_package("forcats"));
        assert!(!is_known_package("doesnotexist"));
    }

    #[test]
    fn partial_flag_defaults_false_and_distinguishes_complete_exports() {
        let partial_json = r#"{"schema_version":"2","package":"mypartial","version":"0.0.1","partial":true,"functions":{"foo":{"params":["x"],"return":{"mode":"opaque","length":"unknown"}}}}"#;
        let complete_json = r#"{"schema_version":"2","package":"mycomplete","version":"0.0.1","functions":{"foo":{"params":["x"],"return":{"mode":"opaque","length":"unknown"}}}}"#;
        let partial = parse_typeshed(partial_json, Path::new("mypartial.json")).unwrap();
        let complete = parse_typeshed(complete_json, Path::new("mycomplete.json")).unwrap();
        assert!(partial.partial);
        assert!(!complete.partial);

        let mut user_stubs = BTreeMap::new();
        user_stubs.insert("mypartial".to_string(), partial);
        user_stubs.insert("mycomplete".to_string(), complete);

        assert!(package_is_partial(&user_stubs, "mypartial"));
        assert!(!package_has_complete_exports(&user_stubs, "mypartial"));
        assert!(!package_is_partial(&user_stubs, "mycomplete"));
        assert!(package_has_complete_exports(&user_stubs, "mycomplete"));
        assert!(!package_is_partial(&user_stubs, "doesnotexist"));
        assert!(!package_has_complete_exports(&user_stubs, "doesnotexist"));
    }

    #[test]
    fn input_mode_accepts_multi_mode_outcomes_and_drop_controls() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "demo",
            "version": "0.0.1",
            "functions": {
                "sum_like": {
                    "params": ["...", {"name": "na.rm", "default": true}],
                    "return": {"mode": "opaque", "length": "1"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["..."],
                        "modes": {
                            "logical": "integer",
                            "integer": ["integer", "double"],
                            "double": "double"
                        },
                        "drop_controls": ["na.rm"]
                    }
                },
                "range_like": {
                    "params": ["..."],
                    "return": {"mode": "opaque", "length": "2"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["..."],
                        "modes": {"integer": "integer", "double": "double"},
                        "empty": "double",
                        "drop_controls": ["na.rm", "finite"]
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("demo.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        // Empty outcome array and duplicate modes must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "bad",
            "version": "0.0.1",
            "functions": {
                "f": {
                    "params": ["x"],
                    "return": {"mode": "opaque", "length": "1"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["x"],
                        "modes": {"integer": [], "double": ["double", "double"]},
                        "drop_controls": ["x"]
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("bad.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert!(bad_report.error_count() >= 3, "{:?}", bad_report.problems);
    }

    #[test]
    fn recycled_values_accepts_any_value_zero_without_controls() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "demo",
            "version": "0.0.1",
            "functions": {
                "round_like": {
                    "params": ["x", "digits"],
                    "return": {"mode": "double", "length": "unknown"},
                    "return_length": {
                        "kind": "recycled_values",
                        "value_params": ["x", "digits"],
                        "any_value_zero": "zero"
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("demo.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        // Missing both all_values_zero and any_value_zero must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "bad",
            "version": "0.0.1",
            "functions": {
                "f": {
                    "params": ["x", "y"],
                    "return": {"mode": "double", "length": "unknown"},
                    "return_length": {
                        "kind": "recycled_values",
                        "value_params": ["x", "y"]
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("bad.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert!(bad_report.error_count() > 0, "{:?}", bad_report.problems);
    }

    #[test]
    fn declarative_network_call_and_format_template_tags_parse_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "myhttp",
            "version": "0.1.0",
            "functions": {
                "fetch": {
                    "params": ["url"],
                    "return": {"mode": "character", "length": "1"},
                    "network_call": true
                },
                "msg": {
                    "params": ["message", "..."],
                    "return": {"mode": "null", "length": "0"},
                    "format_template": "cli_message"
                },
                "vtext": {
                    "params": ["..."],
                    "return": {"mode": "null", "length": "0"},
                    "format_template": "cli_variadic_text"
                }
            }
        }"#;
        std::fs::write(dir.path().join("myhttp.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed: Typeshed = serde_json::from_str(stub).unwrap();
        assert!(parsed.functions["fetch"].network_call);
        assert_eq!(parsed.functions["fetch"].format_template, None);
        assert_eq!(
            parsed.functions["msg"].format_template,
            Some(FormatTemplateKind::CliMessage)
        );
        assert_eq!(
            parsed.functions["vtext"].format_template,
            Some(FormatTemplateKind::CliVariadicText)
        );

        // Unknown format_template variants must be rejected.
        let bad = stub.replace("cli_message", "unknown_kind");
        assert!(serde_json::from_str::<Typeshed>(&bad).is_err());
    }

    #[test]
    fn validate_provenance_accepts_valid_and_rejects_invalid_specs() {
        let dir = tempfile::tempdir().unwrap();
        let valid = r#"{
            "schema_version": "2",
            "package": "provdemo",
            "version": "0.1.0",
            "provenance": "formals-audited",
            "functions": {
                "a": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1"},
                    "provenance": "audited"
                },
                "b": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1"},
                    "provenance": {"return": "audited", "params": "authored"}
                }
            }
        }"#;
        std::fs::write(dir.path().join("provdemo.json"), valid).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        for (label, bad_prov) in [
            ("unknown tier", "\"verified\""),
            (
                "unknown claim key",
                "{\"return\": \"audited\", \"extra\": \"audited\"}",
            ),
            ("empty claim object", "{}"),
            ("wrong json type", "42"),
        ] {
            let bad_dir = tempfile::tempdir().unwrap();
            let stub = format!(
                r#"{{
                    "schema_version": "2",
                    "package": "badprov",
                    "version": "0.1.0",
                    "functions": {{
                        "f": {{
                            "params": ["x"],
                            "return": {{"mode": "integer", "length": "1"}},
                            "provenance": {bad_prov}
                        }}
                    }}
                }}"#
            );
            std::fs::write(bad_dir.path().join("badprov.json"), stub).unwrap();
            let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
            assert!(
                bad_report.error_count() > 0,
                "expected error for {label}: {:?}",
                bad_report.problems
            );
        }
    }

    #[test]
    fn standard_package_inventories_are_complete_and_schema_overrides_validate() {
        assert!(
            load_base()
                .unwrap()
                .standard_packages
                .keys()
                .map(String::as_str)
                .eq(STANDARD_PACKAGES.iter().copied()),
            "base.json must carry an inventory for every standard package"
        );
        let base = load_base().unwrap();
        assert!(base.standard_package_has_export("base", "toupper"));
        assert!(!base.standard_package_has_export("stats", "toupper"));
        assert!(base.standard_package_has_export("stats", "rnorm"));
        assert!(!base.standard_package_has_export("base", "rnorm"));
        assert!(base.standard_package_has_export("datasets", "mtcars"));
        assert!(!base.standard_package_has_namespace_member("datasets", "mtcars"));
        assert!(!base.standard_package_has_export("stats", "diff.ts"));
        assert!(base.standard_package_has_namespace_member("stats", "diff.ts"));
        assert_eq!(base.standard_package_export_owner("rnorm"), Some("stats"));
        assert_eq!(base.standard_package_export_owner("toupper"), Some("base"));
        assert_eq!(base.standard_package_export_owner("plot"), Some("base"));
        assert!(
            base.standard_package_exports("datasets")
                .contains(&"mtcars")
        );
        assert!(!base.standard_package_exports("stats").contains(&"diff.ts"));

        // Explicit `standard_packages` schema field overrides named packages
        // while keeping built-in fallback for omitted standard packages.
        let dir = tempfile::tempdir().unwrap();
        let good = r#"{
            "schema_version": "2",
            "package": "base",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "base": { "exports": ["custom_base"] },
                "stats": { "exports": ["custom_stat"], "internals": ["secret_stat"] }
            }
        }"#;
        std::fs::write(dir.path().join("base.json"), good).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed = parse_typeshed(good, Path::new("base.json")).unwrap();
        assert!(parsed.standard_package_has_export("base", "custom_base"));
        assert!(!parsed.standard_package_has_export("base", "toupper"));
        assert!(parsed.standard_package_has_namespace_member("stats", "secret_stat"));
        assert!(!parsed.standard_package_has_export("stats", "secret_stat"));
        assert!(parsed.standard_package_has_export("datasets", "mtcars"));
        assert_eq!(
            parsed.standard_package_export_owner("mtcars"),
            Some("datasets")
        );

        // Unknown standard package, empty symbol, overlapping sets, and non-base
        // `standard_packages` are all rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad = r#"{
            "schema_version": "2",
            "package": "base",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "dplyr": { "exports": ["filter"] },
                "stats": { "exports": ["", "dup"], "internals": ["dup"] }
            }
        }"#;
        std::fs::write(bad_dir.path().join("base.json"), bad).unwrap();
        let bad_non_base = r#"{
            "schema_version": "2",
            "package": "stats",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "stats": { "exports": ["rnorm"] }
            }
        }"#;
        std::fs::write(bad_dir.path().join("stats.json"), bad_non_base).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 4, "{:?}", bad_report.problems);
    }

    #[test]
    fn class_openness_and_enum_metadata_parse_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "vocab",
            "version": "0.1.0",
            "functions": {
                "align": {
                    "params": [
                        {
                            "name": "df",
                            "required": true,
                            "type": {
                                "mode": "list",
                                "length": "unknown",
                                "class": ["data.frame"],
                                "class_openness": "contains"
                            }
                        },
                        {
                            "name": "side",
                            "required": true,
                            "type": {
                                "mode": "character",
                                "length": "1",
                                "enum": ["left", "right", "center"]
                            }
                        }
                    ],
                    "return": {
                        "mode": "list",
                        "length": "unknown",
                        "class": ["tbl_df", "tbl"],
                        "class_openness": "prefix"
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("vocab.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed: Typeshed = serde_json::from_str(stub).unwrap();
        let sig = &parsed.functions["align"];
        assert_eq!(
            sig.params[0].type_.as_ref().unwrap().class_openness,
            Some(JsonClassOpenness::Contains)
        );
        assert_eq!(
            sig.params[1].type_.as_ref().unwrap().enum_values,
            vec!["left", "right", "center"]
        );
        match &sig.return_ {
            ReturnSpec::Concrete(ret) => {
                assert_eq!(ret.class_openness, Some(JsonClassOpenness::Prefix));
            }
            other => panic!("expected Concrete return, got {other:?}"),
        }

        // Invalid combinations: class_openness without class, non-character enum, duplicate enum.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "badvocab",
            "version": "0.1.0",
            "functions": {
                "f1": {
                    "params": ["x"],
                    "return": {"mode": "list", "length": "unknown", "class_openness": "contains"}
                },
                "f2": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1", "enum": ["a"]}
                },
                "f3": {
                    "params": ["x"],
                    "return": {"mode": "character", "length": "1", "enum": ["a", "a"]}
                },
                "f4": {
                    "params": ["x"],
                    "return": {
                        "mode": "list",
                        "length": "unknown",
                        "class": ["c1", "c2", "c3", "c4", "c5"],
                        "class_openness": "exact"
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("badvocab.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 4, "{:?}", bad_report.problems);

        // Enum cardinality boundary: 32 distinct values accepted, 33 rejected.
        let make_enum_stub = |pkg: &str, count: usize| {
            let vals: Vec<String> = (0..count).map(|i| format!("\"v{i}\"")).collect();
            format!(
                r#"{{"schema_version":"2","package":"{pkg}","version":"0.1.0","functions":{{"f":{{"params":["x"],"return":{{"mode":"character","length":"1","enum":[{}]}}}}}}}}"#,
                vals.join(",")
            )
        };
        let dir32 = tempfile::tempdir().unwrap();
        std::fs::write(dir32.path().join("ok32.json"), make_enum_stub("ok32", 32)).unwrap();
        let report32 = validate_stub_dirs(&[dir32.path().to_path_buf()]);
        assert_eq!(report32.error_count(), 0, "{:?}", report32.problems);

        let dir33 = tempfile::tempdir().unwrap();
        std::fs::write(dir33.path().join("bad33.json"), make_enum_stub("bad33", 33)).unwrap();
        let report33 = validate_stub_dirs(&[dir33.path().to_path_buf()]);
        assert_eq!(report33.error_count(), 1, "{:?}", report33.problems);
    }

    #[test]
    fn checkmate_and_vctrs_assertion_provenance_and_complete_params_validate() {
        let dir = tempfile::tempdir().unwrap();
        let good_stub = r#"{
            "schema_version": "2",
            "package": "mychecks",
            "version": "0.1.0",
            "functions": {
                "assert_str": {
                    "params": ["x", "na.ok", "null.ok", "add"],
                    "return": {"mode": "character", "length": "1"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "character", "length": "1"},
                        "allow_null_param": "null.ok",
                        "allow_na_param": "na.ok",
                        "collect_param": "add",
                        "provenance": {
                            "kind": "checkmate_assert",
                            "fingerprint_params": ["add"]
                        }
                    }
                },
                "vec_assert_like": {
                    "params": [{"name": "x", "required": true}, "ptype", "size", "arg", "call"],
                    "complete_params": false,
                    "return": {"mode": "opaque", "length": "unknown"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "opaque", "length": "unknown"},
                        "ptype_param": "ptype",
                        "length_param": "size",
                        "provenance": {
                            "kind": "vctrs_assert",
                            "fingerprint_params": ["arg", "call"]
                        }
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("mychecks.json"), good_stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        let loaded = load_stub_dir(dir.path()).unwrap();
        let stub = loaded.get("mychecks").unwrap();
        assert_eq!(
            stub.functions["assert_str"]
                .assertion
                .as_ref()
                .unwrap()
                .provenance
                .kind,
            AssertionProvenanceKind::CheckmateAssert
        );
        assert_eq!(
            stub.functions["vec_assert_like"].complete_params,
            Some(false)
        );

        // Unknown collect_param / ptype_param must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "badchecks",
            "version": "0.1.0",
            "functions": {
                "f": {
                    "params": ["x"],
                    "return": {"mode": "opaque", "length": "unknown"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "character", "length": "1"},
                        "collect_param": "missing_add",
                        "ptype_param": "missing_ptype",
                        "provenance": {"kind": "checkmate_assert"}
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("badchecks.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 2, "{:?}", bad_report.problems);
    }

    #[test]
    fn package_specs_sorted_and_build_time_flags_are_sound() {
        assert!(
            PACKAGE_SPECS.windows(2).all(|w| w[0].name < w[1].name),
            "PACKAGE_SPECS must stay sorted for binary search"
        );
        for spec in &PACKAGE_SPECS {
            assert!(is_known_package(spec.name));
            let stub = spec.load();
            let has_injects = stub.functions.values().any(|sig| !sig.injects.is_empty());
            let has_s3_methods = !stub.s3_methods.is_empty();
            let has_network_call = stub.functions.values().any(|sig| sig.network_call);
            let has_format_template = stub
                .functions
                .values()
                .any(|sig| sig.format_template.is_some());
            let has_schema_semantics = stub
                .functions
                .values()
                .any(FunctionSig::has_schema_semantics);

            if has_injects {
                assert!(package_has_injects(spec.name), "{}", spec.name);
                assert!(
                    packages_with_injects().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if has_s3_methods {
                assert!(package_has_s3_methods(spec.name), "{}", spec.name);
                assert!(
                    packages_with_s3_methods().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if stub.partial {
                assert!(spec.partial, "{}", spec.name);
            }
            if has_network_call {
                assert!(package_has_network_call(spec.name), "{}", spec.name);
            }
            if has_format_template {
                assert!(package_has_format_template(spec.name), "{}", spec.name);
            }
            if has_schema_semantics {
                assert!(package_has_schema_semantics(spec.name), "{}", spec.name);
            }
            if !stub.attaches.is_empty() {
                assert!(package_has_attaches(spec.name), "{}", spec.name);
            }
            if !stub.datasets.is_empty() {
                assert!(package_has_datasets(spec.name), "{}", spec.name);
            }
        }
        // Verify build-time EMBEDDED_EVAL_FUNCTIONS and
        // EMBEDDED_CAPTURES_PROMISE_FUNCTIONS match exact serde_json parse.
        let mut expected_eval: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        let mut expected_capture: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        let base = load_base_cached().expect("base");
        for (fn_name, sig) in &base.functions {
            if sig
                .eval
                .values()
                .any(|mode| *mode == EvalMode::CapturesPromise)
            {
                expected_capture
                    .entry(fn_name.clone())
                    .or_default()
                    .push("base");
            }
        }
        for spec in &PACKAGE_SPECS {
            let stub = spec.load();
            for (fn_name, sig) in &stub.functions {
                if !sig.eval.is_empty() {
                    expected_eval
                        .entry(fn_name.clone())
                        .or_default()
                        .push(spec.name);
                }
                if sig
                    .eval
                    .values()
                    .any(|mode| *mode == EvalMode::CapturesPromise)
                {
                    expected_capture
                        .entry(fn_name.clone())
                        .or_default()
                        .push(spec.name);
                }
            }
        }
        assert_eq!(EMBEDDED_EVAL_FUNCTIONS.len(), expected_eval.len());
        for (fn_name, pkgs) in &expected_eval {
            assert_eq!(
                embedded_eval_packages_for(fn_name),
                pkgs.as_slice(),
                "mismatch for eval function `{fn_name}`"
            );
        }
        assert_eq!(
            EMBEDDED_CAPTURES_PROMISE_FUNCTIONS.len(),
            expected_capture.len()
        );
        for (fn_name, mut pkgs) in expected_capture {
            pkgs.sort();
            pkgs.dedup();
            assert_eq!(
                embedded_captures_promise_packages_for(&fn_name),
                pkgs.as_slice(),
                "mismatch for captures_promise function `{fn_name}`"
            );
        }
        assert!(embedded_eval_packages_for("c").is_empty());
        assert!(embedded_eval_packages_for("print").is_empty());
        assert!(embedded_captures_promise_packages_for("c").is_empty());
    }

    #[test]
    fn cloned_or_mutated_typeshed_never_reads_stale_indexes() {
        // Warm cached indexes on the process-cached base stub first.
        let cached = load_base_cached().expect("base");
        assert!(!cached.has_ambient("__ry_test_ambient__"));
        assert!(!cached.has_schema_semantics_fn("__ry_test_schema__"));

        // Clone and mutate public fields both before and after querying.
        let mut cloned = cached.clone();
        assert!(!cloned.has_ambient("__ry_test_ambient__"));
        cloned.globals.ambient.push("__ry_test_ambient__".into());
        assert!(cloned.has_ambient("__ry_test_ambient__"));

        cloned
            .globals
            .s3_generics
            .push("__ry_test_generic__".into());
        assert!(cloned.has_s3_generic("__ry_test_generic__"));

        assert!(!cloned.has_schema_semantics_fn("__ry_test_schema__"));
        let mut sig = cloned.functions.values().next().expect("sig").clone();
        sig.schema_effect = Some(SchemaEffect::Join);
        cloned.functions.insert("__ry_test_schema__".into(), sig);
        assert!(cloned.has_schema_semantics_fn("__ry_test_schema__"));

        assert!(!cloned.has_schema_semantics_fn("__ry_test_mask__"));
        let mut mask_sig = cloned.functions.values().next().expect("sig").clone();
        mask_sig.schema_effect = None;
        mask_sig.eval.insert("x".into(), EvalMode::DataMask);
        cloned.functions.insert("__ry_test_mask__".into(), mask_sig);
        assert!(cloned.has_schema_semantics_fn("__ry_test_mask__"));

        let mut custom_stats = PackageNamespaceInventory::default();
        custom_stats.exports.insert("__ry_test_export__".into());
        cloned
            .standard_packages
            .insert("stats".into(), custom_stats);
        assert!(cloned.standard_package_has_export("stats", "__ry_test_export__"));
        assert!(!cloned.standard_package_has_export("stats", "__ry_test_export_2__"));
        cloned
            .standard_packages
            .get_mut("stats")
            .unwrap()
            .exports
            .insert("__ry_test_export_2__".into());
        assert!(cloned.standard_package_has_export("stats", "__ry_test_export_2__"));
    }

    #[test]
    fn compiled_embedded_stubs_match_normative_json_parse_exactly() {
        let vendor = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor");
        let paths = discover_stub_files(&vendor).expect("discover vendor stubs");
        assert_eq!(paths.len(), PACKAGE_SPECS.len() + 1);
        for path in paths {
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let from_json = load_stub_file(&path).expect("parse vendor json");
            let from_bin = if stem == "base" {
                load_base().expect("load_base")
            } else {
                load_package(stem).expect("load_package").clone()
            };
            assert_eq!(from_bin.schema_version, from_json.schema_version, "{stem}");
            assert_eq!(from_bin.package, from_json.package, "{stem}");
            assert_eq!(from_bin.version, from_json.version, "{stem}");
            assert_eq!(from_bin.partial, from_json.partial, "{stem}");
            assert_eq!(from_bin.provenance, from_json.provenance, "{stem}");
            assert_eq!(
                from_bin.exports_complete, from_json.exports_complete,
                "{stem}"
            );
            assert_eq!(from_bin.globals, from_json.globals, "{stem}");
            assert_eq!(from_bin.attaches, from_json.attaches, "{stem}");
            assert_eq!(
                from_bin.standard_packages, from_json.standard_packages,
                "{stem}"
            );
            assert_eq!(from_bin.functions, from_json.functions, "{stem}");
            assert_eq!(from_bin.datasets, from_json.datasets, "{stem}");
            assert_eq!(from_bin.s3_methods, from_json.s3_methods, "{stem}");

            if stem == "base" {
                assert_eq!(
                    embedded_base_s3_generics(),
                    from_json
                        .globals
                        .s3_generics
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                );
                assert_eq!(
                    embedded_base_s3_split_denylist(),
                    from_json
                        .globals
                        .s3_split_denylist
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                );
                for (name, sig) in &from_json.functions {
                    assert!(embedded_base_has_function(name), "base fn {name}");
                    assert_eq!(embedded_base_function(name), Some(sig), "base fn {name}");
                    assert_eq!(
                        embedded_base_has_schema_semantics_fn(name),
                        sig.has_schema_semantics(),
                        "base schema {name}"
                    );
                }
                for (name, ds) in &from_json.datasets {
                    assert!(embedded_base_has_dataset(name), "base ds {name}");
                    assert_eq!(embedded_base_dataset(name), Some(ds), "base ds {name}");
                }
                for ((g, c), sig) in &from_json.s3_methods {
                    assert!(embedded_base_has_s3_method(g, c), "base s3 {g}.{c}");
                    assert_eq!(embedded_base_s3_method(g, c), Some(sig), "base s3 {g}.{c}");
                }
                for name in &from_json.globals.ambient {
                    assert!(embedded_base_has_ambient(name));
                }
                for name in &from_json.globals.ambient_functions {
                    assert!(embedded_base_has_ambient_function(name));
                }
                for name in &from_json.globals.s3_generics {
                    assert!(embedded_base_has_s3_generic(name));
                }
                for name in &from_json.globals.s3_split_denylist {
                    assert!(embedded_base_has_s3_split_denylist(name));
                }
                for (pkg, inv) in &from_json.standard_packages {
                    for sym in &inv.exports {
                        assert!(embedded_base_standard_package_has_export(pkg, sym));
                        assert!(embedded_base_standard_package_has_namespace_member(
                            pkg, sym
                        ));
                    }
                    for sym in &inv.lazydata {
                        assert!(embedded_base_standard_package_has_export(pkg, sym));
                        assert!(!embedded_base_standard_package_has_namespace_member(
                            pkg, sym
                        ));
                    }
                    for sym in &inv.internals {
                        assert!(!embedded_base_standard_package_has_export(pkg, sym));
                        assert!(embedded_base_standard_package_has_namespace_member(
                            pkg, sym
                        ));
                    }
                    let expected_exports: Vec<&str> = inv
                        .exports
                        .iter()
                        .chain(inv.lazydata.iter())
                        .map(String::as_str)
                        .collect();
                    assert_eq!(
                        embedded_base_standard_package_exports(pkg),
                        expected_exports
                    );
                }
                assert!(!embedded_base_has_function("__nonexistent_fn__"));
                assert_eq!(embedded_base_function("__nonexistent_fn__"), None);
                assert_eq!(embedded_base_dataset("__nonexistent_ds__"), None);
                assert_eq!(embedded_base_s3_method("print", "__nonexistent__"), None);
            } else {
                assert_eq!(
                    embedded_package_version(stem),
                    Some(from_json.version.as_str())
                );
                assert_eq!(
                    embedded_package_attaches(stem),
                    from_json
                        .attaches
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                );
                for (name, sig) in &from_json.functions {
                    assert!(embedded_package_has_function(stem, name), "{stem}::{name}");
                    assert_eq!(
                        embedded_package_function(stem, name),
                        Some(sig),
                        "{stem}::{name}"
                    );
                }
                for (name, ds) in &from_json.datasets {
                    assert_eq!(
                        embedded_package_dataset(stem, name),
                        Some(ds),
                        "{stem}::{name}"
                    );
                }
                for ((g, c), sig) in &from_json.s3_methods {
                    assert_eq!(
                        embedded_package_s3_method(stem, g, c),
                        Some(sig),
                        "{stem} s3 {g}.{c}"
                    );
                }
                let expected_bindings: Vec<&str> = from_json
                    .functions
                    .keys()
                    .chain(from_json.datasets.keys())
                    .chain(from_json.globals.ambient_functions.iter())
                    .map(String::as_str)
                    .collect();
                let actual_bindings: Vec<&str> =
                    embedded_package_binding_names(stem).unwrap().collect();
                assert_eq!(actual_bindings, expected_bindings, "{stem} bindings");
            }
        }
    }
}
