//! Static R package metadata extracted from R source and NAMESPACE files.
//!
//! This module establishes whether package-provided names are in scope. It
//! intentionally does not assign precise types: imported or attached exports
//! become opaque bindings unless an embedded typeshed can refine them.

use ry_core::SourceFile;
use ry_core::ast::{Expr, Stmt};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use ry_typeshed::Typeshed;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;

/// Per-file package facts that are not R bindings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PackageFacts {
    /// DESCRIPTION's Package name for a file in the package's R sources.
    /// Tests and scripts do not install their definitions in that namespace.
    pub source_package: Option<String>,
    /// `useDynLib(..., .fixes = "prefix")` prefixes. Any name starting with
    /// one resolves to a native routine.
    pub native_routine_prefixes: HashSet<String>,
    /// `useDynLib(..., .registration = TRUE)`. The registered entry points are
    /// declared in `src/`'s `R_registerRoutines` table; this flag also
    /// retains call-position support when source tables cannot be enumerated.
    pub native_registration: bool,
    /// Package `R/` code looks up its namespace, its imports, then base, and
    /// only then the search path, so attached packages cannot mask base
    /// there. Set only without whole-package `import()`s: an installed export
    /// list does not prove an import lacks a base name.
    pub base_before_search_path: bool,
    /// The `import()` directives of a NAMESPACE with statically known
    /// exclusions, for code that runs in the package namespace (`R/` sources
    /// and testthat runner files): each entry maps a package name to the
    /// binding names excluded by `except = ...` (empty for a whole import).
    /// R looks up imports, then base, then the search path, so an imported
    /// package masks base for every name not in its exclusion set. Directives
    /// whose `except` cannot be evaluated statically are omitted. `None` for
    /// scripts, and for a package without a NAMESPACE, where R imports every
    /// Imports/Depends package.
    pub namespace_imports: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Packages already attached before this file runs (`ry.toml` `packages`,
    /// DESCRIPTION `Depends`, the package itself, or testthat helpers).
    /// Re-attaching one with `library()` / `require()` is a no-op in R, so it
    /// must not be promoted ahead of packages attached earlier in the file.
    pub pre_attached: BTreeSet<String>,
    /// Non-`All` export selections for packages already attached before this
    /// file runs (e.g. a testthat helper calling `library(pkg, include.only = ...)`).
    /// Packages in `pre_attached` absent from this map attach all exports.
    pub pre_attached_selections: BTreeMap<String, AttachmentSelection>,
    /// Class and function names each fully read `RCPP_MODULE` in `src/`
    /// declares, for `Rcpp::loadModule(module, TRUE)`. Read only for a
    /// package whose R code calls `loadModule()`.
    pub rcpp_modules: Arc<BTreeMap<String, BTreeSet<String>>>,
    /// Packages permitted by this package's `DESCRIPTION` for the current
    /// file's directory (`R/` or `vignettes/` of a top-level package).
    /// `None` outside a top-level package with a `Package:` field or outside
    /// those directories.
    pub declared_packages: Option<Arc<BTreeSet<String>>>,
}

/// Bindings and whole-package imports declared by an R package NAMESPACE.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NamespaceMetadata {
    /// Native routine prefixes introduced by `useDynLib(..., .fixes = "prefix")`.
    pub native_routine_prefixes: HashSet<String>,
    /// Native routine names explicitly listed by `useDynLib(pkg, foo, bar)`.
    pub native_routines: HashSet<String>,
    /// Whether `useDynLib(..., .registration = TRUE)` enables registered
    /// symbols in native-call positions without enumerating C sources.
    pub native_registration: bool,
    /// Literal DLL names and binding prefixes with registration enabled.
    pub registered_native_libraries: Vec<(String, String)>,
    /// Names introduced by `importFrom(package, name, ...)`.
    pub imported_bindings: HashSet<String>,
    /// Exact package provenance for `importFrom(package, name, ...)` names.
    /// This lets metadata be applied to that binding without attaching every
    /// other export from the package.
    pub imported_from: HashMap<String, String>,
    /// Packages introduced by `import(package, ...)`.
    pub imported_packages: HashSet<String>,
    /// The subset of `imported_packages` whose `except` exclusions are
    /// statically known, mapping each package to its excluded binding names
    /// (empty for a whole import or a provably empty `except`).
    pub whole_imports: BTreeMap<String, BTreeSet<String>>,
    /// Whether the package root has a `NAMESPACE` file at all. Without one,
    /// R installs a namespace that imports every Imports/Depends package.
    pub has_namespace_file: bool,
    /// Names made public by `export(name, ...)`.
    pub exports: HashSet<String>,
    /// Whether `exportPattern()` may make names public beyond `exports`.
    pub export_patterns: bool,
    /// Whether `NAMESPACE` contains constructs whose full export set cannot be
    /// enumerated statically (`exportClasses`, `exportClassPattern`,
    /// `exportMethods`, non-literal `export(...)`, or conditional top-level
    /// statements such as `if (...)`).
    pub dynamic_exports: bool,
    /// Explicit `(generic, class)` registrations from `S3method()`.
    pub s3_methods: HashSet<(String, String)>,
    /// Custom function names from 3-argument `S3method(generic, class, fun)`.
    pub s3_method_functions: HashMap<(String, String), String>,
}

/// Fast-path parser for standard R `NAMESPACE` files consisting solely of
/// static directive calls (`export`, `import`, `importFrom`, `S3method`,
/// `useDynLib`, `exportPattern`, `exportClass*`, `exportMethods`,
/// `importClassesFrom`, `importMethodsFrom`). Returns `None` on any complex
/// R syntax (`if`, `for`, escapes, backticks, computed expressions, unknown
/// directives) so the caller falls back to full tree-sitter parsing and
/// [`namespace_metadata`].
pub fn parse_namespace_fast(src: &str) -> Option<NamespaceMetadata> {
    if src.starts_with('\u{feff}') {
        return None;
    }
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut metadata = NamespaceMetadata::default();
    let mut unknown_imports: BTreeSet<String> = BTreeSet::new();

    #[derive(Debug)]
    enum NsVal<'a> {
        Name(&'a str),
        Bool(bool),
        Null,
        NameList(Vec<&'a str>),
    }

    fn is_ident_start(b: u8) -> bool {
        b.is_ascii_alphabetic() || b == b'.'
    }

    fn is_ident_cont(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'.' || b == b'_'
    }

    fn is_reserved_word(s: &str) -> bool {
        matches!(
            s,
            "if" | "else"
                | "repeat"
                | "while"
                | "function"
                | "for"
                | "in"
                | "next"
                | "break"
                | "TRUE"
                | "FALSE"
                | "NULL"
                | "Inf"
                | "NaN"
                | "NA"
                | "NA_integer_"
                | "NA_real_"
                | "NA_complex_"
                | "NA_character_"
                | "..."
        ) || (s.starts_with("..")
            && s.len() > 2
            && s.as_bytes()[2..].iter().all(u8::is_ascii_digit))
    }

    fn skip_ws_and_comments(bytes: &[u8], pos: &mut usize) {
        while *pos < bytes.len() {
            match bytes[*pos] {
                b' ' | b'\t' | b'\r' | b'\n' => *pos += 1,
                b'#' => {
                    while *pos < bytes.len() && bytes[*pos] != b'\n' {
                        *pos += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn skip_hspace(bytes: &[u8], pos: &mut usize) {
        while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t') {
            *pos += 1;
        }
    }

    fn parse_plain_ident<'a>(src: &'a str, pos: &mut usize) -> Option<&'a str> {
        let bytes = src.as_bytes();
        let start = *pos;
        if start >= bytes.len() || !is_ident_start(bytes[start]) {
            return None;
        }
        // `.1` is a numeric literal in R, not an identifier.
        if bytes[start] == b'.' && bytes.get(start + 1).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        *pos += 1;
        while *pos < bytes.len() && is_ident_cont(bytes[*pos]) {
            *pos += 1;
        }
        Some(&src[start..*pos])
    }

    fn parse_simple_string<'a>(src: &'a str, pos: &mut usize) -> Option<&'a str> {
        let bytes = src.as_bytes();
        let quote = *bytes.get(*pos)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        *pos += 1;
        let start = *pos;
        while *pos < bytes.len() {
            let b = bytes[*pos];
            if b == b'\\' {
                return None;
            }
            if b == quote {
                let inner = &src[start..*pos];
                *pos += 1;
                return Some(inner);
            }
            *pos += 1;
        }
        None
    }

    fn parse_value<'a>(src: &'a str, pos: &mut usize, allow_c_list: bool) -> Option<NsVal<'a>> {
        let bytes = src.as_bytes();
        skip_ws_and_comments(bytes, pos);
        let b = *bytes.get(*pos)?;
        if b == b'"' || b == b'\'' {
            let s = parse_simple_string(src, pos)?;
            // Reject raw string prefixes or trailing operators handled later.
            return Some(NsVal::Name(s));
        }
        // Reject raw string literals r"(...)" / R"(...)".
        if matches!(b, b'r' | b'R')
            && bytes
                .get(*pos + 1)
                .is_some_and(|&c| c == b'"' || c == b'\'')
        {
            return None;
        }
        let start = *pos;
        let ident = parse_plain_ident(src, pos)?;
        if allow_c_list && ident == "c" {
            let save = *pos;
            skip_ws_and_comments(bytes, pos);
            if bytes.get(*pos) == Some(&b'(') {
                *pos += 1;
                let mut items = Vec::new();
                loop {
                    skip_ws_and_comments(bytes, pos);
                    if bytes.get(*pos) == Some(&b')') {
                        *pos += 1;
                        return Some(NsVal::NameList(items));
                    }
                    match parse_value(src, pos, false)? {
                        NsVal::Name(name) => items.push(name),
                        _ => return None,
                    }
                    skip_ws_and_comments(bytes, pos);
                    match bytes.get(*pos) {
                        Some(&b',') => {
                            *pos += 1;
                            skip_ws_and_comments(bytes, pos);
                            if matches!(bytes.get(*pos), Some(&b')' | &b',')) {
                                return None;
                            }
                        }
                        Some(&b')') => {
                            *pos += 1;
                            return Some(NsVal::NameList(items));
                        }
                        _ => return None,
                    }
                }
            }
            *pos = save;
        }
        // Allow `pkg::member` / `pkg:::member` (used by `S3method(pkg::gen, cls)`).
        if bytes.get(*pos..*pos + 2) == Some(b"::") {
            if is_reserved_word(ident) {
                return None;
            }
            *pos += 2;
            if bytes.get(*pos) == Some(&b':') {
                *pos += 1;
            }
            let member = parse_plain_ident(src, pos)?;
            if is_reserved_word(member) {
                return None;
            }
            return Some(NsVal::Name(&src[start..*pos]));
        }
        match ident {
            "TRUE" => Some(NsVal::Bool(true)),
            "FALSE" => Some(NsVal::Bool(false)),
            "NULL" => Some(NsVal::Null),
            _ if is_reserved_word(ident) => None,
            _ => Some(NsVal::Name(ident)),
        }
    }

    loop {
        skip_ws_and_comments(bytes, &mut pos);
        while bytes.get(pos) == Some(&b';') {
            pos += 1;
            skip_ws_and_comments(bytes, &mut pos);
        }
        if pos >= bytes.len() {
            break;
        }
        let directive = parse_plain_ident(src, &mut pos)?;
        if is_reserved_word(directive) {
            return None;
        }
        skip_hspace(bytes, &mut pos);
        if bytes.get(pos) != Some(&b'(') {
            return None;
        }
        pos += 1;

        let mut args: Vec<(Option<&str>, NsVal<'_>)> = Vec::new();
        loop {
            skip_ws_and_comments(bytes, &mut pos);
            if bytes.get(pos) == Some(&b')') {
                pos += 1;
                break;
            }
            let arg_start = pos;
            let mut arg_name: Option<&str> = None;
            if let Some(ident) = parse_plain_ident(src, &mut pos) {
                if !is_reserved_word(ident) {
                    let after_ident = pos;
                    skip_ws_and_comments(bytes, &mut pos);
                    if bytes.get(pos) == Some(&b'=') && bytes.get(pos + 1) != Some(&b'=') {
                        pos += 1;
                        arg_name = Some(ident);
                    } else {
                        pos = arg_start;
                        let _ = after_ident;
                    }
                } else {
                    pos = arg_start;
                }
            }
            let allow_c_list = directive == "import" && arg_name == Some("except");
            let val = parse_value(src, &mut pos, allow_c_list)?;
            args.push((arg_name, val));
            skip_ws_and_comments(bytes, &mut pos);
            match bytes.get(pos) {
                Some(&b',') => {
                    pos += 1;
                    // Reject trailing comma or empty argument to stay identical to RParser.
                    skip_ws_and_comments(bytes, &mut pos);
                    if matches!(bytes.get(pos), Some(&b')' | &b',')) {
                        return None;
                    }
                }
                Some(&b')') => {
                    pos += 1;
                    break;
                }
                _ => return None,
            }
        }

        // Verify the call is a complete top-level statement (no trailing binary op etc.).
        skip_hspace(bytes, &mut pos);
        if pos < bytes.len() && !matches!(bytes[pos], b'\n' | b'\r' | b';' | b'#') {
            return None;
        }

        match directive {
            "useDynLib" => {
                let mut registered = false;
                let mut fixes_arg: Option<&NsVal<'_>> = None;
                for (name, val) in &args {
                    if *name == Some(".fixes") {
                        if let NsVal::Name(prefix) = val
                            && !prefix.is_empty()
                        {
                            metadata
                                .native_routine_prefixes
                                .insert((*prefix).to_owned());
                        }
                        if fixes_arg.is_none() {
                            fixes_arg = Some(val);
                        }
                    } else if *name == Some(".registration") && matches!(val, NsVal::Bool(true)) {
                        registered = true;
                    }
                }
                metadata.native_registration |= registered;
                if registered && let Some((_, NsVal::Name(library))) = args.first() {
                    let prefix = match fixes_arg {
                        None => Some(String::new()),
                        Some(NsVal::Name(p)) => Some((*p).to_owned()),
                        _ => None,
                    };
                    if let Some(prefix) = prefix {
                        metadata
                            .registered_native_libraries
                            .push(((*library).to_owned(), prefix));
                    }
                }
                for (name, val) in args.iter().skip(1) {
                    if name.is_none()
                        && let NsVal::Name(routine) = val
                    {
                        metadata.native_routines.insert((*routine).to_owned());
                    }
                }
            }
            "importFrom" => {
                if let Some((_, NsVal::Name(package))) = args.first() {
                    for (_, val) in args.iter().skip(1) {
                        if let NsVal::Name(binding) = val {
                            metadata.imported_bindings.insert((*binding).to_owned());
                            metadata
                                .imported_from
                                .insert((*binding).to_owned(), (*package).to_owned());
                        }
                    }
                }
            }
            "import" => {
                let packages: Vec<String> = args
                    .iter()
                    .filter(|(name, _)| name.is_none())
                    .filter_map(|(_, val)| match val {
                        NsVal::Name(pkg) => Some((*pkg).to_owned()),
                        _ => None,
                    })
                    .collect();
                let named: Vec<_> = args.iter().filter(|(name, _)| name.is_some()).collect();
                let excluded = match named.as_slice() {
                    [] => Some(BTreeSet::new()),
                    [(Some("except"), NsVal::Null)] => Some(BTreeSet::new()),
                    [(Some("except"), NsVal::Name(one))] => {
                        Some(BTreeSet::from([(*one).to_owned()]))
                    }
                    [(Some("except"), NsVal::NameList(items))] => {
                        Some(items.iter().map(|s| (*s).to_owned()).collect())
                    }
                    _ => None,
                };
                match excluded {
                    Some(excluded) => {
                        for package in &packages {
                            if unknown_imports.contains(package) {
                                continue;
                            }
                            metadata
                                .whole_imports
                                .entry(package.clone())
                                .and_modify(|existing| {
                                    existing.retain(|name| excluded.contains(name));
                                })
                                .or_insert_with(|| excluded.clone());
                        }
                    }
                    None => {
                        unknown_imports.extend(packages.iter().cloned());
                        for package in &packages {
                            metadata.whole_imports.remove(package);
                        }
                    }
                }
                metadata.imported_packages.extend(packages);
            }
            "export" => {
                for (name, val) in &args {
                    if name.is_some() {
                        metadata.dynamic_exports = true;
                        continue;
                    }
                    match val {
                        NsVal::Name(exported) => {
                            metadata.exports.insert((*exported).to_owned());
                        }
                        _ => {
                            metadata.dynamic_exports = true;
                        }
                    }
                }
            }
            "exportPattern" => {
                metadata.export_patterns = true;
                metadata.dynamic_exports = true;
            }
            "exportClass" | "exportClasses" | "exportClassPattern" | "exportMethods" => {
                metadata.dynamic_exports = true;
            }
            "importClassesFrom" | "importMethodsFrom" => {}
            "S3method" => {
                if let (Some((_, NsVal::Name(generic))), Some((_, NsVal::Name(class)))) =
                    (args.first(), args.get(1))
                {
                    let generic = generic.rsplit_once("::").map_or(*generic, |(_, bare)| bare);
                    metadata
                        .s3_methods
                        .insert((generic.to_owned(), (*class).to_owned()));
                    if let Some((_, NsVal::Name(fun))) = args.get(2) {
                        metadata
                            .s3_method_functions
                            .insert((generic.to_owned(), (*class).to_owned()), (*fun).to_owned());
                    }
                }
            }
            _ => return None,
        }
    }
    Some(metadata)
}

/// Extract the directives relevant to static binding resolution.
pub fn namespace_metadata(file: &SourceFile) -> NamespaceMetadata {
    let mut metadata = NamespaceMetadata::default();
    if !file.parse_errors.is_empty() {
        metadata.dynamic_exports = true;
    }
    let mut unknown_imports: BTreeSet<String> = BTreeSet::new();
    for stmt in &file.stmts {
        let Stmt::Expr(Expr::Call { func, args, .. }) = stmt else {
            metadata.dynamic_exports = true;
            continue;
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            metadata.dynamic_exports = true;
            continue;
        };
        let directive = if name.starts_with('`') {
            match ry_core::parser::decode_r_quoted_name(name) {
                Some(decoded) => decoded,
                None => {
                    metadata.dynamic_exports = true;
                    continue;
                }
            }
        } else {
            name.clone()
        };
        match directive.as_str() {
            "useDynLib" => {
                metadata.native_routine_prefixes.extend(
                    args.iter()
                        .filter(|arg| arg.name.as_deref() == Some(".fixes"))
                        .filter_map(|arg| static_name(&arg.value))
                        .filter(|prefix| !prefix.is_empty()),
                );
                let registered = args.iter().any(|arg| {
                    arg.name.as_deref() == Some(".registration")
                        && matches!(&arg.value, Expr::Logical(true, _))
                });
                metadata.native_registration |= registered;
                if registered
                    && let Some(library) = args.first().and_then(|arg| static_name(&arg.value))
                {
                    let prefix = args
                        .iter()
                        .find(|arg| arg.name.as_deref() == Some(".fixes"));
                    if let Some(prefix) =
                        prefix.map_or(Some(String::new()), |arg| static_name(&arg.value))
                    {
                        metadata.registered_native_libraries.push((library, prefix));
                    }
                }
                metadata.native_routines.extend(
                    args.iter()
                        .skip(1)
                        .filter(|arg| arg.name.is_none())
                        .filter_map(|arg| static_name(&arg.value)),
                );
            }
            "importFrom" => {
                if let Some(package) = args.first().and_then(|arg| static_name(&arg.value)) {
                    for binding in args
                        .iter()
                        .skip(1)
                        .filter_map(|arg| static_name(&arg.value))
                    {
                        metadata.imported_bindings.insert(binding.clone());
                        metadata.imported_from.insert(binding, package.clone());
                    }
                }
            }
            "import" => {
                // `import(pkg, except = ...)` lists package names positionally;
                // named arguments such as `except = foo` are exclusions, not
                // imported packages (#925).
                let packages: Vec<String> = args
                    .iter()
                    .filter(|arg| arg.name.is_none())
                    .filter_map(|arg| static_name(&arg.value))
                    .collect();
                let named: Vec<_> = args.iter().filter(|arg| arg.name.is_some()).collect();
                let excluded = match named.as_slice() {
                    [] => Some(BTreeSet::new()),
                    [arg] if arg.name.as_deref() == Some("except") => {
                        static_except_names(&arg.value)
                    }
                    _ => None,
                };
                match excluded {
                    Some(excluded) => {
                        for package in &packages {
                            if unknown_imports.contains(package) {
                                continue;
                            }
                            metadata
                                .whole_imports
                                .entry(package.clone())
                                .and_modify(|existing| {
                                    existing.retain(|name| excluded.contains(name));
                                })
                                .or_insert_with(|| excluded.clone());
                        }
                    }
                    // An unevaluable `except` may re-import names an earlier
                    // or later known directive excluded, so the package's
                    // effective exclusions are unknown: drop any recorded
                    // entry so consumers fall back conservatively.
                    None => {
                        unknown_imports.extend(packages.iter().cloned());
                        for package in &packages {
                            metadata.whole_imports.remove(package);
                        }
                    }
                }
                metadata.imported_packages.extend(packages);
            }
            "export" => {
                for arg in args {
                    if arg.name.is_some() {
                        metadata.dynamic_exports = true;
                        continue;
                    }
                    let decoded = match &arg.value {
                        Expr::Ident { name, .. } if name.starts_with('`') => {
                            ry_core::parser::decode_r_quoted_name(name)
                        }
                        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.clone()),
                        _ => None,
                    };
                    match decoded {
                        Some(name) => {
                            metadata.exports.insert(name);
                        }
                        None => metadata.dynamic_exports = true,
                    }
                }
            }
            "exportPattern" => {
                metadata.export_patterns = true;
                metadata.dynamic_exports = true;
            }
            "exportClass" | "exportClasses" | "exportClassPattern" | "exportMethods" => {
                metadata.dynamic_exports = true;
            }
            "importClassesFrom" | "importMethodsFrom" => {}
            "S3method" => {
                let generic = args.first().and_then(|arg| static_name(&arg.value));
                if let (Some(generic), Some(class)) = (
                    &generic,
                    args.get(1).and_then(|arg| static_name(&arg.value)),
                ) {
                    // `S3method(pkg::generic, class)` registers a method
                    // for the bare generic that calls dispatch through.
                    let generic = generic
                        .rsplit_once("::")
                        .map_or(generic.as_str(), |(_, bare)| bare);
                    metadata
                        .s3_methods
                        .insert((generic.to_string(), class.clone()));
                    if let Some(fun) = args.get(2).and_then(|arg| static_name(&arg.value)) {
                        metadata
                            .s3_method_functions
                            .insert((generic.to_string(), class), fun);
                    }
                }
            }
            _ => {
                metadata.dynamic_exports = true;
            }
        }
    }
    metadata
}

/// `package` followed by the packages attaching it also attaches: a
/// meta-package's declared `attaches`, read from a user stub when one
/// replaces the embedded stub.
pub fn attaching<'a>(
    package: &'a str,
    user_stubs: &'a BTreeMap<String, Typeshed>,
) -> impl Iterator<Item = &'a str> {
    let attaches = if user_stubs.contains_key(package) || ry_typeshed::package_has_attaches(package)
    {
        ry_typeshed::package_stub(user_stubs, package)
            .map_or(&[][..], |stub| stub.attaches.as_slice())
    } else {
        &[][..]
    };
    std::iter::once(package).chain(attaches.iter().map(String::as_str))
}

/// `packages` together with everything they attach (see [`attaching`]).
pub fn with_attached(
    packages: HashSet<String>,
    user_stubs: &BTreeMap<String, Typeshed>,
) -> HashSet<String> {
    packages
        .iter()
        .flat_map(|package| attaching(package, user_stubs))
        .map(str::to_owned)
        .collect()
}

/// Exact R 4.x formal parameter list of `base::library()`.
pub const LIBRARY_FORMALS: &[&str] = &[
    "package",
    "help",
    "pos",
    "lib.loc",
    "character.only",
    "logical.return",
    "warn.conflicts",
    "quietly",
    "verbose",
    "mask.ok",
    "exclude",
    "include.only",
    "attach.required",
];

/// Exact R 4.x formal parameter list of `base::require()`.
pub const REQUIRE_FORMALS: &[&str] = &[
    "package",
    "lib.loc",
    "quietly",
    "warn.conflicts",
    "character.only",
    "mask.ok",
    "exclude",
    "include.only",
    "attach.required",
];

/// Which base package-attachment function a call targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachCallKind {
    Library,
    Require,
}

impl AttachCallKind {
    pub fn from_call_name(name: &str) -> Option<Self> {
        match name {
            "library" | "base::library" => Some(Self::Library),
            "require" | "base::require" => Some(Self::Require),
            _ => None,
        }
    }

    pub fn formals(self) -> &'static [&'static str] {
        match self {
            Self::Library => LIBRARY_FORMALS,
            Self::Require => REQUIRE_FORMALS,
        }
    }
}

/// Static knowledge of a logical control argument (`logical.return`,
/// `character.only`, `attach.required`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriBool {
    False,
    True,
    Unknown,
}

/// Which exports of an attached package are placed onto R's search path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentSelection {
    /// All exports are definitely attached (`library(pkg)` or `exclude = NULL`).
    All,
    /// Exactly these exports are definitely attached (and nothing else).
    IncludeOnly(BTreeSet<String>),
    /// All exports except these are definitely attached.
    Exclude(BTreeSet<String>),
    /// Only names in this set may be attached, but none are guaranteed ahead of
    /// `base` (e.g. control-flow join of distinct `include.only` sets).
    MayIncludeOnly(BTreeSet<String>),
    /// Any export may be attached (no false RY010 on package exports), while no
    /// specific export is guaranteed ahead of `base` (dynamic `include.only` /
    /// `exclude` / `attach.required` or join with `All`).
    Dynamic,
}

impl AttachmentSelection {
    /// Whether this attachment may supply `name` onto the search path.
    pub fn may_attach(&self, name: &str) -> bool {
        match self {
            Self::All | Self::Dynamic => true,
            Self::IncludeOnly(names) | Self::MayIncludeOnly(names) => names.contains(name),
            Self::Exclude(excluded) => !excluded.contains(name),
        }
    }

    /// Whether this attachment definitely supplies `name` ahead of `base`.
    pub fn must_attach(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::IncludeOnly(names) => names.contains(name),
            Self::Exclude(excluded) => !excluded.contains(name),
            Self::MayIncludeOnly(_) | Self::Dynamic => false,
        }
    }

    /// Closed set of names when this attachment cannot introduce any export
    /// outside that finite set (including for partial or unknown packages).
    pub fn is_closed_include_only(&self) -> Option<&BTreeSet<String>> {
        match self {
            Self::IncludeOnly(names) | Self::MayIncludeOnly(names) => Some(names),
            Self::All | Self::Exclude(_) | Self::Dynamic => None,
        }
    }

    /// Conservative least upper bound of two alternative attachment paths.
    pub fn join(&self, other: &Self) -> Self {
        if self == other {
            return self.clone();
        }
        match (self, other) {
            (
                Self::IncludeOnly(a) | Self::MayIncludeOnly(a),
                Self::IncludeOnly(b) | Self::MayIncludeOnly(b),
            ) => Self::MayIncludeOnly(a.union(b).cloned().collect()),
            _ => Self::Dynamic,
        }
    }
}

/// Statically matched `base::library()` / `base::require()` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachCall<'a> {
    pub kind: AttachCallKind,
    /// Whether arguments matched formals 1-to-1 with no forwarded `...`.
    pub valid_match: bool,
    /// Whether `...` is forwarded in the call arguments.
    pub has_dots: bool,
    /// Whether both `include.only` and `exclude` were supplied (errors in R
    /// before attaching anything).
    pub conflicting_filters: bool,
    /// Argument index bound to `package` (excluding `Expr::Missing`), if valid.
    pub package_arg: Option<usize>,
    /// Argument index bound to `help` (excluding `Expr::Missing`), `library` only.
    pub help_arg: Option<usize>,
    /// Statically known package name, when attachment is valid and non-conflicting.
    pub package: Option<&'a str>,
    /// Resolved `character.only` control flag.
    pub character_only: TriBool,
    /// Resolved `logical.return` control flag (`True` for `require`).
    pub logical_return: TriBool,
    /// Resolved `attach.required` control flag (defaults to `missing(include.only)`).
    pub attach_required: TriBool,
    /// Export selection applied to the primary package.
    pub selection: AttachmentSelection,
}

impl<'a> AttachCall<'a> {
    /// Packages and export selections this call attaches, including transitive
    /// `attaches` dependencies when `attach.required` permits.
    pub fn attached_entries<'b>(
        &'b self,
        user_stubs: &'b BTreeMap<String, Typeshed>,
    ) -> Vec<(&'b str, AttachmentSelection)> {
        if !self.valid_match || self.conflicting_filters {
            return Vec::new();
        }
        let Some(pkg) = self.package else {
            return Vec::new();
        };
        let mut entries = vec![(pkg, self.selection.clone())];
        let attaches = ry_typeshed::package_stub(user_stubs, pkg)
            .map_or(&[][..], |stub| stub.attaches.as_slice());
        match self.attach_required {
            TriBool::True => {
                for dep in attaches {
                    entries.push((dep.as_str(), AttachmentSelection::All));
                }
            }
            TriBool::False => {}
            TriBool::Unknown => {
                for dep in attaches {
                    entries.push((dep.as_str(), AttachmentSelection::Dynamic));
                }
            }
        }
        entries
    }
}

/// Statically extract a character vector from an evaluated `include.only` or
/// `exclude` argument expression. Returns `Some(names)` for string literals,
/// `NULL`, `character()`, `character(0)` / `character(0L)`, and unshadowed
/// `c(...)` / `base::c(...)` combinations with no named arguments. Unlike
/// NAMESPACE `import(..., except = ...)`, bare identifiers are variable reads
/// and return `None`.
fn static_string_vector(
    expr: &Expr,
    is_unshadowed: &impl Fn(&str) -> bool,
) -> Option<BTreeSet<String>> {
    match expr {
        Expr::String(name, _) => Some(BTreeSet::from([name.clone()])),
        Expr::Null(_) => Some(BTreeSet::new()),
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return None;
            };
            let is_c = match name.as_str() {
                "c" => is_unshadowed("c"),
                "base::c" => is_unshadowed("::"),
                _ => false,
            };
            if is_c {
                let mut names = BTreeSet::new();
                for arg in args {
                    if arg.name.is_some() {
                        return None;
                    }
                    names.extend(static_string_vector(&arg.value, is_unshadowed)?);
                }
                return Some(names);
            }
            let is_character = match name.as_str() {
                "character" => is_unshadowed("character"),
                "base::character" => is_unshadowed("::"),
                _ => false,
            };
            if is_character {
                return match args.as_slice() {
                    [] => Some(BTreeSet::new()),
                    [arg]
                        if (arg.name.is_none() || arg.name.as_deref() == Some("length"))
                            && matches!(arg.value, Expr::Integer(0, _) | Expr::Double(0.0, _)) =>
                    {
                        Some(BTreeSet::new())
                    }
                    _ => None,
                };
            }
            None
        }
        _ => None,
    }
}

fn tri_bool_from_arg(arg: Option<&ry_core::ast::Arg>, default: TriBool) -> TriBool {
    match arg {
        None => default,
        Some(arg) => match arg.value {
            Expr::Logical(true, _) => TriBool::True,
            Expr::Logical(false, _) => TriBool::False,
            _ => TriBool::Unknown,
        },
    }
}

/// Match a `library()` / `require()` call against its exact R formals.
pub fn parse_attach_call<'a>(
    call_name: &str,
    args: &'a [ry_core::ast::Arg],
    is_unshadowed: impl Fn(&str) -> bool,
) -> Option<AttachCall<'a>> {
    let kind = AttachCallKind::from_call_name(call_name)?;
    let has_dots = args
        .iter()
        .any(|arg| matches!(&arg.value, Expr::Ident { name, .. } if name == "..."));
    if has_dots {
        return Some(AttachCall {
            kind,
            valid_match: false,
            has_dots: true,
            conflicting_filters: false,
            package_arg: None,
            help_arg: None,
            package: None,
            character_only: TriBool::Unknown,
            logical_return: match kind {
                AttachCallKind::Require => TriBool::True,
                AttachCallKind::Library => TriBool::Unknown,
            },
            attach_required: TriBool::Unknown,
            selection: AttachmentSelection::Dynamic,
        });
    }
    let formals = kind.formals();
    let matched = ry_core::args::match_arguments(formals, args);
    if !matched.is_one_to_one() {
        return Some(AttachCall {
            kind,
            valid_match: false,
            has_dots: false,
            conflicting_filters: false,
            package_arg: None,
            help_arg: None,
            package: None,
            character_only: TriBool::Unknown,
            logical_return: match kind {
                AttachCallKind::Require => TriBool::True,
                AttachCallKind::Library => TriBool::Unknown,
            },
            attach_required: TriBool::Unknown,
            selection: AttachmentSelection::Dynamic,
        });
    }
    let bound = |formal: &str| -> Option<usize> {
        let formal_index = formals.iter().position(|candidate| *candidate == formal)?;
        let arg_index = matched.arg_for_param(formal_index)?;
        (!matches!(args[arg_index].value, Expr::Missing(_))).then_some(arg_index)
    };
    let package_arg = bound("package");
    let help_arg = bound("help");
    let character_only = tri_bool_from_arg(
        bound("character.only").map(|idx| &args[idx]),
        TriBool::False,
    );
    let logical_return = match kind {
        AttachCallKind::Require => TriBool::True,
        AttachCallKind::Library => tri_bool_from_arg(
            bound("logical.return").map(|idx| &args[idx]),
            TriBool::False,
        ),
    };
    let include_only_arg = bound("include.only");
    let exclude_arg = bound("exclude");
    let conflicting_filters = include_only_arg.is_some() && exclude_arg.is_some();
    let attach_required_default = if include_only_arg.is_some() {
        TriBool::False
    } else {
        TriBool::True
    };
    let attach_required = tri_bool_from_arg(
        bound("attach.required").map(|idx| &args[idx]),
        attach_required_default,
    );
    let selection = if conflicting_filters {
        AttachmentSelection::IncludeOnly(BTreeSet::new())
    } else {
        match (include_only_arg, exclude_arg) {
            (None, None) => AttachmentSelection::All,
            (Some(idx), None) => static_string_vector(&args[idx].value, &is_unshadowed).map_or(
                AttachmentSelection::Dynamic,
                AttachmentSelection::IncludeOnly,
            ),
            (None, Some(idx)) => match static_string_vector(&args[idx].value, &is_unshadowed) {
                Some(names) if names.is_empty() => AttachmentSelection::All,
                Some(names) => AttachmentSelection::Exclude(names),
                None => AttachmentSelection::Dynamic,
            },
            (Some(_), Some(_)) => unreachable!("checked conflicting_filters above"),
        }
    };
    let package = if conflicting_filters {
        None
    } else {
        package_arg.and_then(|idx| match &args[idx].value {
            Expr::String(name, _) if !name.is_empty() => Some(name.as_str()),
            Expr::Ident { name, .. } if character_only == TriBool::False => {
                let name = unquote_ident(name);
                (!name.is_empty()).then_some(name)
            }
            _ => None,
        })
    };
    Some(AttachCall {
        kind,
        valid_match: true,
        has_dots: false,
        conflicting_filters,
        package_arg,
        help_arg,
        package,
        character_only,
        logical_return,
        attach_required,
        selection,
    })
}

fn call_head_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.as_str()),
        _ => None,
    }
}

/// Whether any statement in `stmts` calls `detach()`. When true, repeat
/// `library()` calls cannot be pruned by first-attach-wins.
pub fn stmts_contain_detach(stmts: &[Stmt]) -> bool {
    let mut found = false;
    let _ = walk_stmts(stmts, Walk::ALL, |node: AstNode<'_>, _: usize| {
        if let AstNode::Expr(Expr::Call { func, .. }) = node
            && call_head_name(func)
                .is_some_and(|name| matches!(name, "detach" | "base::detach" | "base:::detach"))
        {
            found = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(Descend::Into)
    });
    found
}

/// Per-file packages attached by `library()` / `require()` calls, with their
/// effective [`AttachmentSelection`]s.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileAttachedPackages {
    /// Every package attached anywhere in the file, mapped to its effective
    /// export selection.
    pub selections: BTreeMap<String, AttachmentSelection>,
    /// Packages unconditionally attached at top level, mapped to their
    /// effective export selection.
    pub top_level: BTreeMap<String, AttachmentSelection>,
}

/// Harvest all `library()` / `require()` attachments in `stmts`, respecting
/// `include.only`, `exclude`, `attach.required`, argument-matching validity,
/// and R's first-unconditional-attach-wins rule when no `detach()` is present.
pub fn stmts_attached_packages(
    stmts: &[Stmt],
    user_stubs: &BTreeMap<String, Typeshed>,
    pre_attached: &BTreeSet<String>,
) -> FileAttachedPackages {
    let has_detach = stmts_contain_detach(stmts);
    let mut result = FileAttachedPackages::default();
    let mut locked: BTreeSet<String> = if has_detach {
        BTreeSet::new()
    } else {
        pre_attached.clone()
    };
    let mut seen_conditional = BTreeSet::new();

    fn record_nested_expr(
        expr: &Expr,
        user_stubs: &BTreeMap<String, Typeshed>,
        has_detach: bool,
        locked: &BTreeSet<String>,
        seen_conditional: &mut BTreeSet<String>,
        selections: &mut BTreeMap<String, AttachmentSelection>,
    ) {
        let _ = ry_core::walk::walk_expr(expr, Walk::ALL, |node: AstNode<'_>, _: usize| {
            if let AstNode::Expr(Expr::Call { func, args, .. }) = node
                && let Some(name) = call_head_name(func)
                && let Some(call) = parse_attach_call(name, args, |_| true)
            {
                for (package, selection) in call.attached_entries(user_stubs) {
                    if !has_detach && locked.contains(package) {
                        continue;
                    }
                    seen_conditional.insert(package.to_string());
                    selections
                        .entry(package.to_string())
                        .and_modify(|existing| *existing = existing.join(&selection))
                        .or_insert(selection);
                }
            }
            ControlFlow::<(), Descend>::Continue(Descend::Into)
        });
    }

    fn walk_unconditional_expr(
        expr: &Expr,
        user_stubs: &BTreeMap<String, Typeshed>,
        has_detach: bool,
        locked: &mut BTreeSet<String>,
        seen_conditional: &mut BTreeSet<String>,
        result: &mut FileAttachedPackages,
    ) {
        match expr {
            Expr::Block { body, .. } => walk_unconditional_stmts(
                body,
                user_stubs,
                has_detach,
                locked,
                seen_conditional,
                result,
            ),
            Expr::Call { func, args, .. } => {
                let Some(name) = call_head_name(func) else {
                    record_nested_expr(
                        expr,
                        user_stubs,
                        has_detach,
                        locked,
                        seen_conditional,
                        &mut result.selections,
                    );
                    return;
                };
                if let Some(call) = parse_attach_call(name, args, |_| true) {
                    for arg in args {
                        record_nested_expr(
                            &arg.value,
                            user_stubs,
                            has_detach,
                            locked,
                            seen_conditional,
                            &mut result.selections,
                        );
                    }
                    for (package, selection) in call.attached_entries(user_stubs) {
                        if !has_detach && locked.contains(package) {
                            continue;
                        }
                        result
                            .top_level
                            .entry(package.to_string())
                            .and_modify(|existing| *existing = existing.join(&selection))
                            .or_insert_with(|| selection.clone());
                        result
                            .selections
                            .entry(package.to_string())
                            .and_modify(|existing| *existing = existing.join(&selection))
                            .or_insert(selection);
                        if !has_detach && !seen_conditional.contains(package) {
                            locked.insert(package.to_string());
                        }
                    }
                } else if is_unconditional_attach_wrapper(name) {
                    for arg in args {
                        walk_unconditional_expr(
                            &arg.value,
                            user_stubs,
                            has_detach,
                            locked,
                            seen_conditional,
                            result,
                        );
                    }
                } else {
                    record_nested_expr(
                        expr,
                        user_stubs,
                        has_detach,
                        locked,
                        seen_conditional,
                        &mut result.selections,
                    );
                }
            }
            _ => record_nested_expr(
                expr,
                user_stubs,
                has_detach,
                locked,
                seen_conditional,
                &mut result.selections,
            ),
        }
    }

    fn walk_unconditional_stmts(
        stmts: &[Stmt],
        user_stubs: &BTreeMap<String, Typeshed>,
        has_detach: bool,
        locked: &mut BTreeSet<String>,
        seen_conditional: &mut BTreeSet<String>,
        result: &mut FileAttachedPackages,
    ) {
        for stmt in stmts {
            match stmt {
                Stmt::Expr(expr) | Stmt::Assign { value: expr, .. } => {
                    walk_unconditional_expr(
                        expr,
                        user_stubs,
                        has_detach,
                        locked,
                        seen_conditional,
                        result,
                    );
                }
                _ => {
                    let _ = walk_stmts(
                        std::slice::from_ref(stmt),
                        Walk::ALL,
                        |node: AstNode<'_>, _: usize| {
                            if let AstNode::Expr(Expr::Call { func, args, .. }) = node
                                && let Some(name) = call_head_name(func)
                                && let Some(call) = parse_attach_call(name, args, |_| true)
                            {
                                for (package, selection) in call.attached_entries(user_stubs) {
                                    if !has_detach && locked.contains(package) {
                                        continue;
                                    }
                                    seen_conditional.insert(package.to_string());
                                    result
                                        .selections
                                        .entry(package.to_string())
                                        .and_modify(|existing| {
                                            *existing = existing.join(&selection)
                                        })
                                        .or_insert(selection);
                                }
                            }
                            ControlFlow::<(), Descend>::Continue(Descend::Into)
                        },
                    );
                }
            }
        }
    }

    walk_unconditional_stmts(
        stmts,
        user_stubs,
        has_detach,
        &mut locked,
        &mut seen_conditional,
        &mut result,
    );
    result
}

/// Convenience wrapper over [`stmts_attached_packages`] for a full [`SourceFile`].
pub fn file_attached_packages(
    file: &SourceFile,
    user_stubs: &BTreeMap<String, Typeshed>,
    pre_attached: &BTreeSet<String>,
) -> FileAttachedPackages {
    stmts_attached_packages(&file.stmts, user_stubs, pre_attached)
}

/// Find packages attached by `library()` or `require()` calls.
///
/// `requireNamespace()` is deliberately excluded: it makes `pkg::name`
/// available but does not place `name` on R's search path. Walks every
/// subtree including function bodies: an attachment counts wherever the
/// call appears.
pub fn attached_packages(file: &SourceFile) -> HashSet<String> {
    let mut packages = HashSet::new();
    let _ = walk_stmts(&file.stmts, Walk::ALL, |node: AstNode<'_>, _: usize| {
        if let AstNode::Expr(Expr::Call { func, args, .. }) = node
            && let Some(name) = call_head_name(func)
            && let Some(call) = parse_attach_call(name, args, |_| true)
            && let Some(package) = call.package
        {
            packages.insert(package.to_string());
        }
        ControlFlow::<(), Descend>::Continue(Descend::Into)
    });
    packages
}

/// Transparent base wrappers that unconditionally evaluate their expression
/// argument (commonly used around `library()` in testthat helper files).
fn is_unconditional_attach_wrapper(name: &str) -> bool {
    matches!(
        name,
        "suppressPackageStartupMessages"
            | "base::suppressPackageStartupMessages"
            | "suppressMessages"
            | "base::suppressMessages"
            | "suppressWarnings"
            | "base::suppressWarnings"
            | "invisible"
            | "base::invisible"
    )
}

fn static_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Ident { name, .. } | Expr::String(name, _) => Some(name.clone()),
        _ => None,
    }
}

fn unquote_ident(name: &str) -> &str {
    name.strip_prefix('`')
        .and_then(|inner| inner.strip_suffix('`'))
        .unwrap_or(name)
}

/// Statically extract the excluded binding names from an `import(..., except = ...)`
/// argument. Returns `Some(empty)` for provably empty exclusions (`NULL`,
/// `character(0)`, `character()`, `c()`), and `None` when the expression
/// cannot be evaluated statically.
fn static_except_names(expr: &Expr) -> Option<BTreeSet<String>> {
    match expr {
        Expr::Ident { name, .. } => Some(BTreeSet::from([unquote_ident(name).to_string()])),
        Expr::String(name, _) => Some(BTreeSet::from([name.clone()])),
        Expr::Null(_) => Some(BTreeSet::new()),
        Expr::Call { func, args, .. } => {
            let Expr::Ident { name, .. } = func.as_ref() else {
                return None;
            };
            match name.as_str() {
                "c" | "base::c" => {
                    let mut names = BTreeSet::new();
                    for arg in args {
                        if arg.name.is_some() {
                            return None;
                        }
                        names.extend(static_except_names(&arg.value)?);
                    }
                    Some(names)
                }
                "character" | "base::character" => match args.as_slice() {
                    [] => Some(BTreeSet::new()),
                    [arg]
                        if (arg.name.is_none() || arg.name.as_deref() == Some("length"))
                            && matches!(arg.value, Expr::Integer(0, _) | Expr::Double(0.0, _)) =>
                    {
                        Some(BTreeSet::new())
                    }
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_exact(src: &str, expected: &[&str]) {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser.parse("attach_test.R", src).unwrap();
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(attached_packages(&file), expected, "attached from `{src}`");
    }

    /// An attachment counts wherever the call appears: the walker uses
    /// `Walk::ALL`, so `library()`/`require()` calls nested inside
    /// function bodies (an `.onLoad` hook, a helper defined for tests)
    /// attach their package just like top-level ones.
    #[test]
    fn attaches_calls_at_top_level_and_inside_function_bodies() {
        assert_exact(
            "library(dplyr)
run <- function() {
  require(\"stringr\")
  if (verbose) library(rlang)
}
",
            &["dplyr", "stringr", "rlang"],
        );
    }

    /// `requireNamespace()`/`loadNamespace()` make `pkg::name` available
    /// without placing exports on the search path, and a package name
    /// computed at runtime is not statically knowable. None of these
    /// attach anything.
    #[test]
    fn does_not_attach_namespace_helpers_or_dynamic_arguments() {
        assert_exact(
            "requireNamespace(\"rlang\")
loadNamespace(\"tibble\")
library(get_option(\"pkg\"))
my_library(dplyr)
",
            &[],
        );
    }

    #[test]
    fn import_from_preserves_binding_provenance_without_attaching_package() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse("NAMESPACE", "importFrom(dplyr, select, mutate)")
            .unwrap();
        let metadata = namespace_metadata(&file);

        assert!(metadata.imported_packages.is_empty());
        assert_eq!(
            metadata.imported_from.get("select").map(String::as_str),
            Some("dplyr")
        );
        assert_eq!(
            metadata.imported_from.get("mutate").map(String::as_str),
            Some("dplyr")
        );
    }

    #[test]
    fn use_dyn_lib_records_registration_and_explicit_routines() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse(
                "NAMESPACE",
                "useDynLib(pkg, foo, bar, .registration = TRUE, .fixes = \"pkg_\")\n",
            )
            .unwrap();
        let metadata = namespace_metadata(&file);
        assert!(metadata.native_registration);
        assert_eq!(
            metadata.native_routines,
            HashSet::from(["foo".to_string(), "bar".to_string()])
        );
        assert_eq!(
            metadata.native_routine_prefixes,
            HashSet::from(["pkg_".to_string()])
        );
    }

    #[test]
    fn qualified_s3_registrations_key_the_bare_generic() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse(
                "NAMESPACE",
                "S3method(tidyr::expand, tbl_lazy)\nS3method(print, tbl_lazy)\n",
            )
            .unwrap();
        assert_eq!(
            namespace_metadata(&file).s3_methods,
            HashSet::from([
                ("expand".to_string(), "tbl_lazy".to_string()),
                ("print".to_string(), "tbl_lazy".to_string()),
            ])
        );
    }

    #[test]
    fn registered_libraries_keep_their_own_prefixes() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser.parse("NAMESPACE", "useDynLib(example, .registration = TRUE)\nuseDynLib(other, .registration = TRUE, .fixes = 'C_')").unwrap();
        assert_eq!(
            namespace_metadata(&file).registered_native_libraries,
            vec![("example".into(), "".into()), ("other".into(), "C_".into())]
        );
    }

    #[test]
    fn use_dyn_lib_records_nonempty_fixes_prefixes() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse(
                "NAMESPACE",
                "useDynLib(pkg, .fixes = \"pkg_\")\nuseDynLib(other)\nuseDynLib(empty, .fixes = \"\")",
            )
            .unwrap();

        assert_eq!(
            namespace_metadata(&file).native_routine_prefixes,
            HashSet::from(["pkg_".to_string()])
        );
    }

    #[test]
    fn import_records_per_name_except_exclusions_and_empty_excepts() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse(
                "NAMESPACE",
                concat!(
                    "import(dplyr, except = filter)\n",
                    "import(rlang, except = c(`abort`, \"warn\"))\n",
                    "import(lubridate, except = NULL)\n",
                    "import(stats, except = character(0))\n",
                    "import(utils, except = c())\n",
                    "import(dynamic_pkg, except = get_excluded())\n",
                ),
            )
            .unwrap();
        let metadata = namespace_metadata(&file);
        assert_eq!(
            metadata.imported_packages,
            HashSet::from([
                "dplyr".to_string(),
                "rlang".to_string(),
                "lubridate".to_string(),
                "stats".to_string(),
                "utils".to_string(),
                "dynamic_pkg".to_string(),
            ])
        );
        assert_eq!(
            metadata.whole_imports,
            BTreeMap::from([
                ("dplyr".to_string(), BTreeSet::from(["filter".to_string()])),
                (
                    "rlang".to_string(),
                    BTreeSet::from(["abort".to_string(), "warn".to_string()])
                ),
                ("lubridate".to_string(), BTreeSet::new()),
                ("stats".to_string(), BTreeSet::new()),
                ("utils".to_string(), BTreeSet::new()),
            ])
        );

        let file = parser
            .parse("NAMESPACE", "import(dplyr, \"rlang\")\n")
            .unwrap();
        assert_eq!(
            namespace_metadata(&file).whole_imports,
            BTreeMap::from([
                ("dplyr".to_string(), BTreeSet::new()),
                ("rlang".to_string(), BTreeSet::new()),
            ])
        );

        // Multiple imports of the same package intersect their exclusions.
        let file = parser
            .parse(
                "NAMESPACE",
                "import(lubridate, except = c(ymd, date))\nimport(lubridate, except = ymd)\n",
            )
            .unwrap();
        assert_eq!(
            namespace_metadata(&file).whole_imports,
            BTreeMap::from([("lubridate".to_string(), BTreeSet::from(["ymd".to_string()]))])
        );

        // An unevaluable `except` directive for a package inhibits `whole_imports`
        // regardless of whether it appears before or after a static one.
        let file = parser
            .parse(
                "NAMESPACE",
                "import(lubridate, except = ymd)\nimport(lubridate, except = get_excluded())\nimport(dplyr, except = get_excluded())\nimport(dplyr, except = filter)\n",
            )
            .unwrap();
        let metadata = namespace_metadata(&file);
        assert!(metadata.whole_imports.is_empty());
        assert_eq!(
            metadata.imported_packages,
            HashSet::from(["lubridate".to_string(), "dplyr".to_string()])
        );
    }

    #[test]
    fn three_arg_s3_method_preserves_custom_function_name() {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser
            .parse(
                "NAMESPACE",
                "S3method(print, coverage, print_coverage)\nS3method(base::length, widget, widget_len)\nS3method(format, widget)\n",
            )
            .unwrap();
        let metadata = namespace_metadata(&file);
        assert_eq!(
            metadata.s3_methods,
            HashSet::from([
                ("print".to_string(), "coverage".to_string()),
                ("length".to_string(), "widget".to_string()),
                ("format".to_string(), "widget".to_string()),
            ])
        );
        assert_eq!(
            metadata.s3_method_functions,
            HashMap::from([
                (
                    ("print".to_string(), "coverage".to_string()),
                    "print_coverage".to_string()
                ),
                (
                    ("length".to_string(), "widget".to_string()),
                    "widget_len".to_string()
                ),
            ])
        );
    }

    #[test]
    fn attached_packages_respects_character_only_base_qualifier_and_named_package() {
        assert_exact(
            "library(pkg, character.only = TRUE)
require(other, character.only = flag)
library(dynpkg, char = TRUE)
library(\"dplyr\", character.only = TRUE)
library(rlang, character.only = FALSE)
base::library(tibble)
base::require(\"stringr\")
library(package = purrr)
library(pack = vctrs)
library(quietly = TRUE, tidyr)
",
            &[
                "dplyr", "rlang", "tibble", "stringr", "purrr", "vctrs", "tidyr",
            ],
        );
    }

    #[test]
    fn parse_attach_call_distinguishes_library_vs_require_partial_matching_and_filters() {
        let mut parser = ry_core::RParser::new().unwrap();
        let mut parse_call = |src: &str| {
            let file = parser.parse("t.R", src).unwrap();
            let Stmt::Expr(Expr::Call { func, args, .. }) = &file.stmts[0] else {
                panic!("expected call: {src}");
            };
            let name = call_head_name(func).unwrap().to_string();
            (name, args.clone())
        };

        // `p` is ambiguous in `library` (`package` vs `pos`), unambiguous in `require`.
        let (name, args) = parse_call("library(p = \"stats\")");
        let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
        assert!(!parsed.valid_match);
        assert_eq!(parsed.package, None);

        let (name, args) = parse_call("require(p = \"stats\")");
        let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
        assert!(parsed.valid_match);
        assert_eq!(parsed.package, Some("stats"));

        // Simultaneous `include.only` and `exclude` (even `exclude = NULL`) errors in R.
        let (name, args) = parse_call("library(MASS, include.only = \"ginv\", exclude = NULL)");
        let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
        assert!(parsed.valid_match);
        assert!(parsed.conflicting_filters);
        assert_eq!(parsed.package, None);
        assert!(parsed.attached_entries(&BTreeMap::new()).is_empty());

        // Missing `include.only = ` is omitted, so `exclude` still applies.
        let (name, args) = parse_call("library(MASS, include.only = , exclude = \"mvrnorm\")");
        let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
        assert!(!parsed.conflicting_filters);
        assert_eq!(parsed.package, Some("MASS"));
        assert_eq!(
            parsed.selection,
            AttachmentSelection::Exclude(BTreeSet::from(["mvrnorm".to_string()]))
        );
        assert_eq!(parsed.attach_required, TriBool::True);

        // `include.only` defaults `attach.required` to FALSE; empty vectors are closed empty sets.
        for src in [
            "library(MASS, include.only = character())",
            "library(MASS, include.only = character(0))",
            "library(MASS, include.only = character(0L))",
            "library(MASS, include.only = base::character(0L))",
            "library(MASS, include.only = NULL)",
            "library(MASS, include.only = c())",
        ] {
            let (name, args) = parse_call(src);
            let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
            assert_eq!(
                parsed.selection,
                AttachmentSelection::IncludeOnly(BTreeSet::new()),
                "{src}"
            );
            assert_eq!(parsed.attach_required, TriBool::False, "{src}");
        }

        // `exclude = NULL` / `character(0)` attaches all exports.
        for src in [
            "library(MASS, exclude = NULL)",
            "library(MASS, exclude = character(0))",
        ] {
            let (name, args) = parse_call(src);
            let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
            assert_eq!(parsed.selection, AttachmentSelection::All, "{src}");
        }

        // Named arg inside `c()` or shadowed `c` degrades to `Dynamic`.
        let (name, args) = parse_call("library(MASS, include.only = c(a = \"ginv\"))");
        let parsed = parse_attach_call(&name, &args, |_| true).unwrap();
        assert_eq!(parsed.selection, AttachmentSelection::Dynamic);

        let (name, args) = parse_call("library(MASS, include.only = c(\"ginv\"))");
        let parsed = parse_attach_call(&name, &args, |h| h != "c").unwrap();
        assert_eq!(parsed.selection, AttachmentSelection::Dynamic);
    }

    #[test]
    fn file_attached_packages_models_first_attach_wins_conditionals_and_detach() {
        let mut parser = ry_core::RParser::new().unwrap();
        let stubs = BTreeMap::new();
        let empty_pre = BTreeSet::new();

        // Sequential repeat `library(MASS)` after `library(MASS, include.only = "ginv")`
        // is a no-op in R.
        let file = parser
            .parse(
                "seq.R",
                "library(MASS, include.only = \"ginv\")\nlibrary(MASS)\n",
            )
            .unwrap();
        let attached = file_attached_packages(&file, &stubs, &empty_pre);
        assert_eq!(
            attached.selections.get("MASS"),
            Some(&AttachmentSelection::IncludeOnly(BTreeSet::from([
                "ginv".to_string()
            ])))
        );

        // Conditional first attach does not lock out a subsequent unconditional attach.
        let file = parser
            .parse(
                "cond.R",
                "if (cond) library(MASS, include.only = \"ginv\")\nlibrary(MASS)\n",
            )
            .unwrap();
        let attached = file_attached_packages(&file, &stubs, &empty_pre);
        assert_eq!(
            attached.selections.get("MASS"),
            Some(&AttachmentSelection::Dynamic)
        );

        // `detach()` allows a subsequent `library(MASS)` to re-attach.
        let file = parser
            .parse(
                "detach.R",
                "library(MASS, include.only = \"ginv\")\ndetach(\"package:MASS\")\nlibrary(MASS)\n",
            )
            .unwrap();
        let attached = file_attached_packages(&file, &stubs, &empty_pre);
        assert_eq!(
            attached.selections.get("MASS"),
            Some(&AttachmentSelection::Dynamic)
        );
    }

    #[test]
    fn parse_namespace_fast_matches_full_parser() {
        let mut parser = ry_core::RParser::new().unwrap();
        let cases = [
            "# Generated by roxygen2\nexport(foo)\nexport (baz)\nexport(\"%>%\")\nexport('bar<-')\nimport(rlang)\nimport(vctrs, except = c(\"vec_cast\", vec_ptype))\nimport(stats, except = NULL)\nimportFrom(rlang, abort, \"is_null\")\nS3method(print, my_cls)\nS3method(base::as.list, my_cls, my_as_list)\nuseDynLib(mypkg, .registration = TRUE, .fixes = \"C_\")\nuseDynLib(mypkg, my_c_fn)\nexportPattern(\"^[[:alpha:]]+\")\nexportClasses(Foo)\nimportClassesFrom(methods, ANY)\nimportMethodsFrom(methods, show)\n",
            "export(a); export(b)\n# trailing comment\nimport(foo, except = bar)\nimport(foo)\n",
            include_str!("../../ry-checker/testdata/vendor/purrr/NAMESPACE"),
        ];
        for (i, src) in cases.iter().enumerate() {
            let fast =
                parse_namespace_fast(src).unwrap_or_else(|| panic!("case {i} must hit fast path"));
            let file = parser.parse("NAMESPACE", src).unwrap();
            let full = namespace_metadata(&file);
            assert_eq!(fast, full, "mismatch on case {i}");
        }
        // Complex constructs fall back cleanly to None.
        for fallback in [
            "if (TRUE) export(a)\n",
            "export(`foo`)\n",
            "export(\"a\\nb\")\n",
            "export(a) + 1\n",
            "export(a,)\n",
            "import(dplyr, except = c(filter,))\n",
            "import(dplyr, except = c(filter,,select))\n",
            "export\n(foo)\n",
            "export # comment\n(foo)\n",
            "\u{feff}export(a)\n",
            "unknownDirective(a)\n",
        ] {
            assert!(
                parse_namespace_fast(fallback).is_none(),
                "expected fallback for: {fallback:?}"
            );
        }
    }
}
