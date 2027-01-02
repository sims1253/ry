//! Filesystem-backed R package/workspace scope discovery shared by CLI and LSP.
//!
//! Package code is never loaded or evaluated. We parse project and installed
//! NAMESPACE files as R syntax, then turn proven imports/exports into opaque
//! checker bindings.

mod discovery;
mod native;
pub mod reports;
pub use discovery::{
    DiscoveryLimits, DiscoveryResult, SkippedPaths, TruncationReport, discover_r_files,
    is_file_eligible_with_limits, is_single_file_walk_admitted, is_source_path,
    source_extension_globs,
};
use discovery::{has_rv_project_marker, is_r_source_name, is_testthat_code_name};

pub mod packages;
mod serialized;
mod session;

pub use session::{
    AnalysisSession, ConfigSource, SessionLoad, SessionProblem, SessionSpec, UserStubs,
    baseline_removed,
};

pub use serialized::InventoryFailure;
use serialized::serialized_inventory;

pub use native::NATIVE_SOURCE_EXTENSIONS;
use packages::NamespaceMetadata;
pub use packages::{
    AttachCall, AttachCallKind, AttachmentSelection, FileAttachedPackages, PackageFacts, TriBool,
    attaching, parse_attach_call,
};

use ry_core::FFI_PRIMITIVES;
use ry_core::PARTIAL_STUB_BINDINGS_OPEN;
use ry_core::SERIALIZED_BINDINGS_UNENUMERABLE;
use ry_core::SourceFile;
use ry_core::Span;
use ry_core::ast::{Expr, Stmt};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn canonicalize_dir(ancestor: &Path) -> PathBuf {
    let ancestor = if ancestor.is_empty() {
        Path::new(".")
    } else {
        ancestor
    };
    ry_config::canonical_path(ancestor).unwrap_or_else(|_| ancestor.to_path_buf())
}

/// Nearest ancestor directory (starting at the path itself for
/// directories, at the parent for files) holding a `DESCRIPTION` file:
/// the enclosing R package's root, `None` outside any package. Shared by
/// every frontend so the CLI and the language server agree on the library
/// boundary. Resolve existing roots so equivalent path spellings share one
/// package context; retain the ancestor if filesystem resolution fails.
pub fn enclosing_package_root(path: &Path) -> Option<PathBuf> {
    let start = if path.is_dir() { path } else { path.parent()? };
    start
        .ancestors()
        .find(|ancestor| ancestor.join("DESCRIPTION").is_file())
        .map(canonicalize_dir)
}

fn has_uvr_project_marker(dir: &Path) -> bool {
    dir.join("uvr.toml").is_file() || dir.join("uvr.lock").is_file()
}

#[derive(Clone, Copy)]
enum ProjectLibraryKind {
    Uvr,
    Rv,
    Renv,
}

impl ProjectLibraryKind {
    const ALL: [Self; 3] = [Self::Uvr, Self::Rv, Self::Renv];

    fn library_root(self, dir: &Path) -> Option<LibraryRoot> {
        match self {
            Self::Uvr => {
                let lib = dir.join(".uvr/library");
                (has_uvr_project_marker(dir) && lib.is_dir()).then(|| LibraryRoot::exact(lib))
            }
            Self::Rv => {
                let lib = dir.join("rv/library");
                (has_rv_project_marker(dir) && lib.is_dir()).then(|| LibraryRoot::nested(lib, 3))
            }
            Self::Renv => {
                let lib = dir.join("renv/library");
                lib.is_dir().then(|| LibraryRoot::nested(lib, 3))
            }
        }
    }
}

fn has_project_library_dir(dir: &Path) -> bool {
    ProjectLibraryKind::ALL
        .into_iter()
        .any(|kind| kind.library_root(dir).is_some())
}

/// Start directory for project-local R library lookup (`uvr`, `rv`, `renv`).
/// Bare filenames have `parent() == Some("")`, which refers to `.`, while an
/// empty path returns `None`.
fn script_project_start_dir(path: &Path) -> Option<&Path> {
    if path.as_os_str().is_empty() {
        return None;
    }
    if path.is_dir() {
        return Some(path);
    }
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        Some(Path::new("."))
    } else {
        Some(parent)
    }
}

/// Nearest ancestor directory (starting at the path itself for
/// directories, at the parent for files) holding a project-local R library
/// (`.uvr/library` beside `uvr.toml`/`uvr.lock`, `rv/library` beside
/// `rproject.toml`/`rv.lock`, or `renv/library`). Bare filenames normalize
/// their empty `parent()` to `.` so `analysis.R` and `./analysis.R` agree.
pub(crate) fn enclosing_script_project_root(path: &Path) -> Option<PathBuf> {
    script_project_start_dir(path)?
        .ancestors()
        .find(|ancestor| has_project_library_dir(ancestor))
        .map(canonicalize_dir)
}

/// Reports have their own ordered R environment even when they share a
/// package directory. Ordinary package sources group by their nearest
/// `DESCRIPTION` ancestor; non-package scripts inside an `uvr`/`rv`/`renv`
/// project group by that project root so sibling script projects never
/// cross-contaminate installed libraries or stub-drift decisions.
pub fn analysis_group_key(path: &Path) -> Option<PathBuf> {
    if reports::is_report_path(path) {
        Some(path.to_path_buf())
    } else {
        enclosing_package_root(path).or_else(|| enclosing_script_project_root(path))
    }
}

/// The directory a group resolves against. A report's group key is its
/// file path; it resolves against its enclosing package (or script project)
/// so imports still apply while its bindings stay separate.
fn resolution_root_for_group(group: Option<&Path>, fallback: &Path) -> PathBuf {
    match group {
        Some(path) if reports::is_report_path(path) => enclosing_package_root(path)
            .or_else(|| enclosing_script_project_root(path))
            .unwrap_or_else(|| fallback.to_path_buf()),
        Some(path) => path.to_path_buf(),
        None => fallback.to_path_buf(),
    }
}

/// Group paths by [`analysis_group_key`], keeping each group's input
/// indices in ascending order. Each R package is a separate library scope:
/// pooling package roots lets top-level bindings leak between namespaces,
/// which hides real RY010 findings and activates the wrong NSE model.
/// Scripts inside a project-local `uvr`/`rv`/`renv` library root likewise
/// group by that project so sibling script projects stay isolated.
/// Loose scripts with no enclosing package or library root share the `None`
/// group so they keep their `source()`-style visibility.
pub fn group_by_package_root<'a, I>(paths: I) -> BTreeMap<Option<PathBuf>, Vec<usize>>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut groups: BTreeMap<Option<PathBuf>, Vec<usize>> = BTreeMap::new();
    // This is `analysis_group_key` with the ancestor walk cached per
    // directory, because every non-report file in one directory shares it.
    let mut root_cache: HashMap<Option<&'a Path>, Option<PathBuf>> = HashMap::new();
    for (index, path) in paths.into_iter().enumerate() {
        let path = Path::new(path);
        let key = if path.is_dir() {
            Some(path)
        } else {
            path.parent()
        };
        let root = if reports::is_report_path(path) {
            Some(path.to_path_buf())
        } else {
            root_cache
                .entry(key)
                .or_insert_with(|| {
                    enclosing_package_root(path).or_else(|| enclosing_script_project_root(path))
                })
                .clone()
        };
        groups.entry(root).or_default().push(index);
    }
    groups
}

/// One package group of a file set with its resolved workspace context.
pub struct ResolvedGroup {
    /// The group key from [`group_by_package_root`].
    pub key: Option<PathBuf>,
    /// Indices into the input files. Package groups are ordered by
    /// `DESCRIPTION` `Collate:` when present (unlisted `R/` files follow in
    /// C-locale alphabetical order, and non-`R/` files follow sorted by path
    /// string; when `Collate:` is absent, `R/` files sort in C-locale order);
    /// non-package groups stay ascending.
    pub indices: Vec<usize>,
    pub resolution_root: PathBuf,
    pub context: WorkspaceContext,
}

/// Unsaved in-memory contents of package metadata files (`DESCRIPTION`,
/// `NAMESPACE`) keyed by path, overlaying the filesystem during resolution.
pub type MetadataOverlays = BTreeMap<PathBuf, String>;

fn read_metadata_text<'a>(
    path: &Path,
    overlays: &'a MetadataOverlays,
) -> Option<std::borrow::Cow<'a, str>> {
    if let Some(text) = overlays.get(path) {
        return Some(std::borrow::Cow::Borrowed(text.as_str()));
    }
    std::fs::read_to_string(path)
        .ok()
        .map(std::borrow::Cow::Owned)
}

/// Group `files` by package (or script project) and resolve each group
/// against its own root. Files outside every package and script project
/// resolve against `fallback_root`.
pub fn resolve_grouped(
    files: &[&SourceFile],
    config: &ry_config::Config,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
    fallback_root: &Path,
) -> Vec<Result<ResolvedGroup, ResolveError>> {
    resolve_grouped_with_overlays(
        files,
        config,
        user_stubs,
        fallback_root,
        &MetadataOverlays::new(),
    )
}

/// Like [`resolve_grouped`], overlaying unsaved metadata buffers (`DESCRIPTION`,
/// `NAMESPACE`) on top of disk reads.
pub fn resolve_grouped_with_overlays(
    files: &[&SourceFile],
    config: &ry_config::Config,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
    fallback_root: &Path,
    overlays: &MetadataOverlays,
) -> Vec<Result<ResolvedGroup, ResolveError>> {
    group_by_package_root(files.iter().map(|file| file.path.as_str()))
        .into_iter()
        .map(|(key, mut indices)| {
            let group_files = indices.iter().map(|&index| files[index]).collect();
            let resolution_root = resolution_root_for_group(key.as_deref(), fallback_root);
            let context = resolve_workspace_context_with_libraries(
                &resolution_root,
                config,
                group_files,
                user_stubs,
                true,
                overlays,
            )?;
            if let Some(root) = key.as_deref()
                && !reports::is_report_path(root)
                && (overlays.contains_key(&root.join("DESCRIPTION"))
                    || root.join("DESCRIPTION").is_file())
            {
                let rank = package_collate_rank(context.package_collate.as_ref());
                indices.sort_by_cached_key(|&i| {
                    package_order_key(Path::new(files[i].path.as_str()), root, &rank)
                });
            }
            Ok(ResolvedGroup {
                key,
                indices,
                resolution_root,
                context,
            })
        })
        .collect()
}

/// Resolve one group's files (see [`resolve_grouped`]) against the
/// directory its key designates, overlaying unsaved metadata buffers
/// (`DESCRIPTION`, `NAMESPACE`) on top of disk reads.
pub fn resolve_group_with_overlays(
    key: Option<&Path>,
    files: Vec<&SourceFile>,
    config: &ry_config::Config,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
    fallback_root: &Path,
    overlays: &MetadataOverlays,
) -> Result<WorkspaceContext, ResolveError> {
    let resolution_root = resolution_root_for_group(key, fallback_root);
    resolve_workspace_context_with_libraries(
        &resolution_root,
        config,
        files,
        user_stubs,
        true,
        overlays,
    )
}

/// A package resolved from an installed R library on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedPackage {
    pub name: String,
    pub version: Option<String>,
    pub library: PathBuf,
}

/// Static snapshot of the R library environment discovered for a set of paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedEnvironment {
    pub active_r_version: Option<String>,
    pub library_roots: Vec<PathBuf>,
    pub packages: Vec<ResolvedPackage>,
}

/// Package `R/` file collation order parsed from `DESCRIPTION`'s
/// `Collate:` (or OS-specific `Collate.unix:` / `Collate.windows:`) field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageCollate {
    /// `R/`-relative file paths (normalized with `/`) in collation order.
    pub files: Vec<String>,
}

/// Reorder `paths` for a package rooted at `root`: `R/` files listed in
/// `collate` come first in `Collate:` order, unlisted `R/` files (or all `R/`
/// files when `collate` is `None`) follow in C-locale alphabetical order, and
/// non-`R/` files follow sorted by path string.
pub fn order_package_paths(root: &Path, collate: Option<&PackageCollate>, paths: &mut [String]) {
    let rank = package_collate_rank(collate);
    paths.sort_by_cached_key(|path| package_order_key(Path::new(path), root, &rank));
}

fn package_collate_rank(collate: Option<&PackageCollate>) -> HashMap<String, usize> {
    collate
        .into_iter()
        .flat_map(|c| c.files.iter().enumerate())
        .fold(HashMap::new(), |mut map, (index, entry)| {
            map.entry(normalize_relative_posix(Path::new(entry)))
                .or_insert(index);
            map
        })
}

fn package_order_key(
    path: &Path,
    root: &Path,
    rank: &HashMap<String, usize>,
) -> (u8, usize, String) {
    if let Some(relative) = package_relative_path(path, root)
        && is_package_r_file(&relative)
    {
        let r_rel = relative
            .strip_prefix("R")
            .ok()
            .map(normalize_relative_posix)
            .unwrap_or_default();
        if let Some(&index) = rank.get(&r_rel) {
            return (0, index, String::new());
        }
        return (1, 0, r_rel);
    }
    (2, 0, path.to_string_lossy().into_owned())
}

fn normalize_relative_posix(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Filesystem-derived state applied to a checker `Project`.
#[derive(Clone, Debug, Default)]
pub struct WorkspaceContext {
    pub attached_packages: HashSet<String>,
    /// Non-`All` project-wide export selections for packages in
    /// `attached_packages` (e.g. a workspace where `dplyr` is only attached
    /// with `include.only = "mutate"`). Absent entries attach all exports.
    pub attached_selections: HashMap<String, AttachmentSelection>,
    pub bare_bindings: HashMap<String, HashSet<String>>,
    pub external_bindings: HashMap<String, HashSet<String>>,
    /// Files whose package facts differ from the default.
    pub package_facts: HashMap<String, PackageFacts>,
    pub imported_bindings: HashMap<String, HashMap<String, String>>,
    pub s3_methods: HashMap<String, HashSet<(String, String)>>,
    pub s3_method_functions: HashMap<String, HashMap<(String, String), String>>,
    pub load_bindings: HashMap<String, HashMap<usize, HashSet<String>>>,
    pub degraded_scopes: Vec<(PathBuf, InventoryFailure)>,
    pub resolved_packages: BTreeMap<String, ResolvedPackage>,
    /// Embedded stub packages installed past the configured drift
    /// threshold, whose stubs the checker degrades (#811).
    pub stub_drift: BTreeMap<String, StubDrift>,
    /// Minimum provenance tier required to trust embedded stub type claims
    /// (#994).
    pub typeshed_trust: ry_config::TypeshedTrust,
    /// Canonical package root when the group belongs to a single package
    /// (`DESCRIPTION` ancestor), used to apply package file ordering even
    /// when `Collate:` is absent.
    pub package_root: Option<PathBuf>,
    /// `DESCRIPTION` `Collate:` order when the group is a single package
    /// declaring `Collate.<os>:` or `Collate:`.
    pub package_collate: Option<PackageCollate>,
}

/// An embedded stub package installed at a release other than the one its
/// stub was audited against (#811).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StubDrift {
    pub package: String,
    pub installed: String,
    pub audited: &'static str,
    pub level: ry_typeshed::DriftLevel,
    pub library: PathBuf,
}

impl StubDrift {
    /// Whether `threshold` distrusts the stub at this drift.
    pub fn degrades(&self, threshold: ry_config::TypeshedDrift) -> bool {
        match threshold {
            ry_config::TypeshedDrift::Off => false,
            ry_config::TypeshedDrift::Minor => true,
            ry_config::TypeshedDrift::Major => self.level == ry_typeshed::DriftLevel::Major,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("workspace root is not a directory: {0}")]
    InvalidRoot(PathBuf),
}

/// Inventory of a directory of data files (`data/`, `R/sysdata.rda`).
/// `bindings` aggregates the per-file object names (or file-stem
/// fallbacks); `degraded` lists files whose inventories were unavailable.
#[derive(Clone, Default)]
struct DataInventory {
    bindings: HashSet<String>,
    degraded: Vec<(PathBuf, InventoryFailure)>,
}

/// A single file-stem binding, used as the conservative fallback when a
/// serialized workspace cannot be enumerated within the byte cap. The
/// bare file stem (`sysdata`) keeps unbound-variable analysis live and
/// only masks the single colliding name.
fn file_stem_binding(path: &Path) -> HashSet<String> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| HashSet::from([stem.to_string()]))
        .unwrap_or_default()
}

/// On-disk R source decoded as UTF-8, with a Latin-1 fallback, and the
/// encoding problems R's parser would reject.
#[derive(Debug)]
pub struct DecodedRSource {
    /// The file's text when it is valid UTF-8, else a Latin-1 transcoding
    /// (one char per byte).
    pub text: String,
    /// Maximal spans in `text` of the file's invalid UTF-8 sequences, in
    /// source order. R's parser rejects these with "invalid multibyte
    /// character in parser".
    pub invalid_utf8: Vec<Span>,
    /// Whether the file starts with a UTF-8 BOM, which `text` keeps. R's
    /// parser fails with "unexpected input" at 1:1 on it in every context
    /// except `parse(keep.source = TRUE)`.
    pub leading_bom: bool,
}

/// [`read_r_source_decoded`] without the encoding findings.
fn read_r_source(path: &Path) -> std::io::Result<String> {
    Ok(decode_r_source(&std::fs::read(path)?).text)
}

/// Read on-disk R source with the decoding policy both frontends share.
/// Open editor buffers already arrive as Unicode.
pub fn read_r_source_decoded(path: &Path) -> std::io::Result<DecodedRSource> {
    Ok(decode_r_source(&std::fs::read(path)?))
}

impl DecodedRSource {
    /// Record the encoding findings on `file` for the checker's `RY000`s.
    pub fn attach_boundary_findings(self, file: &mut SourceFile) {
        file.invalid_utf8 = self.invalid_utf8;
        file.leading_bom = self.leading_bom;
    }
}

/// Decode R source bytes as UTF-8, falling back to Latin-1 and recording
/// each invalid sequence's span in decoded-text coordinates (a Latin-1 char
/// above 0x7F re-encodes as two UTF-8 bytes).
///
/// Line and column tracking is incremental. In a dense legacy file every
/// non-ASCII byte is its own invalid sequence, and recomputing the position
/// per span would cost O(text x spans).
fn decode_r_source(bytes: &[u8]) -> DecodedRSource {
    let leading_bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return DecodedRSource {
            text: text.to_string(),
            invalid_utf8: Vec::new(),
            leading_bom,
        };
    }
    let mut text = String::with_capacity(bytes.len());
    let mut invalid_utf8 = Vec::new();
    // Running position for the next span: newlines seen so far and the
    // decoded-text byte offset where the current line started.
    let mut line = 0_usize;
    let mut line_start = 0_usize;
    let mut rest = bytes;
    while let Err(error) = std::str::from_utf8(rest) {
        let valid_up_to = error.valid_up_to();
        // `error_len` is `None` only for a truncated sequence at end of
        // input; the span then runs to the end of the file.
        let bad_len = error.error_len().unwrap_or(rest.len() - valid_up_to);
        let valid = &rest[..valid_up_to];
        // The valid prefix passes through unchanged, so its decoded-text
        // offsets are its byte offsets. (Guaranteed valid, so the lossy
        // conversion borrows rather than replaces anything.)
        if let Some(last_newline) = valid.iter().rposition(|&byte| byte == b'\n') {
            line += valid.iter().filter(|&&byte| byte == b'\n').count();
            line_start = text.len() + last_newline + 1;
        }
        text.push_str(&String::from_utf8_lossy(valid));
        let start = text.len();
        let span_col = start - line_start;
        for &byte in &rest[valid_up_to..valid_up_to + bad_len] {
            text.push(char::from(byte));
        }
        // No newline tracking is needed for the pushed bytes: 0x0A is
        // neither a UTF-8 lead nor a continuation byte, so std stops an
        // invalid sequence before it (`error_len` excludes it), and the
        // truncated-at-EOF case (`error_len` absent) only ever spans
        // continuation bytes. An invalid sequence can never contain a
        // newline.
        invalid_utf8.push(Span::new(start, text.len(), line, span_col));
        rest = &rest[valid_up_to + bad_len..];
    }
    text.push_str(&String::from_utf8_lossy(rest));
    DecodedRSource {
        text,
        invalid_utf8,
        leading_bom,
    }
}

/// User stubs merged from configured typeshed directories.
#[derive(Default)]
pub struct LoadedStubs {
    pub stubs: BTreeMap<String, ry_typeshed::Typeshed>,
    /// Skipped stubs and unreadable directories, for the caller to report.
    pub warnings: Vec<String>,
    /// Directories were configured and none of them loaded.
    pub all_failed: bool,
}

/// Load package stubs from `dirs`, later directories replacing same-named
/// packages from earlier ones.
pub fn load_stub_dirs(dirs: &[PathBuf]) -> LoadedStubs {
    let mut loaded = LoadedStubs::default();
    let mut loaded_any = false;
    for dir in dirs {
        match ry_typeshed::load_stub_dir_with_warnings(dir) {
            Ok((stubs, warnings)) => {
                loaded_any = true;
                loaded.stubs.extend(stubs);
                loaded
                    .warnings
                    .extend(warnings.iter().map(ToString::to_string));
            }
            Err(error) => loaded.warnings.push(error.to_string()),
        }
    }
    loaded.all_failed = !dirs.is_empty() && !loaded_any;
    loaded
}

/// Why [`parse_source_file`] produced no source file.
#[derive(Debug)]
pub enum SourceError {
    Read(std::io::Error),
    /// The parser rejected `text`, the decoded source.
    Parse {
        error: ry_core::ParseError,
        text: String,
    },
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(error) => write!(f, "{error}"),
            Self::Parse { error, .. } => write!(f, "{error}"),
        }
    }
}

/// Load one source file the way every frontend loads disk sources: read
/// `path` (or decode `overlay` in its place), parse it on this thread's
/// cached parser, and record its native path and decoding findings.
pub fn parse_source_file(path: &Path, overlay: Option<&[u8]>) -> Result<SourceFile, SourceError> {
    thread_local! {
        static PARSER: std::cell::RefCell<Option<ry_core::RParser>> =
            const { std::cell::RefCell::new(None) };
    }
    let decoded = match overlay {
        Some(bytes) => decode_r_source(bytes),
        None => read_r_source_decoded(path).map_err(SourceError::Read)?,
    };
    let display = path.to_string_lossy();
    let parsed = PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        // A failed construction leaves the slot empty so the next file retries.
        let parser = match slot.as_mut() {
            Some(parser) => parser,
            None => slot.insert(ry_core::RParser::new()?),
        };
        reports::parse_source(parser, &display, &decoded.text)
    });
    let mut file = match parsed {
        Ok(file) => file,
        Err(error) => {
            return Err(SourceError::Parse {
                error,
                text: decoded.text,
            });
        }
    };
    file.native_path = Some(path.to_path_buf());
    decoded.attach_boundary_findings(&mut file);
    Ok(file)
}

#[derive(Clone)]
struct LibraryRoot {
    path: PathBuf,
    max_depth: usize,
    /// When true and an active R minor version is known, sibling R version
    /// subdirectories that do not match the active version are skipped (#929).
    strict_version: bool,
}

impl LibraryRoot {
    fn exact(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            max_depth: 0,
            strict_version: false,
        }
    }

    fn nested(path: impl Into<PathBuf>, max_depth: usize) -> Self {
        Self {
            path: path.into(),
            max_depth,
            strict_version: false,
        }
    }

    fn version_scoped(path: impl Into<PathBuf>, max_depth: usize) -> Self {
        Self {
            path: path.into(),
            max_depth,
            strict_version: true,
        }
    }
}

pub fn resolve_workspace_context(
    root: &Path,
    config: &ry_config::Config,
    files: Vec<&SourceFile>,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> Result<WorkspaceContext, ResolveError> {
    resolve_workspace_context_with_libraries(
        root,
        config,
        files,
        user_stubs,
        true,
        &MetadataOverlays::new(),
    )
}

/// Resolve workspace context without discovering installed R libraries on the
/// host machine. Used by hermetic regression tests so snapshots do not depend
/// on whichever CRAN packages happen to be installed locally.
pub fn resolve_workspace_context_hermetic(
    root: &Path,
    config: &ry_config::Config,
    files: Vec<&SourceFile>,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> Result<WorkspaceContext, ResolveError> {
    resolve_workspace_context_with_libraries(
        root,
        config,
        files,
        user_stubs,
        false,
        &MetadataOverlays::new(),
    )
}

struct LibraryScope {
    roots: Vec<LibraryRoot>,
    preferred_version: Option<String>,
    index: std::cell::OnceCell<LibraryIndex>,
}

impl LibraryScope {
    fn new(roots: Vec<LibraryRoot>, preferred_version: Option<String>) -> Self {
        Self {
            roots,
            preferred_version,
            index: std::cell::OnceCell::new(),
        }
    }

    fn index(&self) -> &LibraryIndex {
        self.index
            .get_or_init(|| LibraryIndex::build(&self.roots, self.preferred_version.as_deref()))
    }
}

fn resolve_workspace_context_with_libraries(
    root: &Path,
    config: &ry_config::Config,
    files: Vec<&SourceFile>,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
    allow_installed_libraries: bool,
    overlays: &MetadataOverlays,
) -> Result<WorkspaceContext, ResolveError> {
    if !root.is_dir() {
        return Err(ResolveError::InvalidRoot(root.to_path_buf()));
    }
    let configured_packages = &config.packages;
    let configured_globals = &config.globals;
    let max_serialized_bytes = config.max_serialized_bytes;
    let probe_libraries = allow_installed_libraries && !installed_libraries_disabled();
    let ambient_roots = if probe_libraries {
        ambient_library_roots()
    } else {
        Vec::new()
    };
    let mut dir_library_scope_cache: HashMap<PathBuf, usize> = HashMap::new();
    let mut library_scope_ids: HashMap<Vec<PathBuf>, usize> = HashMap::new();
    let mut library_scopes: Vec<LibraryScope> = Vec::new();
    let mut namespace_cache: HashMap<PathBuf, NamespaceMetadata> = HashMap::new();
    // Key export resolution by (scope_id, package) so sibling script projects
    // with separate renv/rv/uvr libraries never share cached exports or
    // resolved package metadata even when resolved in one call.
    type ExportCacheKey = (usize, String);
    type ExportCacheEntry = (HashSet<String>, Option<ResolvedPackage>);
    let mut export_cache: HashMap<ExportCacheKey, ExportCacheEntry> = HashMap::new();
    let empty_export_entry: ExportCacheEntry = (HashSet::new(), None);
    let mut dataset_cache: HashMap<PathBuf, DataInventory> = HashMap::new();
    let mut source_binding_cache: HashMap<PathBuf, SourceBindings> = HashMap::new();
    let mut native_inventory_cache = HashMap::new();
    let mut rcpp_module_cache = HashMap::new();
    // A package root is visited once per file in it, so cache the
    // DESCRIPTION read like the sibling namespace/dataset caches.
    let mut description_cache: HashMap<PathBuf, DescriptionPackages> = HashMap::new();
    let mut declared_r_cache: HashMap<PathBuf, Arc<BTreeSet<String>>> = HashMap::new();
    let mut declared_vignette_cache: HashMap<PathBuf, Arc<BTreeSet<String>>> = HashMap::new();
    let mut nested_package_cache: HashMap<PathBuf, bool> = HashMap::new();
    // The ancestor walk to the enclosing package root is identical for
    // every file in one directory; cache its result per directory so a
    // many-file directory does not repeat the same stat calls per file.
    let mut package_root_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    let mut seen_package_root: Option<PathBuf> = None;
    let mut single_package_root = true;
    let mut attached = HashSet::new();
    let mut attached_selections: HashMap<String, AttachmentSelection> = HashMap::new();
    let mut bare_attached = HashMap::new();
    let mut bindings = HashMap::new();
    let mut package_facts = HashMap::new();
    let mut imported_from = HashMap::new();
    let mut s3_methods = HashMap::new();
    let mut s3_method_functions = HashMap::new();
    let mut load_bindings = HashMap::new();
    let mut resolved_packages = BTreeMap::new();
    // A package root is visited once per file in it, so a single oversized
    // dataset would otherwise be reported once per file. Deduplicate on the
    // (path, reason) pair; the CLI prints one line per entry.
    let mut degraded: BTreeSet<(PathBuf, InventoryFailure)> = BTreeSet::new();
    let empty_pre_attached = BTreeSet::new();
    let project_attached: HashSet<String> =
        packages::with_attached(configured_packages.iter().cloned().collect(), user_stubs)
            .into_iter()
            .chain(files.iter().flat_map(|file| {
                packages::file_attached_packages(file, user_stubs, &empty_pre_attached)
                    .selections
                    .into_keys()
            }))
            .collect();

    for file in &files {
        let mut file_pre_attached: BTreeMap<String, AttachmentSelection> = configured_packages
            .iter()
            .flat_map(|pkg| packages::attaching(pkg, user_stubs))
            .map(|pkg| (pkg.to_string(), AttachmentSelection::All))
            .collect();
        let mut file_external_attached: BTreeMap<String, AttachmentSelection> =
            file_pre_attached.clone();
        let mut file_namespace_only: HashSet<String> = HashSet::new();
        let mut file_bindings = HashSet::new();
        let mut file_package_facts = PackageFacts::default();
        let mut file_s3_methods = HashSet::new();
        let mut file_s3_method_functions = HashMap::new();
        let mut file_imported_from = HashMap::new();
        let mut source_package = None;
        file_bindings.extend(configured_globals.iter().cloned());
        for profile in &config.environments {
            if profile.scope.matches(Path::new(&file.path)) {
                file_bindings.extend(profile.bindings.iter().cloned());
            }
        }
        if let Some(root) = package_root_cache
            .entry(
                Path::new(&file.path)
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .to_path_buf(),
            )
            .or_insert_with(|| enclosing_package_root(Path::new(&file.path)))
            .clone()
        {
            match &seen_package_root {
                None => seen_package_root = Some(root.clone()),
                Some(existing) if existing != &root => single_package_root = false,
                Some(_) => {}
            }
            let desc = description_cache
                .entry(root.clone())
                .or_insert_with(|| read_description_packages(&root, overlays));
            let source_bindings = source_binding_cache
                .entry(root.clone())
                .or_insert_with(|| source_package_namespace_bindings(&root, &files))
                .clone();
            file_bindings.extend(source_bindings.bindings.iter().cloned());
            if let Some(package) = desc.package.clone() {
                for pkg in packages::attaching(&package, user_stubs) {
                    file_pre_attached.insert(pkg.to_string(), AttachmentSelection::All);
                    file_external_attached.insert(pkg.to_string(), AttachmentSelection::All);
                }
                source_package = Some(package);
            }
            let metadata = namespace_cache
                .entry(root.clone())
                .or_insert_with(|| read_namespace(&root.join("NAMESPACE"), overlays));
            // Literal registered tables also cover symbols passed through
            // wrappers. Keep the existing direct-call witnesses for sources
            // whose build-time registration cannot be enumerated.
            let native_inventory =
                native_inventory_cache
                    .entry(root.clone())
                    .or_insert_with(|| {
                        metadata
                            .registered_native_libraries
                            .iter()
                            .flat_map(|(library, prefix)| {
                                native::registered_symbols(&root, library)
                                    .into_iter()
                                    .map(move |name| format!("{prefix}{name}"))
                            })
                            .collect::<HashSet<_>>()
                    });
            file_bindings.extend(native_inventory.iter().cloned());
            if metadata.native_registration {
                file_bindings.extend(source_bindings.native_symbols.iter().cloned());
            }
            file_bindings.extend(metadata.imported_bindings.iter().cloned());
            file_imported_from.extend(metadata.imported_from.clone());
            // `useDynLib(pkg, foo)` binds `foo` in the namespace whether or
            // not `.registration` is set.
            file_bindings.extend(metadata.native_routines.iter().cloned());
            file_package_facts.native_routine_prefixes = metadata.native_routine_prefixes.clone();
            file_package_facts.native_registration = metadata.native_registration;
            // Only a package that calls `loadModule()` reads `src/` for it.
            // `source_bindings` is cached per root over all its files, so
            // `loads_rcpp_module` is the same for every file of this root.
            file_package_facts.rcpp_modules =
                Arc::clone(rcpp_module_cache.entry(root.clone()).or_insert_with(|| {
                    Arc::new(if source_bindings.loads_rcpp_module {
                        native::rcpp_modules(&root)
                    } else {
                        BTreeMap::new()
                    })
                }));
            file_s3_methods.extend(metadata.s3_methods.iter().cloned());
            file_s3_method_functions.extend(metadata.s3_method_functions.clone());
            // `import(pkg)` puts pkg's exports in the package namespace, not
            // on the search path. Two execution contexts still resolve those
            // names: the package's own `R/` sources, and the testthat runner
            // files testthat sources into `env_clone(asNamespace(package))` —
            // that clone's parent chain includes the namespace's imports
            // environment (verified in R: names reachable through
            // `parent.env(asNamespace(pkg))` resolve from the clone).
            // `importFrom()` bindings above remain available wherever the
            // package context makes them meaningful.
            let package_path = package_relative_path(Path::new(&file.path), &root);
            let relative = package_path.as_deref();
            let package_r_file = relative.is_some_and(is_package_r_file);
            let package_vignette_file = relative.is_some_and(is_package_vignette_file);
            let is_nested_package = (package_r_file || package_vignette_file)
                && *nested_package_cache
                    .entry(root.clone())
                    .or_insert_with(|| root.parent().and_then(enclosing_package_root).is_some());
            if package_r_file {
                file_package_facts
                    .source_package
                    .clone_from(&source_package);
                if !is_nested_package && let Some(own_package) = &source_package {
                    let allowed = Arc::clone(
                        declared_r_cache
                            .entry(root.clone())
                            .or_insert_with(|| desc.allowed_for_r(own_package)),
                    );
                    file_package_facts.declared_packages = Some(allowed);
                }
            } else if package_vignette_file
                && !is_nested_package
                && let Some(own_package) = &source_package
            {
                let allowed = Arc::clone(
                    declared_vignette_cache
                        .entry(root.clone())
                        .or_insert_with(|| desc.allowed_for_vignettes(own_package)),
                );
                file_package_facts.declared_packages = Some(allowed);
            }
            if package_r_file || relative.is_some_and(is_testthat_runner_file) {
                file_namespace_only.extend(metadata.imported_packages.iter().cloned());
                let has_namespace = metadata.has_namespace_file;
                if has_namespace {
                    file_package_facts.namespace_imports = Some(metadata.whole_imports.clone());
                }
                // Without a NAMESPACE, R installs one that imports every
                // Imports/Depends package. Any `import()`, even one with
                // exclusions, keeps the conservative builtin guard.
                if package_r_file && metadata.imported_packages.is_empty() && has_namespace {
                    file_package_facts.base_before_search_path = true;
                }
                // Packages that rely on DESCRIPTION Depends may omit a
                // NAMESPACE (Quarto/Shiny projects commonly do). Depends are
                // attached before package code runs, unlike Imports.
                for dep in packages::with_attached(desc.depends.clone(), user_stubs) {
                    file_pre_attached.insert(dep.clone(), AttachmentSelection::All);
                    file_external_attached.insert(dep, AttachmentSelection::All);
                }
            }
            if desc.lazy_data {
                let datasets = dataset_cache
                    .entry(root.clone())
                    .or_insert_with(|| source_package_datasets(&root, &files, max_serialized_bytes))
                    .clone();
                file_bindings.extend(datasets.bindings.iter().cloned());
                for (path, reason) in &datasets.degraded {
                    degraded.insert((path.clone(), *reason));
                }
            }
            // Per component, so Windows notices name `R\sysdata.rda`.
            let sysdata = root.join("R").join("sysdata.rda");
            // This file is optional. The inventory's single open decides
            // absence; a separate existence probe would race that open.
            if let Some(inventory) = serialized_inventory(&sysdata, max_serialized_bytes) {
                file_bindings.extend(inventory.bindings);
                if let Some(reason) = inventory.failure {
                    degraded.insert((sysdata, reason));
                }
            }
            let loaded = loaded_serialized_bindings(
                file,
                &root,
                &project_attached,
                user_stubs,
                max_serialized_bytes,
            );
            for (path, reason) in &loaded.degraded {
                degraded.insert((path.clone(), *reason));
            }
            load_bindings.insert(file.path.clone(), loaded.per_span);

            if relative.is_some_and(is_test_or_script_file) {
                // Loading the package under test also attaches its Depends;
                // tests and user-facing package scripts additionally use
                // DESCRIPTION Suggests as their working set. Imports remain
                // excluded: they only provide bare names through explicit
                // NAMESPACE directives.
                for dep in packages::with_attached(desc.depends.clone(), user_stubs) {
                    file_pre_attached.insert(dep, AttachmentSelection::All);
                }
                let test_dependencies = packages::with_attached(
                    desc.depends
                        .iter()
                        .chain(desc.suggests.iter())
                        .cloned()
                        .collect(),
                    user_stubs,
                );
                for package in &test_dependencies {
                    // Without a stub, an attached test dependency can
                    // supply arbitrary exports. This is intentionally a
                    // file-local open search path, never a project-wide
                    // promotion.
                    if !user_stubs.contains_key(package) && !ry_typeshed::is_known_package(package)
                    {
                        file_bindings.insert(SERIALIZED_BINDINGS_UNENUMERABLE.to_string());
                    }
                }
                for package in test_dependencies {
                    file_external_attached.insert(package, AttachmentSelection::All);
                }
                for package in packages::attaching("testthat", user_stubs) {
                    file_external_attached.insert(package.to_string(), AttachmentSelection::All);
                }
            }
            if relative.is_some_and(|path| path.starts_with("tests/testthat")) {
                let helpers = testthat_helper_context(&root, &files, user_stubs);
                file_bindings.extend(helpers.bindings);
                for package in packages::attaching("testthat", user_stubs) {
                    file_pre_attached.insert(package.to_string(), AttachmentSelection::All);
                }
                let is_helper_file = relative.is_some_and(|path| {
                    is_testthat_helper(path) && path.parent() == Some(Path::new("tests/testthat"))
                });
                if !is_helper_file {
                    for (package, selection) in &helpers.eager_attached {
                        file_pre_attached
                            .entry(package.clone())
                            .and_modify(|existing| *existing = existing.join(selection))
                            .or_insert_with(|| selection.clone());
                    }
                }
                for (package, selection) in helpers.attached {
                    file_external_attached
                        .entry(package)
                        .and_modify(|existing| *existing = existing.join(&selection))
                        .or_insert(selection);
                }
            }
        }
        file_package_facts.pre_attached = file_pre_attached.keys().cloned().collect();
        file_package_facts.pre_attached_selections = file_pre_attached
            .iter()
            .filter(|(_, selection)| **selection != AttachmentSelection::All)
            .map(|(package, selection)| (package.clone(), selection.clone()))
            .collect();
        let own_attached =
            packages::file_attached_packages(file, user_stubs, &file_package_facts.pre_attached);
        let mut independently_attached = file_external_attached;
        for (package, selection) in own_attached.selections {
            if !packages::stmts_contain_detach(&file.stmts)
                && file_pre_attached.contains_key(&package)
            {
                continue;
            }
            independently_attached
                .entry(package)
                .and_modify(|existing| *existing = existing.join(&selection))
                .or_insert(selection);
        }
        let namespace_only = packages::with_attached(file_namespace_only, user_stubs);
        let mut file_attached: HashSet<String> = independently_attached.keys().cloned().collect();
        file_attached.extend(namespace_only.iter().cloned());
        let file_scope_id = if probe_libraries {
            // Reuse `script_project_start_dir` so bare filenames like
            // `analysis.R` normalize to `.` and resolve identically to
            // `./analysis.R`, matching `enclosing_script_project_root`.
            let start = script_project_start_dir(Path::new(&file.path));
            let cached = start.and_then(|dir| dir_library_scope_cache.get(dir).copied());
            let id = if let Some(id) = cached {
                id
            } else {
                let project_roots = start.map(project_library_roots).unwrap_or_default();
                let key: Vec<PathBuf> = project_roots.iter().map(|r| r.path.clone()).collect();
                let id = if let Some(&existing) = library_scope_ids.get(&key) {
                    existing
                } else {
                    let mut roots = project_roots;
                    roots.extend(ambient_roots.iter().cloned());
                    dedup_library_roots(&mut roots);
                    let preferred_version = current_r_minor_version(&roots);
                    let id = library_scopes.len();
                    library_scopes.push(LibraryScope::new(roots, preferred_version));
                    library_scope_ids.insert(key, id);
                    id
                };
                if let Some(dir) = start {
                    dir_library_scope_cache.insert(dir.to_path_buf(), id);
                }
                id
            };
            Some(id)
        } else {
            None
        };
        for package in &file_attached {
            // The package currently being checked gets any shipped typeshed,
            // but its bindings come from this source tree. Reading exports
            // from a separately installed copy could mask a missing source
            // definition with stale metadata.
            if source_package.as_ref() == Some(package) {
                continue;
            }
            let attach_selection = independently_attached.get(package);
            let in_namespace_only = namespace_only.contains(package);
            let ns_excluded = in_namespace_only
                .then(|| {
                    file_package_facts
                        .namespace_imports
                        .as_ref()
                        .and_then(|imports| imports.get(package))
                })
                .flatten();
            let is_included = |name: &str| {
                let by_attach = attach_selection.is_some_and(|sel| sel.may_attach(name));
                let by_ns = in_namespace_only
                    && ns_excluded.is_none_or(|excluded| !excluded.contains(name));
                by_attach || by_ns
            };
            let closed_include_only = !in_namespace_only
                && attach_selection.is_some_and(|sel| sel.is_closed_include_only().is_some());
            if let Some(included_names) =
                attach_selection.and_then(AttachmentSelection::is_closed_include_only)
            {
                file_bindings.extend(included_names.iter().cloned());
            }
            let (exports, resolved) = match file_scope_id {
                Some(scope_id) => export_cache
                    .entry((scope_id, package.clone()))
                    .or_insert_with(|| {
                        let scope = &library_scopes[scope_id];
                        installed_package_info_from_index(package, scope.index())
                    }),
                None => &empty_export_entry,
            };
            // When a direct `resolve_workspace_context*` call spans multiple
            // project library scopes (sibling `uvr`/`rv`/`renv` roots),
            // `resolved_packages` retains the first scope's metadata per
            // package name; grouped production callers (`resolve_grouped`)
            // get one isolated scope per group.
            if let Some(info) = resolved {
                resolved_packages
                    .entry(package.clone())
                    .or_insert_with(|| info.clone());
            }
            file_bindings.extend(
                exports
                    .iter()
                    .filter(|name| is_included(name.as_str()))
                    .cloned(),
            );
            if let Some(typeshed) = user_stubs.get(package) {
                file_bindings.extend(
                    typeshed
                        .functions
                        .keys()
                        .filter(|name| is_included(name.as_str()))
                        .cloned(),
                );
                file_bindings.extend(
                    typeshed
                        .datasets
                        .keys()
                        .filter(|name| is_included(name.as_str()))
                        .cloned(),
                );
                file_bindings.extend(
                    typeshed
                        .globals
                        .ambient_functions
                        .iter()
                        .filter(|name| is_included(name.as_str()))
                        .cloned(),
                );
                // A partial stub does not claim a closed export list. When
                // no installed library supplied the package's real exports,
                // leave unlisted names open so they do not trigger RY010 while
                // known signatures still apply (#926), without treating the
                // partial import itself as unknown binding effects (#945).
                // A closed `include.only` attachment cannot introduce any export
                // outside its listed names, so it never opens the search path.
                if typeshed.partial && exports.is_empty() && !closed_include_only {
                    file_bindings.insert(PARTIAL_STUB_BINDINGS_OPEN.to_string());
                }
            } else if let Some(names) = ry_typeshed::embedded_package_binding_names(package) {
                file_bindings.extend(names.filter(|&name| is_included(name)).map(str::to_owned));
                if ry_typeshed::package_is_partial(user_stubs, package)
                    && exports.is_empty()
                    && !closed_include_only
                {
                    file_bindings.insert(PARTIAL_STUB_BINDINGS_OPEN.to_string());
                }
            }
        }
        for package in &file_attached {
            let file_sel = if namespace_only.contains(package) {
                AttachmentSelection::All
            } else {
                independently_attached
                    .get(package)
                    .cloned()
                    .unwrap_or(AttachmentSelection::All)
            };
            attached_selections
                .entry(package.clone())
                .and_modify(|existing| *existing = existing.join(&file_sel))
                .or_insert(file_sel);
        }
        attached.extend(file_attached.iter().cloned());
        bare_attached.insert(file.path.clone(), file_attached);
        bindings.insert(file.path.clone(), file_bindings);
        if file_package_facts != PackageFacts::default() {
            package_facts.insert(file.path.clone(), file_package_facts);
        }
        imported_from.insert(file.path.clone(), file_imported_from);
        s3_methods.insert(file.path.clone(), file_s3_methods);
        if !file_s3_method_functions.is_empty() {
            s3_method_functions.insert(file.path.clone(), file_s3_method_functions);
        }
    }
    attached_selections.retain(|_, selection| *selection != AttachmentSelection::All);
    let package_root = if single_package_root {
        seen_package_root
    } else {
        None
    };
    let package_collate = package_root.as_ref().and_then(|pkg_root| {
        description_cache
            .get(pkg_root)
            .and_then(|desc| desc.collate.clone())
            .map(|files| PackageCollate { files })
    });
    // When a direct `resolve_workspace_context*` call spans multiple project
    // library scopes (sibling `uvr`/`rv`/`renv` roots), `stub_drift` retains
    // the first drifting scope's metadata per package name; grouped
    // production callers (`resolve_grouped`) get one isolated scope per group.
    let resolved_stub_drift = if config.typeshed_drift == ry_config::TypeshedDrift::Off {
        BTreeMap::new()
    } else {
        let mut drift = BTreeMap::new();
        for scope in &library_scopes {
            if scope.roots.is_empty() {
                continue;
            }
            for (package, info) in stub_drift_from_index(scope.index(), user_stubs) {
                if info.degrades(config.typeshed_drift) {
                    drift.entry(package).or_insert(info);
                }
            }
        }
        drift
    };
    Ok(WorkspaceContext {
        attached_packages: attached,
        attached_selections,
        bare_bindings: bare_attached,
        external_bindings: bindings,
        package_facts,
        imported_bindings: imported_from,
        s3_methods,
        s3_method_functions,
        load_bindings,
        degraded_scopes: degraded.into_iter().collect(),
        resolved_packages,
        stub_drift: resolved_stub_drift,
        typeshed_trust: config.typeshed_trust,
        package_root,
        package_collate,
    })
}

/// Whether a path relative to a package root is source code in `R/`.
fn is_package_r_file(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|component| component.as_os_str() == "R")
}

/// Whether a path relative to a package root is testthat runner code: the
/// `tests/testthat/` files testthat itself sources. testthat executes them in
/// the environment returned by its `test_env(package)`, a clone of the
/// package namespace whose parent chain includes the namespace's imports
/// environment — so names supplied by NAMESPACE `import(pkg)` resolve there
/// exactly as they do in `R/` sources. The classification mirrors
/// [`discovery::is_test_fixture`]'s documented-contract prefixes: the same file set
/// discovery treats as executable test code rather than data. Files at the
/// `tests/` root are excluded: `R CMD check` runs those in the global
/// environment after `library(package)`, where wholesale imports stay
/// namespace-internal and invisible.
fn is_testthat_runner_file(path: &Path) -> bool {
    let components: Vec<&str> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    matches!(components.as_slice(), ["tests", "testthat", file]
        if is_r_source_name(file) && is_testthat_code_name(file))
}

/// Whether a path relative to a package root sits under `vignettes/`.
fn is_package_vignette_file(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|component| component.as_os_str() == "vignettes")
}

/// Whether a path relative to a package root has the execution context used
/// for tests, installed scripts, demos, or vignettes.
fn is_test_or_script_file(path: &Path) -> bool {
    matches!(
        path.components()
            .next()
            .and_then(|component| component.as_os_str().to_str()),
        Some("tests" | "inst" | "demo" | "vignettes")
    )
}

/// Resolve the parent rather than the final source: live buffers can name
/// an unsaved file, and a final symlink keeps its logical package location.
fn package_relative_path(path: &Path, root: &Path) -> Option<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = ry_config::canonical_path(parent)
        .ok()?
        .join(path.file_name()?);
    path.strip_prefix(root).ok().map(Path::to_path_buf)
}

/// What a scan of a package's own `R/` sources establishes.
#[derive(Default, Clone)]
struct SourceBindings {
    /// Names bound dynamically (`assign`, `delayedAssign`,
    /// `makeActiveBinding`) into the package namespace.
    bindings: HashSet<String>,
    /// Names used as the entry-point argument of an FFI primitive somewhere
    /// in the package, which proves they are native routines rather than
    /// ordinary variables. Only meaningful when the NAMESPACE declares
    /// `useDynLib(..., .registration = TRUE)`; see [`resolve_workspace_context`].
    native_symbols: HashSet<String>,
    /// Whether some call is `loadModule()`, so `src/` may hold the
    /// `RCPP_MODULE` declarations it binds.
    loads_rcpp_module: bool,
}

fn source_package_namespace_bindings(root: &Path, files: &[&SourceFile]) -> SourceBindings {
    // R creates this binding while loading every package namespace. It is
    // present even when the DESCRIPTION omits a Package field.
    let mut found = source_package_dynamic_bindings(root, files);
    found.bindings.insert(".packageName".to_string());
    found
}

/// Collect the bindings introduced by R's literal-name namespace helpers.
/// These calls are deliberately collected from every source file below `R/`,
/// rather than only the files being checked: package load hooks commonly call
/// a helper defined in a different file. We never evaluate source, and only
/// retain literal names, so an unknown dynamic name cannot mask an unresolved
/// variable.
fn source_package_dynamic_bindings(root: &Path, files: &[&SourceFile]) -> SourceBindings {
    let mut found = SourceBindings::default();
    let mut paths = Vec::new();
    collect_r_source_files(&root.join("R"), &mut paths);
    visit_r_sources(root, paths, files, is_package_r_file, |file| {
        collect_dynamic_bindings_stmts(&file.stmts, &mut found)
    });
    found
}

/// Supplied ASTs include live buffers and unsaved sources. Visit the
/// supplied `.R`/`.r` files whose package-relative path `admits`, then read
/// only other on-disk `paths`, including when a supplied path is a symlink
/// alias of a discovered source.
fn visit_r_sources(
    root: &Path,
    paths: Vec<PathBuf>,
    files: &[&SourceFile],
    admits: impl Fn(&Path) -> bool,
    mut visit: impl FnMut(&SourceFile),
) {
    let mut supplied = HashSet::new();
    for file in files {
        let path = Path::new(&file.path);
        let admitted = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_r_source_name)
            && package_relative_path(path, root).is_some_and(|relative| admits(&relative));
        if !admitted {
            continue;
        }
        visit(file);
        if let Ok(identity) = ry_config::canonical_path(path) {
            supplied.insert(identity);
        }
    }
    let Ok(mut parser) = ry_core::RParser::new() else {
        return;
    };
    for path in paths {
        let Ok(identity) = ry_config::canonical_path(&path) else {
            continue;
        };
        if supplied.contains(&identity) {
            continue;
        }
        let Ok(source) = read_r_source(&path) else {
            continue;
        };
        let Ok(file) = parser.parse(&path.to_string_lossy(), &source) else {
            continue;
        };
        visit(&file);
    }
}

fn collect_r_source_files(directory: &Path, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        // Skip symlinks to prevent infinite recursion through symlink loops.
        if entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_r_source_files(&path, paths);
        } else if matches!(
            path.extension().and_then(|extension| extension.to_str()),
            Some("R") | Some("r")
        ) {
            paths.push(path);
        }
    }
}

/// Collect the dynamic-binding calls from one file's statements.
/// Walks every subtree including function bodies; the walker's
/// `fn_depth` (number of enclosing function bodies) decides whether a
/// bare two-argument `assign("x", v)` still targets the namespace:
/// only the file's top level does.
fn collect_dynamic_bindings_stmts(stmts: &[Stmt], found: &mut SourceBindings) {
    let _ = walk_stmts(stmts, Walk::ALL, |node: AstNode<'_>, fn_depth: usize| {
        let AstNode::Expr(Expr::Call { func, args, .. }) = node else {
            return ControlFlow::<(), Descend>::Continue(Descend::Into);
        };
        let Expr::Ident { name, .. } = func.as_ref() else {
            return ControlFlow::<(), Descend>::Continue(Descend::Into);
        };
        // `.Call(ffi_enquo, ...)` proves `ffi_enquo` names a native
        // routine, not a variable. rlang then passes the same symbol
        // as an ordinary value (`capture_arg = ffi_enquo`), which the
        // call-position rule alone cannot see. Record the witness so
        // every later use of the name resolves.
        if FFI_PRIMITIVES.contains(&name.as_str())
            && let Some(Expr::Ident { name: symbol, .. }) = args
                .first()
                .filter(|arg| arg.name.is_none())
                .map(|arg| &arg.value)
        {
            found.native_symbols.insert(symbol.clone());
        }
        if matches!(name.as_str(), "loadModule" | "Rcpp::loadModule") {
            found.loads_rcpp_module = true;
        }
        let has_named_environment = args.iter().any(|argument| {
            matches!(
                argument.name.as_deref(),
                Some("envir" | "env" | "assign.env")
            )
        });
        // The environment parameter is commonly passed positionally
        // from .onLoad helpers (for example `assign("x", value,
        // env)`). Treat only its documented position as explicit;
        // a two-argument assign inside a function remains local.
        let has_positional_environment = match name.as_str() {
            "assign" | "makeActiveBinding" => args.get(2).is_some_and(|arg| arg.name.is_none()),
            "delayedAssign" => args.get(3).is_some_and(|arg| arg.name.is_none()),
            _ => false,
        };
        if matches!(
            name.as_str(),
            "assign" | "makeActiveBinding" | "delayedAssign"
        ) && (has_named_environment
            || has_positional_environment
            || (name == "assign" && fn_depth == 0))
            && let Some(Expr::String(binding, _)) = args.first().map(|argument| &argument.value)
        {
            found.bindings.insert(binding.clone());
        }
        ControlFlow::<(), Descend>::Continue(Descend::Into)
    });
}

#[derive(Default, Clone)]
struct DescriptionPackages {
    package: Option<String>,
    lazy_data: bool,
    depends: HashSet<String>,
    imports: HashSet<String>,
    suggests: HashSet<String>,
    enhances: HashSet<String>,
    /// Parsed `Collate.<os>:` or `Collate:` entries relative to `R/`.
    collate: Option<Vec<String>>,
}

impl DescriptionPackages {
    /// Base packages implicitly permitted in `R/` by `R CMD check`
    /// (`setdiff(tools:::.get_standard_package_names()$base, c("methods", "stats4"))`).
    const R_IMPLICIT_STANDARD_PACKAGES: &[&str] = &[
        "base",
        "compiler",
        "datasets",
        "grDevices",
        "graphics",
        "grid",
        "parallel",
        "splines",
        "stats",
        "tcltk",
        "tools",
        "utils",
    ];

    fn base_allowed(&self, own_package: &str) -> BTreeSet<String> {
        let mut allowed = BTreeSet::new();
        allowed.insert(own_package.to_string());
        for pkg in Self::R_IMPLICIT_STANDARD_PACKAGES {
            allowed.insert((*pkg).to_string());
        }
        allowed.extend(self.depends.iter().cloned());
        allowed.extend(self.imports.iter().cloned());
        allowed.extend(self.suggests.iter().cloned());
        allowed.extend(self.enhances.iter().cloned());
        allowed
    }

    /// Packages `R CMD check` permits in `R/`: the package itself, every
    /// package named in `Depends`, `Imports`, `Suggests`, or `Enhances`,
    /// and the 12 standard base packages other than `methods` and `stats4`.
    fn allowed_for_r(&self, own_package: &str) -> Arc<BTreeSet<String>> {
        Arc::new(self.base_allowed(own_package))
    }

    /// Packages `R CMD check` permits in `vignettes/`: everything permitted
    /// in `R/` plus `methods` and `stats4` (all 14 standard base packages).
    fn allowed_for_vignettes(&self, own_package: &str) -> Arc<BTreeSet<String>> {
        let mut allowed = self.base_allowed(own_package);
        allowed.insert("methods".to_string());
        allowed.insert("stats4".to_string());
        Arc::new(allowed)
    }
}

/// Parse DCF fields (including whitespace-indented continuation lines) from
/// a `DESCRIPTION` file.
fn parse_dcf_fields(text: &str) -> HashMap<String, String> {
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut current = None::<String>;
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some(name) = &current {
                let entry = fields.entry(name.clone()).or_default();
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    if !entry.is_empty() {
                        entry.push(' ');
                    }
                    entry.push_str(trimmed);
                }
            }
        } else if let Some((name, value)) = line.split_once(':') {
            current = Some(name.to_string());
            fields.insert(name.to_string(), value.trim().to_string());
        } else if line.trim().is_empty() {
            current = None;
        }
    }
    fields
}

fn target_os_type() -> &'static str {
    if cfg!(windows) { "windows" } else { "unix" }
}

/// R selects `c(paste0("Collate.", .OStype()), "Collate")`, taking the first
/// field present in `DESCRIPTION` even if empty.
fn active_collate_field<'a>(fields: &'a HashMap<String, String>, os_type: &str) -> Option<&'a str> {
    let os_key = format!("Collate.{os_type}");
    fields
        .get(&os_key)
        .or_else(|| fields.get("Collate"))
        .map(String::as_str)
}

/// Parse a `Collate:` value into `R/`-relative paths: whitespace separates
/// tokens, single and double quotes group filenames containing spaces (with
/// `\` escaping the active quote character and other backslashes kept
/// literal, matching `scan(..., allowEscapes = FALSE)` on ordinary escaped
/// quotes/paths), `#` is literal, and duplicate entries keep their first
/// position. Consecutive backslashes immediately before a closing quote are
/// not special-cased like R's C-level `scan()`.
fn parse_collate_field(value: &str) -> Vec<String> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut chars = value.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_whitespace() {
            chars.next();
            continue;
        }
        let mut token = String::new();
        if ch == '\'' || ch == '"' {
            let quote = ch;
            chars.next();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if chars.peek() == Some(&quote) {
                        chars.next();
                        token.push(quote);
                    } else {
                        token.push('\\');
                    }
                } else if c == quote {
                    break;
                } else {
                    token.push(c);
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_ascii_whitespace() {
                    break;
                }
                token.push(c);
                chars.next();
            }
        }
        let normalized = normalize_relative_posix(Path::new(&token));
        if !normalized.is_empty() && !seen.contains(&normalized) {
            seen.insert(normalized.clone());
            files.push(normalized);
        }
    }
    files
}

fn read_description_packages(root: &Path, overlays: &MetadataOverlays) -> DescriptionPackages {
    let Some(text) = read_metadata_text(&root.join("DESCRIPTION"), overlays) else {
        return DescriptionPackages::default();
    };
    let fields = parse_dcf_fields(&text);
    let packages = |field: &str| {
        fields
            .get(field)
            .into_iter()
            .flat_map(|value| value.split(','))
            .filter_map(|entry| {
                entry
                    .trim()
                    .split(['(', ' ', '\t'])
                    .find(|part| !part.is_empty())
            })
            .filter(|name| *name != "R")
            .map(str::to_string)
            .collect()
    };
    let package = fields
        .get("Package")
        .map(|value| value.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    let lazy_data = fields.get("LazyData").is_some_and(|value| {
        let trimmed = value.trim();
        trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
    });
    let collate = active_collate_field(&fields, target_os_type()).map(parse_collate_field);
    DescriptionPackages {
        package,
        lazy_data,
        depends: packages("Depends"),
        imports: packages("Imports"),
        suggests: packages("Suggests"),
        enhances: packages("Enhances"),
        collate,
    }
}

#[derive(Default)]
struct TestthatHelperContext {
    bindings: HashSet<String>,
    attached: BTreeMap<String, AttachmentSelection>,
    eager_attached: BTreeMap<String, AttachmentSelection>,
}

fn testthat_helper_context(
    root: &Path,
    files: &[&SourceFile],
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> TestthatHelperContext {
    let directory = root.join("tests/testthat");
    let paths = match std::fs::read_dir(&directory) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_testthat_helper(path))
            .collect(),
        Err(_) => Vec::new(),
    };
    let mut context = TestthatHelperContext::default();
    let empty_pre_attached = BTreeSet::new();
    visit_r_sources(
        root,
        paths,
        files,
        |relative| {
            is_testthat_helper(relative) && relative.parent() == Some(Path::new("tests/testthat"))
        },
        |file| {
            let parsed = packages::file_attached_packages(file, user_stubs, &empty_pre_attached);
            for (package, selection) in parsed.selections {
                context
                    .attached
                    .entry(package)
                    .and_modify(|existing| *existing = existing.join(&selection))
                    .or_insert(selection);
            }
            for (package, selection) in parsed.top_level {
                context
                    .eager_attached
                    .entry(package)
                    .and_modify(|existing| *existing = existing.join(&selection))
                    .or_insert(selection);
            }
            context.bindings.extend(top_level_assignments(file));
        },
    );
    context
}

/// Names a file binds with top-level `name <- value` assignments.
fn top_level_assignments(file: &SourceFile) -> impl Iterator<Item = String> + '_ {
    file.stmts.iter().filter_map(|statement| match statement {
        Stmt::Assign {
            target: Expr::Ident { name, .. },
            ..
        } => Some(name.clone()),
        _ => None,
    })
}

fn is_testthat_helper(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("helper") || name.starts_with("setup"))
        && matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("R") | Some("r")
        )
}

/// Dataset source files conventionally introduce the file stem as a package
/// binding (`data/example.rda` -> `example`). This inventory is static,
/// bounded to one directory, and cached indirectly by the per-run package
/// scope construction.
fn source_package_datasets(
    root: &Path,
    files: &[&SourceFile],
    max_serialized_bytes: u64,
) -> DataInventory {
    let paths = match std::fs::read_dir(root.join("data")) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
        Err(_) => Vec::new(),
    };
    let mut out = DataInventory::default();
    let mut sources = Vec::new();
    for path in paths {
        let Some(extension) = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
        else {
            continue;
        };
        match extension.as_str() {
            "rda" | "rdata" => {
                let inventory = serialized_inventory(&path, max_serialized_bytes)
                    .unwrap_or_else(|| serialized::unavailable(InventoryFailure::Unreadable));
                if inventory.bindings.is_empty() {
                    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                        out.bindings.insert(stem.to_string());
                    }
                } else {
                    out.bindings.extend(inventory.bindings);
                }
                if let Some(reason) = inventory.failure {
                    out.degraded.push((path, reason));
                }
            }
            "rds" => {
                if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                    out.bindings.insert(stem.to_string());
                }
            }
            "r" => sources.push(path),
            _ => {}
        }
    }
    visit_r_sources(
        root,
        sources,
        files,
        |relative| relative.parent() == Some(Path::new("data")),
        |file| out.bindings.extend(top_level_assignments(file)),
    );
    out
}

/// Per-file `load()` resolution result. `per_span` maps each `load()`
/// call's start span to the bindings it introduces; `degraded` lists any
/// target workspaces whose inventories were unavailable.
struct LoadedInventory {
    per_span: HashMap<usize, HashSet<String>>,
    degraded: Vec<(PathBuf, InventoryFailure)>,
}

fn loaded_serialized_bindings(
    file: &SourceFile,
    package_root: &Path,
    attached_packages: &HashSet<String>,
    user_stubs: &std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
    max_serialized_bytes: u64,
) -> LoadedInventory {
    fn resolve_path(
        expr: &Expr,
        file: &SourceFile,
        package_root: &Path,
        attached_packages: &HashSet<String>,
        user_stubs: &std::collections::BTreeMap<String, ry_typeshed::Typeshed>,
    ) -> Option<PathBuf> {
        let (path, source_relative_only) = match expr {
            Expr::String(path, _) => (path, false),
            Expr::Call { func, args, .. } => {
                let Expr::Ident { name, .. } = func.as_ref() else {
                    return None;
                };
                let signature = if let Some((package, function)) = name.rsplit_once("::") {
                    let package = package.trim_end_matches(':');
                    ry_typeshed::package_function(user_stubs, package, function)
                } else {
                    attached_packages.iter().find_map(|package| {
                        ry_typeshed::package_function(user_stubs, package, name)
                            .filter(|signature| signature.source_relative_path_arg.is_some())
                    })
                }?;
                let index = signature.source_relative_path_arg?;
                let Expr::String(path, _) = &args.get(index)?.value else {
                    return None;
                };
                (path, true)
            }
            _ => return None,
        };
        let raw = PathBuf::from(path);
        if raw.is_absolute() {
            return Some(raw);
        }
        let file_parent = Path::new(&file.path).parent().unwrap_or(package_root);
        let beside_file = file_parent.join(&raw);
        if beside_file.is_file() {
            Some(beside_file)
        } else if source_relative_only {
            None
        } else {
            Some(package_root.join(raw))
        }
    }
    let mut out = LoadedInventory {
        per_span: HashMap::new(),
        degraded: Vec::new(),
    };
    for statement in &file.stmts {
        let Stmt::Expr(Expr::Call {
            func, args, span, ..
        }) = statement
        else {
            continue;
        };
        if !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "load") {
            continue;
        }
        if let Some(path) = args.first().and_then(|argument| {
            resolve_path(
                &argument.value,
                file,
                package_root,
                attached_packages,
                user_stubs,
            )
        }) {
            let inventory = serialized_inventory(&path, max_serialized_bytes)
                .unwrap_or_else(|| serialized::unavailable(InventoryFailure::Unreadable));
            if let Some(reason) = inventory.failure {
                out.degraded.push((path, reason));
            }
            out.per_span.insert(span.start, inventory.bindings);
        }
    }
    out
}

/// Parse an R NAMESPACE file with the regular R parser. This handles quoted
/// names, comments, and multiline directives without a second parser.
fn read_namespace(path: &Path, overlays: &MetadataOverlays) -> NamespaceMetadata {
    let overlaid = overlays.get(path);
    let has_namespace_file = overlaid.is_some() || path.is_file();
    let mut metadata = parse_namespace(path, overlaid.map(String::as_str));
    metadata.has_namespace_file = has_namespace_file;
    metadata
}

fn parse_namespace(path: &Path, overlay: Option<&str>) -> NamespaceMetadata {
    let failed = || NamespaceMetadata {
        dynamic_exports: true,
        ..NamespaceMetadata::default()
    };
    let src = match overlay {
        Some(text) => text.to_owned(),
        None => {
            let Ok(src) = read_r_source(path) else {
                return failed();
            };
            src
        }
    };
    if let Some(metadata) = packages::parse_namespace_fast(&src) {
        return metadata;
    }
    let Ok(mut parser) = ry_core::RParser::new() else {
        return failed();
    };
    let Ok(file) = parser.parse(&path.to_string_lossy(), &src) else {
        return failed();
    };
    packages::namespace_metadata(&file)
}

/// Hermetic mode: resolve nothing from the machine's R installation.
/// The ecosystem regression harness sets this so committed snapshots
/// do not depend on which packages happen to be installed locally.
fn installed_libraries_disabled() -> bool {
    std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Auto-discover `.uvr/library` when `uvr.toml` or `uvr.lock` sits at
/// the project root (#812), `rv/library` when `rproject.toml` or
/// `rv.lock` sits at the project root (#1032), and nearby `renv/library` roots.
fn project_library_roots(start: &Path) -> Vec<LibraryRoot> {
    ProjectLibraryKind::ALL
        .into_iter()
        .filter_map(|kind| start.ancestors().find_map(|dir| kind.library_root(dir)))
        .collect()
}

fn ambient_library_roots() -> Vec<LibraryRoot> {
    let mut roots = Vec::new();
    for key in ["R_LIBS", "R_LIBS_USER", "R_LIBS_SITE"] {
        if let Some(value) = std::env::var_os(key) {
            roots.extend(std::env::split_paths(&value).filter_map(library_root_from_env_path));
        }
    }
    if let Some(r_home) = std::env::var_os("R_HOME") {
        roots.push(LibraryRoot::exact(PathBuf::from(r_home).join("library")));
    }
    // Prefer the active R binary on PATH (including rig-managed shims) and
    // rig's current symlink ahead of fixed system paths so `current_r_minor_version`
    // matches the active R installation (#929).
    for lib in active_r_library_from_path() {
        roots.push(LibraryRoot::exact(lib));
    }
    for path in [
        "/opt/R/current/lib/R/library",
        "/usr/local/lib/R/site-library",
        "/usr/local/lib64/R/site-library",
        "/usr/lib/R/site-library",
        "/usr/lib/R/library",
        "/usr/lib64/R/site-library",
        "/usr/lib64/R/library",
    ] {
        roots.push(LibraryRoot::exact(path));
    }
    roots.push(LibraryRoot::version_scoped(
        "/Library/Frameworks/R.framework/Versions",
        3,
    ));
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        roots.push(LibraryRoot::version_scoped(home.join("R"), 2));
        roots.push(LibraryRoot::version_scoped(home.join("Library/R"), 4));
    }
    for key in ["LOCALAPPDATA", "APPDATA"] {
        if let Some(root) = std::env::var_os(key) {
            roots.push(LibraryRoot::version_scoped(
                PathBuf::from(root).join("R/win-library"),
                2,
            ));
        }
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        roots.push(LibraryRoot::version_scoped(
            PathBuf::from(profile).join("Documents/R/win-library"),
            2,
        ));
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(program_files) = std::env::var_os(key) {
            roots.push(LibraryRoot::version_scoped(
                PathBuf::from(program_files).join("R"),
                2,
            ));
        }
    }
    dedup_library_roots(&mut roots);
    roots
}

fn dedup_library_roots(roots: &mut Vec<LibraryRoot>) {
    let mut seen = HashSet::new();
    roots.retain(|root| seen.insert((root.path.clone(), root.max_depth, root.strict_version)));
}

/// Candidate R library roots that can be inspected without starting R.
/// The depth is only for layouts whose version/platform directories sit
/// between the root and the package directory.
fn r_library_roots(all_paths: &[PathBuf]) -> Vec<LibraryRoot> {
    if installed_libraries_disabled() {
        return Vec::new();
    }
    let mut roots = Vec::new();
    // Project library probes walk each file's ancestor directories; files in
    // one directory share the walk, so probe each distinct directory once.
    let mut seen_parents: HashSet<&Path> = HashSet::new();
    for path in all_paths {
        let start = if path.is_dir() {
            path.as_path()
        } else if let Some(parent) = path.parent() {
            parent
        } else {
            continue;
        };
        if !seen_parents.insert(start) {
            continue;
        }
        roots.extend(project_library_roots(start));
    }
    roots.extend(ambient_library_roots());
    dedup_library_roots(&mut roots);
    roots
}

fn active_r_library_from_path() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Some(path_var) = std::env::var_os("PATH") else {
        return found;
    };
    #[cfg(windows)]
    let binary_names = ["R.exe", "Rscript.exe"];
    #[cfg(not(windows))]
    let binary_names = ["R", "Rscript"];
    for dir in std::env::split_paths(&path_var) {
        for bin in binary_names {
            let candidate = dir.join(bin);
            if !candidate.is_file() {
                continue;
            }
            let resolved = ry_config::canonical_path(&candidate).unwrap_or(candidate);
            if let Some(bin_dir) = resolved.parent() {
                let mut prefixes = Vec::new();
                if let Some(parent) = bin_dir.parent() {
                    prefixes.push(parent);
                    if let Some(grandparent) = parent.parent() {
                        prefixes.push(grandparent);
                    }
                }
                for prefix in prefixes {
                    for rel in [
                        "lib/R/library",
                        "lib64/R/library",
                        "library",
                        "Resources/library",
                    ] {
                        let lib = prefix.join(rel);
                        if lib.join("base").join("DESCRIPTION").is_file() {
                            found.push(lib);
                            return found;
                        }
                    }
                }
            }
            return found;
        }
    }
    found
}

fn library_root_from_env_path(path: PathBuf) -> Option<LibraryRoot> {
    let raw = path.to_string_lossy();
    let expanded = if raw == "~" {
        user_home()?
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        user_home()?.join(rest)
    } else {
        path
    };

    let rendered = expanded.to_string_lossy();
    if let Some(placeholder) = rendered.find('%') {
        let prefix = rendered[..placeholder].trim_end_matches(['/', '\\']);
        if prefix.is_empty() {
            None
        } else {
            Some(LibraryRoot::nested(prefix, 3))
        }
    } else {
        Some(LibraryRoot::exact(expanded))
    }
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn is_valid_package_name(package: &str) -> bool {
    !package.is_empty()
        && package != "."
        && package != ".."
        && !package
            .chars()
            .any(|c| matches!(c, '/' | '\\') || c == std::path::MAIN_SEPARATOR)
}

fn find_package_namespace(
    root: &Path,
    package: &str,
    depth: usize,
    preferred_version: Option<&str>,
    strict_version: bool,
) -> Option<PathBuf> {
    if !is_valid_package_name(package) {
        return None;
    }
    let direct = root.join(package).join("NAMESPACE");
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(root).ok()?;
    let mut directories: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            if !strict_version {
                return true;
            }
            let Some(active) = preferred_version else {
                return true;
            };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // Under version-scoped user/system library trees (`~/R/.../4.5`,
            // `~/R/.../4.6`), skip sibling R version directories that do not
            // match the active R minor version (#929).
            !looks_like_r_version_dir(name) || directory_matches_r_version(name, active)
        })
        .collect();
    directories.sort_by(|a, b| {
        let a_name = a.file_name().and_then(|name| name.to_str()).unwrap_or("");
        let b_name = b.file_name().and_then(|name| name.to_str()).unwrap_or("");
        let a_preferred =
            preferred_version.is_some_and(|version| directory_matches_r_version(a_name, version));
        let b_preferred =
            preferred_version.is_some_and(|version| directory_matches_r_version(b_name, version));
        b_preferred
            .cmp(&a_preferred)
            .then_with(|| b_name.cmp(a_name))
    });
    for path in directories {
        if path.is_dir()
            && let Some(found) =
                find_package_namespace(&path, package, depth - 1, preferred_version, strict_version)
        {
            return Some(found);
        }
    }
    None
}

fn looks_like_r_version_dir(directory: &str) -> bool {
    let candidate = directory.trim_prefix("R-");
    let mut parts = candidate.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor_rest) = parts.next() else {
        return false;
    };
    if major.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let minor = minor_rest.split(['.', '-', '_']).next().unwrap_or("");
    !minor.is_empty() && minor.bytes().all(|b| b.is_ascii_digit())
}

fn directory_matches_r_version(directory: &str, minor_version: &str) -> bool {
    let candidate = directory.trim_prefix("R-");
    candidate == minor_version
        || candidate.strip_prefix(minor_version).is_some_and(|suffix| {
            suffix.starts_with('.') || suffix.starts_with('-') || suffix.starts_with('_')
        })
}

fn read_description_version(package_dir: &Path) -> Option<String> {
    let description = std::fs::read_to_string(package_dir.join("DESCRIPTION")).ok()?;
    description_field(&description, "Version")
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// The trimmed value of a one-line `name:` field in a DESCRIPTION file.
fn description_field<'a>(description: &'a str, name: &str) -> Option<&'a str> {
    description.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(str::trim)
    })
}

/// Candidate `NAMESPACE` locations for one package name in exact
/// [`find_package_namespace`] precedence order.
enum PackageCandidates {
    /// Already verified `.../pkg/NAMESPACE` file path.
    Verified(PathBuf),
    /// Candidate `.../pkg` directory whose `NAMESPACE` file has not been
    /// stat'd yet; checked lazily on lookup so uninstalled/unqueried packages
    /// cost zero stat syscalls.
    Unverified(PathBuf),
    /// Precedence-ordered candidates (`(path, verified)`), never retaining
    /// entries after the first verified match.
    Multiple(Vec<(PathBuf, bool)>),
}

impl PackageCandidates {
    fn push(&mut self, path: PathBuf, verified: bool) {
        match self {
            Self::Verified(_) => {}
            Self::Unverified(first) => {
                let first = std::mem::take(first);
                *self = Self::Multiple(vec![(first, false), (path, verified)]);
            }
            Self::Multiple(list) => {
                if list.last().is_some_and(|&(_, v)| v) {
                    return;
                }
                list.push((path, verified));
            }
        }
    }

    fn resolve(&self) -> Option<PathBuf> {
        match self {
            Self::Verified(ns) => Some(ns.clone()),
            Self::Unverified(dir) => {
                let ns = dir.join("NAMESPACE");
                ns.is_file().then_some(ns)
            }
            Self::Multiple(list) => {
                for (path, verified) in list {
                    if *verified {
                        return Some(path.clone());
                    }
                    let ns = path.join("NAMESPACE");
                    if ns.is_file() {
                        return Some(ns);
                    }
                }
                None
            }
        }
    }
}

/// Per-scope index of installed R packages built by scanning each
/// [`LibraryRoot`] directory tree once in exact [`find_package_namespace`]
/// precedence order (root order, direct children before deeper subdirs,
/// preferred R minor version first, then reverse lexicographical directory
/// order, honoring `strict_version`).
struct LibraryIndex {
    packages: HashMap<String, PackageCandidates>,
}

impl LibraryIndex {
    fn build(roots: &[LibraryRoot], preferred_version: Option<&str>) -> Self {
        let mut packages = HashMap::new();
        for root in roots {
            Self::index_dir(
                &root.path,
                root.max_depth,
                preferred_version,
                root.strict_version,
                &mut packages,
            );
        }
        Self { packages }
    }

    fn record(
        packages: &mut HashMap<String, PackageCandidates>,
        name: String,
        path: PathBuf,
        verified: bool,
    ) {
        match packages.entry(name) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(if verified {
                    PackageCandidates::Verified(path)
                } else {
                    PackageCandidates::Unverified(path)
                });
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                slot.get_mut().push(path, verified);
            }
        }
    }

    fn index_dir(
        dir: &Path,
        depth: usize,
        preferred_version: Option<&str>,
        strict_version: bool,
        packages: &mut HashMap<String, PackageCandidates>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        if depth == 0 {
            for entry in entries.flatten() {
                let is_dir = match entry.file_type() {
                    Ok(ft) if ft.is_dir() => true,
                    Ok(ft) if ft.is_symlink() => entry.path().is_dir(),
                    Ok(_) => false,
                    Err(_) => entry.path().is_dir(),
                };
                if !is_dir {
                    continue;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                Self::record(packages, name, entry.path(), false);
            }
            return;
        }

        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_dir() => true,
                Ok(ft) if ft.is_symlink() => path.is_dir(),
                Ok(_) => false,
                Err(_) => path.is_dir(),
            };
            if !is_dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // Direct `<dir>/<pkg>/NAMESPACE` matches take precedence over
            // deeper subdirectories regardless of `strict_version`, mirroring
            // `find_package_namespace`. Installed package directories never
            // serve as nested R library roots, so avoid recursing into them.
            let ns = path.join("NAMESPACE");
            if ns.is_file() {
                Self::record(packages, name, ns, true);
                continue;
            }
            if strict_version
                && let Some(active) = preferred_version
                && looks_like_r_version_dir(&name)
                && !directory_matches_r_version(&name, active)
            {
                continue;
            }
            subdirs.push((path, name));
        }
        subdirs.sort_by(|(_, a_name), (_, b_name)| {
            let a_preferred = preferred_version
                .is_some_and(|version| directory_matches_r_version(a_name, version));
            let b_preferred = preferred_version
                .is_some_and(|version| directory_matches_r_version(b_name, version));
            b_preferred
                .cmp(&a_preferred)
                .then_with(|| b_name.cmp(a_name))
        });
        for (path, _) in subdirs {
            Self::index_dir(
                &path,
                depth - 1,
                preferred_version,
                strict_version,
                packages,
            );
        }
    }

    fn find_package_namespace(&self, package: &str) -> Option<PathBuf> {
        if !is_valid_package_name(package) {
            return None;
        }
        self.packages.get(package)?.resolve()
    }
}

fn installed_package_info_from_index(
    package: &str,
    index: &LibraryIndex,
) -> (HashSet<String>, Option<ResolvedPackage>) {
    let Some(namespace) = index.find_package_namespace(package) else {
        return (HashSet::new(), None);
    };
    let exports = read_namespace(&namespace, &MetadataOverlays::new()).exports;
    let resolved = namespace.parent().and_then(|pkg_dir| {
        let library = pkg_dir.parent()?.to_path_buf();
        let version = read_description_version(pkg_dir);
        Some(ResolvedPackage {
            name: package.to_string(),
            version,
            library,
        })
    });
    (exports, resolved)
}

#[cfg(test)]
fn installed_package_info(
    package: &str,
    roots: &[LibraryRoot],
    preferred_version: Option<&str>,
) -> (HashSet<String>, Option<ResolvedPackage>) {
    let index = LibraryIndex::build(roots, preferred_version);
    installed_package_info_from_index(package, &index)
}

/// Every embedded stub package installed in `index` at a release whose
/// major or minor version differs from the audited one, keyed by package.
/// A package with a user stub, one installed with `Priority: base` (it
/// moves with R itself), or one whose installed or audited version cannot
/// be read is never listed.
fn stub_drift_from_index(
    index: &LibraryIndex,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> BTreeMap<String, StubDrift> {
    let mut drift = BTreeMap::new();
    for package in ry_typeshed::known_packages() {
        if user_stubs.contains_key(package) {
            continue;
        }
        let Some(audited) = ry_typeshed::audited_version(package) else {
            continue;
        };
        let Some(package_dir) = index
            .find_package_namespace(package)
            .and_then(|namespace| namespace.parent().map(Path::to_path_buf))
        else {
            continue;
        };
        let Ok(description) = std::fs::read_to_string(package_dir.join("DESCRIPTION")) else {
            continue;
        };
        let field = |name| description_field(&description, name);
        if field("Priority") == Some("base") {
            continue;
        }
        let Some(installed) = field("Version").filter(|version| !version.is_empty()) else {
            continue;
        };
        let (Some(level), Some(library)) = (
            ry_typeshed::drift_level(audited, installed),
            package_dir.parent(),
        ) else {
            continue;
        };
        drift.insert(
            package.to_string(),
            StubDrift {
                package: package.to_string(),
                installed: installed.to_string(),
                audited,
                level,
                library: library.to_path_buf(),
            },
        );
    }
    drift
}

fn stub_drift(
    roots: &[LibraryRoot],
    preferred_version: Option<&str>,
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> BTreeMap<String, StubDrift> {
    if roots.is_empty() {
        return BTreeMap::new();
    }
    let index = LibraryIndex::build(roots, preferred_version);
    stub_drift_from_index(&index, user_stubs)
}

/// [`stub_drift`] over the R libraries visible from `paths`, for
/// `ry explain typeshed`: every drift, whatever the threshold.
pub fn stub_drift_for_paths(
    paths: &[PathBuf],
    user_stubs: &BTreeMap<String, ry_typeshed::Typeshed>,
) -> Vec<StubDrift> {
    let roots = r_library_roots(paths);
    let preferred_version = current_r_minor_version(&roots);
    stub_drift(&roots, preferred_version.as_deref(), user_stubs)
        .into_values()
        .collect()
}

/// Resolve the active R library environment and package versions for a set of
/// workspace paths and referenced package names (#812).
pub fn resolve_environment(all_paths: &[PathBuf], packages: &[String]) -> ResolvedEnvironment {
    let roots = r_library_roots(all_paths);
    let active_r_version = current_r_full_version(&roots);
    let preferred_version = active_r_version.as_deref().and_then(minor_version_of);
    let library_roots: Vec<PathBuf> = roots
        .iter()
        .filter(|root| root.path.is_dir())
        .map(|root| root.path.clone())
        .collect();
    let index =
        (!packages.is_empty()).then(|| LibraryIndex::build(&roots, preferred_version.as_deref()));
    let mut resolved = Vec::new();
    let mut seen = BTreeSet::new();
    for package in packages {
        if !seen.insert(package.clone()) {
            continue;
        }
        if let Some(index) = &index
            && let (_, Some(info)) = installed_package_info_from_index(package, index)
        {
            resolved.push(info);
        }
    }
    resolved.sort_by(|a, b| a.name.cmp(&b.name));
    ResolvedEnvironment {
        active_r_version,
        library_roots,
        packages: resolved,
    }
}

/// Literal installed exports visible to a source file through the library
/// root order used for ordinary package context. `None` means no readable
/// NAMESPACE, or one whose `exportPattern()` the literal set cannot describe.
/// Even a set does not prove that a package has no other dynamic exports.
pub fn installed_exports_for_file(package: &str, file: &Path) -> Option<HashSet<String>> {
    let roots = r_library_roots(&[file.to_path_buf()]);
    let preferred_version = current_r_minor_version(&roots);
    roots
        .iter()
        .find_map(|root| {
            find_package_namespace(
                &root.path,
                package,
                root.max_depth,
                preferred_version.as_deref(),
                root.strict_version,
            )
        })
        .map(|namespace| read_namespace(&namespace, &MetadataOverlays::new()))
        .filter(|metadata| {
            metadata.has_namespace_file && !metadata.export_patterns && !metadata.dynamic_exports
        })
        .map(|metadata| metadata.exports)
}

fn minor_version_of(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    Some(format!("{}.{}", parts.next()?, parts.next()?))
}

fn current_r_full_version(roots: &[LibraryRoot]) -> Option<String> {
    let namespace = roots
        .iter()
        .find_map(|root| find_package_namespace(&root.path, "base", root.max_depth, None, false))?;
    read_description_version(namespace.parent()?)
}

fn current_r_minor_version(roots: &[LibraryRoot]) -> Option<String> {
    let version = current_r_full_version(roots)?;
    minor_version_of(&version)
}

#[cfg(test)]
mod dynamic_binding_tests {
    use super::*;

    fn collect_from(src: &str) -> SourceBindings {
        let mut parser = ry_core::RParser::new().unwrap();
        let file = parser.parse("dynamic_binding_test.R", src).unwrap();
        let mut found = SourceBindings::default();
        collect_dynamic_bindings_stmts(&file.stmts, &mut found);
        found
    }

    fn assert_exact(src: &str, expected: &[&str]) {
        let found = collect_from(src).bindings;
        let expected: HashSet<String> = expected.iter().map(|name| name.to_string()).collect();
        assert_eq!(found, expected, "bindings from `{src}`");
    }

    /// A bare two-argument `assign("x", v)` targets the package namespace
    /// only at the file top level (`fn_depth == 0`; braced blocks do not
    /// count). Inside a function body the same call binds in that call's
    /// execution environment and records nothing.
    #[test]
    fn bare_assign_records_only_at_top_level() {
        assert_exact("assign(\"top\", value)", &["top"]);
        assert_exact("{ assign(\"in_block\", value) }", &["in_block"]);
        assert_exact(
            "on_load <- function() assign(\"nested\", value)
assign(\"top\", value)",
            &["top"],
        );
    }

    /// Only `assign` has the top-level bare arm: bare
    /// `makeActiveBinding`/`delayedAssign` record nothing even at the
    /// file top level.
    #[test]
    fn bare_make_active_binding_and_delayed_assign_never_record() {
        assert_exact(
            "makeActiveBinding(\"active\", getter)
delayedAssign(\"later\", value)",
            &[],
        );
    }

    /// A named `envir`/`env`/`assign.env` argument records at any depth,
    /// whatever the environment expression is -- `asNamespace(...)`,
    /// `globalenv()`, or a namespace variable threaded through an
    /// `.onLoad` helper.
    #[test]
    fn named_environment_argument_records_inside_function_bodies() {
        assert_exact(
            "on_load <- function(libname, pkgname) {
  assign(\"ns_var\", 1, envir = asNamespace(\"pkg\"))
  assign(\"global_var\", 1, envir = globalenv())
  assign(\"env_alias\", 1, env = ns)
  makeActiveBinding(\"active\", getter, assign.env = ns)
}
",
            &["ns_var", "global_var", "env_alias", "active"],
        );
    }

    /// The environment passed positionally -- third argument of
    /// `assign`/`makeActiveBinding`, fourth of `delayedAssign` -- also
    /// records inside function bodies, matching `.onLoad` helpers that
    /// thread the namespace through positionally.
    #[test]
    fn positional_environment_argument_records_inside_function_bodies() {
        assert_exact(
            "on_load <- function(libname, pkgname) {
  assign(\"positional\", 1, ns)
  makeActiveBinding(\"lazy_active\", getter, ns)
  delayedAssign(\"lazy_later\", value, NULL, ns)
}
",
            &["positional", "lazy_active", "lazy_later"],
        );
    }

    /// A named third argument that is not an environment alias
    /// (`inherits = TRUE`) leaves the call bare for depth purposes:
    /// ignored inside a function body, recorded at the file top level by
    /// the `assign`-only arm.
    #[test]
    fn named_non_environment_argument_stays_depth_gated() {
        assert_exact("f <- function() assign(\"flag\", 1, inherits = TRUE)", &[]);
        assert_exact("assign(\"flag\", 1, inherits = TRUE)", &["flag"]);
    }

    /// Only a literal string target is statically knowable. An
    /// identifier target computes the binding name at runtime and
    /// records nothing -- even at the top level with an explicit
    /// environment, so an unknown dynamic name cannot mask an unresolved
    /// variable.
    #[test]
    fn non_literal_target_names_record_nothing() {
        assert_exact("assign(name_var, value)", &[]);
        assert_exact("assign(name_var, value, envir = ns)", &[]);
        assert_exact("f <- function() assign(name_var, value, envir = ns)", &[]);
    }

    /// `.Call(ffi_enquo, ...)` proves `ffi_enquo` names a native routine
    /// rather than a variable (rlang later passes the same symbol as an
    /// ordinary value). Every FFI primitive records its first argument
    /// when it is an unnamed symbol; a string entry point or a named
    /// first argument is not a symbol witness.
    #[test]
    fn ffi_primitives_record_unnamed_symbol_first_arguments() {
        assert_eq!(
            collect_from(".Call(ffi_enquo, quote(arg))").native_symbols,
            HashSet::from(["ffi_enquo".to_string()])
        );
        assert_eq!(
            collect_from(".External2(entry, x)").native_symbols,
            HashSet::from(["entry".to_string()])
        );
        assert!(
            collect_from(".Call(\"as_string\", x)")
                .native_symbols
                .is_empty()
        );
        assert!(
            collect_from(".Call(name = ffi_enquo, x)")
                .native_symbols
                .is_empty()
        );
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn source_decoding_is_shared_and_read_errors_remain_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.R");
        for bytes in ["café <- 1\n".as_bytes(), b"caf\xe9 <- 1\n"] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(read_r_source(&path).unwrap(), "café <- 1\n");
        }
        assert!(read_r_source(&dir.path().join("missing.R")).is_err());
    }

    #[test]
    fn valid_utf8_source_decodes_without_invalid_spans() {
        let decoded = decode_r_source("café <- 1\n".as_bytes());
        assert_eq!(decoded.text, "café <- 1\n");
        assert!(
            decoded.invalid_utf8.is_empty(),
            "{:?}",
            decoded.invalid_utf8
        );
    }

    /// Spans land in decoded-text coordinates: a Latin-1 byte above 0x7F
    /// becomes one char but re-encodes as two UTF-8 bytes, so the span
    /// must track the growing string, not the original byte offsets.
    #[test]
    fn invalid_sequences_are_spanned_in_decoded_text_coordinates() {
        let decoded = decode_r_source(b"caf\xe9 au lait");
        assert_eq!(decoded.text, "café au lait");
        // c=0 a=1 f=2, then `é` occupies decoded bytes 3..5.
        assert_eq!(decoded.invalid_utf8, vec![Span::new(3, 5, 0, 3)]);

        // Adjacent Latin-1 high bytes are separate invalid sequences and
        // both are reported; a CP1252 smart quote (0x93) lands the same
        // way as any other single invalid byte.
        let decoded = decode_r_source(b"a\xe9b\xfc");
        assert_eq!(decoded.text, "aébü");
        assert_eq!(
            decoded.invalid_utf8,
            vec![Span::new(1, 3, 0, 1), Span::new(4, 6, 0, 4)]
        );
    }

    #[test]
    fn invalid_sequence_on_a_later_line_carries_that_lines_row_and_column() {
        let decoded = decode_r_source(b"ok\nval <- \"caf\xe9\"\n");
        assert_eq!(decoded.text, "ok\nval <- \"café\"\n");
        // Line 1 (0-indexed); `é` sits after 11 bytes of that line.
        assert_eq!(decoded.invalid_utf8, vec![Span::new(14, 16, 1, 11)]);
    }

    /// A truncated multibyte sequence at end of input has no
    /// `error_len`; its span runs to the end of the file.
    #[test]
    fn truncated_sequence_at_end_of_file_spans_to_the_end() {
        let decoded = decode_r_source(b"x\xf0\x9f");
        assert_eq!(decoded.text, "x\u{f0}\u{9f}");
        assert_eq!(decoded.invalid_utf8, vec![Span::new(1, 5, 0, 1)]);
    }

    /// A file that mixes valid UTF-8 with invalid bytes keeps its valid
    /// multibyte sequences intact while the invalid ones are spanned.
    #[test]
    fn valid_multibyte_sequences_among_invalid_bytes_pass_through() {
        let decoded = decode_r_source(b"a\xc3\xa9\xe9b");
        assert_eq!(decoded.text, "aééb");
        // The valid `é` (2 bytes) passes through; only the lone 0xe9 is
        // spanned, at decoded offset 3..5.
        assert_eq!(decoded.invalid_utf8, vec![Span::new(3, 5, 0, 3)]);
    }

    #[test]
    fn read_r_source_decoded_round_trips_disk_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latin1.R");
        std::fs::write(&path, b"s <- \"caf\xe9\"\n").unwrap();
        let decoded = read_r_source_decoded(&path).unwrap();
        assert_eq!(decoded.text, "s <- \"café\"\n");
        assert_eq!(decoded.invalid_utf8, vec![Span::new(9, 11, 0, 9)]);
        assert!(!decoded.leading_bom);
        assert!(read_r_source_decoded(&dir.path().join("missing.R")).is_err());
    }

    // ---- leading UTF-8 BOM detection ----

    /// The BOM is valid UTF-8, so the text keeps it (as U+FEFF) and no
    /// invalid span is recorded: only the flag reports it, because R
    /// rejects the file with "unexpected input" at 1:1 rather than as an
    /// encoding error.
    #[test]
    fn leading_bom_flags_valid_utf8_source_without_spans() {
        let decoded = decode_r_source(b"\xef\xbb\xbfx <- 1\n");
        assert_eq!(decoded.text, "\u{feff}x <- 1\n");
        assert!(decoded.invalid_utf8.is_empty());
        assert!(decoded.leading_bom);
    }

    /// A file that starts with a BOM and also carries invalid bytes
    /// later reports both findings: the text is still transcoded and
    /// spanned, and the flag is independent of that path.
    #[test]
    fn leading_bom_survives_the_latin1_transcode_path() {
        let decoded = decode_r_source(b"\xef\xbb\xbfs <- \"caf\xe9\"\n");
        assert_eq!(decoded.text, "\u{feff}s <- \"café\"\n");
        assert_eq!(decoded.invalid_utf8, vec![Span::new(12, 14, 0, 12)]);
        assert!(decoded.leading_bom);
    }

    /// Position is what makes a BOM a BOM: the same U+FEFF character
    /// anywhere else in the file is an ordinary character R's parser
    /// accepts, so no flag fires (inside a comment or a string).
    #[test]
    fn bom_character_after_the_first_byte_does_not_flag() {
        for bytes in [
            &b"x <- 1 # \xef\xbb\xbf comment"[..],
            &b"s <- \"\xef\xbb\xbf\"\n"[..],
        ] {
            let decoded = decode_r_source(bytes);
            assert!(!decoded.leading_bom, "{:?}", decoded.text);
        }
        // A second BOM after a leading one is an ordinary character; the
        // file still flags once for the first.
        let decoded = decode_r_source(b"\xef\xbb\xbf\xef\xbb\xbfx <- 1\n");
        assert_eq!(decoded.text, "\u{feff}\u{feff}x <- 1\n");
        assert!(decoded.leading_bom);
        assert!(decoded.invalid_utf8.is_empty());
    }

    #[test]
    fn bom_only_file_flags() {
        let decoded = decode_r_source(b"\xef\xbb\xbf");
        assert_eq!(decoded.text, "\u{feff}");
        assert!(decoded.leading_bom);
        assert!(decoded.invalid_utf8.is_empty());
    }

    #[test]
    fn read_r_source_decoded_flags_a_bom_disk_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bom.R");
        std::fs::write(&path, b"\xef\xbb\xbfx <- 1\n").unwrap();
        let decoded = read_r_source_decoded(&path).unwrap();
        assert_eq!(decoded.text, "\u{feff}x <- 1\n");
        assert!(decoded.leading_bom);
        // The plain reader keeps its contract: same text, no flag.
        assert_eq!(read_r_source(&path).unwrap(), "\u{feff}x <- 1\n");
    }
}

#[cfg(test)]
mod s3_binding_provenance_tests {
    use super::*;

    #[test]
    fn registration_keeps_method_metadata_without_creating_generic_bindings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("R")).unwrap();
        std::fs::write(
            dir.path().join("DESCRIPTION"),
            "Package: fixture\nVersion: 0.0.0\n",
        )
        .unwrap();
        let path = dir.path().join("R/code.R");
        for (namespace, source, expected_binding) in [
            (
                "S3method(\"+\", foo)\nS3method(custom, foo)\n",
                "x <- 1L",
                false,
            ),
            (
                "S3method(\"+\", foo)\nimportFrom(otherpkg, \"+\")\n",
                "x <- 1L",
                true,
            ),
            (
                "S3method(\"+\", foo)\n",
                "assign('+', function(...) 1L, envir = environment())",
                true,
            ),
        ] {
            std::fs::write(dir.path().join("NAMESPACE"), namespace).unwrap();
            std::fs::write(&path, source).unwrap();
            let path = path.to_str().unwrap();
            let file = ry_core::RParser::new()
                .unwrap()
                .parse(path, source)
                .unwrap();
            let context = resolve_workspace_context(
                dir.path(),
                &ry_config::Config::default(),
                vec![&file],
                &Default::default(),
            )
            .unwrap();
            assert_eq!(
                context.external_bindings[path].contains("+"),
                expected_binding
            );
            assert!(!context.external_bindings[path].contains("custom"));
            assert!(context.s3_methods[path].contains(&("+".into(), "foo".into())));
            if namespace.contains("importFrom") {
                assert_eq!(context.imported_bindings[path]["+"], "otherpkg");
            }
        }
    }
}

#[cfg(test)]
mod package_grouping_tests {
    use super::*;

    fn package_dir(parent: &Path, name: &str) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join("R")).unwrap();
        std::fs::write(
            root.join("DESCRIPTION"),
            format!("Package: {name}\nVersion: 0.0.1\n"),
        )
        .unwrap();
        ry_config::canonical_path(&root).unwrap()
    }

    /// Files group by nearest `DESCRIPTION` ancestor: each package's
    /// files land in their own group (indices ascending), and plain
    /// scripts share the `None` group.
    #[test]
    fn files_group_by_nearest_description_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_a = package_dir(dir.path(), "pkgA");
        let pkg_b = package_dir(dir.path(), "pkgB");
        let a_file = pkg_a.join("R").join("a.R");
        let b_file = pkg_b.join("R").join("b.R");
        let script = dir.path().join("s.R");
        for path in [&a_file, &b_file, &script] {
            std::fs::write(path, "x <- 1L\n").unwrap();
        }
        let paths = [
            a_file.to_string_lossy().into_owned(),
            b_file.to_string_lossy().into_owned(),
            script.to_string_lossy().into_owned(),
        ];
        let groups = group_by_package_root(paths.iter().map(String::as_str));
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[&Some(pkg_a)], vec![0]);
        assert_eq!(groups[&Some(pkg_b)], vec![1]);
        assert_eq!(groups[&None], vec![2]);
    }

    /// Directory inputs resolve from the directory itself and are keyed
    /// by it: sibling package directories must never share a cache slot
    /// through their common parent.
    #[test]
    fn directory_inputs_are_keyed_by_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_a = package_dir(dir.path(), "pkgA");
        let pkg_b = package_dir(dir.path(), "pkgB");
        let paths = [
            pkg_a.to_string_lossy().into_owned(),
            pkg_b.to_string_lossy().into_owned(),
        ];
        let groups = group_by_package_root(paths.iter().map(String::as_str));
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[&Some(pkg_a)], vec![0]);
        assert_eq!(groups[&Some(pkg_b)], vec![1]);
    }

    /// Windows spells a resolved path over MAX_PATH (260 characters) with
    /// its verbatim `\\?\` prefix; a short root has none. The deep source
    /// must still be relative to its package (#880).
    #[test]
    fn sources_deeper_than_max_path_stay_package_relative() {
        let dir = tempfile::tempdir().unwrap();
        let root = package_dir(dir.path(), "pkg");
        let relative = Path::new("tests")
            .join("testthat")
            .join("d".repeat(120))
            .join("e".repeat(120))
            .join("test-a.R");
        let file = root.join(&relative);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "x <- 1L\n").unwrap();
        assert!(file.as_os_str().len() > 260);
        assert_eq!(enclosing_package_root(&file), Some(root.clone()));
        assert_eq!(package_relative_path(&file, &root), Some(relative));
    }

    #[test]
    fn version_scoped_user_library_skips_mismatched_r_minor_versions() {
        let dir = tempfile::tempdir().unwrap();
        let user_r = dir.path().join("R");
        let lib_45 = user_r.join("x86_64-pc-linux-gnu-library").join("4.5");
        let lib_46 = user_r.join("x86_64-pc-linux-gnu-library").join("4.6");
        std::fs::create_dir_all(lib_45.join("S7")).unwrap();
        std::fs::write(
            lib_45.join("S7").join("NAMESPACE"),
            "export(class_double)\n",
        )
        .unwrap();
        std::fs::write(
            lib_45.join("S7").join("DESCRIPTION"),
            "Package: S7\nVersion: 0.2.0\n",
        )
        .unwrap();
        std::fs::create_dir_all(lib_46.join("newpkg")).unwrap();
        std::fs::write(lib_46.join("newpkg").join("NAMESPACE"), "export(foo)\n").unwrap();
        std::fs::write(
            lib_46.join("newpkg").join("DESCRIPTION"),
            "Package: newpkg\nVersion: 1.2.3\n",
        )
        .unwrap();

        let roots = vec![LibraryRoot::version_scoped(user_r, 2)];
        // When active R is 4.6, a package installed only in 4.5 is NOT picked up (#929).
        let (s7_exports, s7_info) = installed_package_info("S7", &roots, Some("4.6"));
        assert!(s7_exports.is_empty(), "stale 4.5 S7 leaked: {s7_exports:?}");
        assert!(s7_info.is_none());

        // A package installed in 4.6 IS picked up with its library and version.
        let (new_exports, new_info) = installed_package_info("newpkg", &roots, Some("4.6"));
        assert!(new_exports.contains("foo"));
        let info = new_info.expect("newpkg resolved from 4.6");
        assert_eq!(info.version.as_deref(), Some("1.2.3"));
        assert_eq!(info.library, lib_46);

        // When active R is 4.5, S7 IS picked up from 4.5 and newpkg is skipped.
        let (s7_45, _) = installed_package_info("S7", &roots, Some("4.5"));
        assert!(s7_45.contains("class_double"));
        let (new_45, _) = installed_package_info("newpkg", &roots, Some("4.5"));
        assert!(new_45.is_empty());
    }

    #[test]
    fn uvr_library_is_auto_discovered_when_uvr_marker_is_present() {
        let dir = tempfile::tempdir().unwrap();
        let uvr_lib = dir.path().join(".uvr").join("library");
        std::fs::create_dir_all(uvr_lib.join("custompkg")).unwrap();
        std::fs::write(
            uvr_lib.join("custompkg").join("NAMESPACE"),
            "export(custom_fn)\n",
        )
        .unwrap();
        std::fs::write(
            uvr_lib.join("custompkg").join("DESCRIPTION"),
            "Package: custompkg\nVersion: 0.4.2\n",
        )
        .unwrap();
        let script = dir.path().join("R").join("analysis.R");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "library(custompkg)\ncustom_fn()\n").unwrap();

        // Without uvr.toml or uvr.lock, `.uvr/library` is not picked up.
        let roots_without_marker = r_library_roots(std::slice::from_ref(&script));
        assert!(
            !roots_without_marker.iter().any(|r| r.path == uvr_lib),
            "unexpected .uvr/library without marker"
        );

        // With `uvr.toml`, `.uvr/library` is discovered automatically (#812).
        std::fs::write(dir.path().join("uvr.toml"), "[project]\nname = \"demo\"\n").unwrap();
        let env = resolve_environment(std::slice::from_ref(&script), &["custompkg".to_string()]);
        // Only assert if RY_NO_INSTALLED_LIBRARIES is not set in the test env.
        if std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_none() {
            assert!(env.library_roots.contains(&uvr_lib));
            let resolved = env
                .packages
                .iter()
                .find(|p| p.name == "custompkg")
                .expect("custompkg resolved from .uvr/library");
            assert_eq!(resolved.version.as_deref(), Some("0.4.2"));
            assert_eq!(resolved.library, uvr_lib);
        }
    }

    #[test]
    fn rv_library_is_auto_discovered_when_rv_marker_is_present() {
        let dir = tempfile::tempdir().unwrap();
        let rv_lib = dir.path().join("rv").join("library");
        let arch_lib = rv_lib.join("4.5").join("x86_64-pc-linux-gnu");
        std::fs::create_dir_all(arch_lib.join("rvpkg")).unwrap();
        std::fs::write(arch_lib.join("rvpkg").join("NAMESPACE"), "export(rv_fn)\n").unwrap();
        std::fs::write(
            arch_lib.join("rvpkg").join("DESCRIPTION"),
            "Package: rvpkg\nVersion: 1.2.3\n",
        )
        .unwrap();
        let script = dir.path().join("R").join("analysis.R");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "library(rvpkg)\nrv_fn()\n").unwrap();

        // Without rproject.toml or rv.lock, `rv/library` is not picked up.
        // Skipped in hermetic mode, where `r_library_roots` returns no roots.
        if std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_none() {
            let roots_without_marker = r_library_roots(std::slice::from_ref(&script));
            assert!(
                !roots_without_marker.iter().any(|r| r.path == rv_lib),
                "unexpected rv/library without marker"
            );
        }

        // With `rproject.toml`, `rv/library` is discovered automatically (#1032).
        std::fs::write(
            dir.path().join("rproject.toml"),
            "[project]\nname = \"demo\"\n",
        )
        .unwrap();
        if std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_none() {
            let env = resolve_environment(std::slice::from_ref(&script), &["rvpkg".to_string()]);
            assert!(env.library_roots.contains(&rv_lib));
            let resolved = env
                .packages
                .iter()
                .find(|p| p.name == "rvpkg")
                .expect("rvpkg resolved from rv/library");
            assert_eq!(resolved.version.as_deref(), Some("1.2.3"));
            assert_eq!(resolved.library, arch_lib);
        }

        // `rv.lock` alone also triggers discovery.
        std::fs::remove_file(dir.path().join("rproject.toml")).unwrap();
        std::fs::write(dir.path().join("rv.lock"), "r_version = \"4.5\"\n").unwrap();
        if std::env::var_os("RY_NO_INSTALLED_LIBRARIES").is_none() {
            let roots_with_lock = r_library_roots(std::slice::from_ref(&script));
            assert!(roots_with_lock.iter().any(|r| r.path == rv_lib));
        }
    }

    #[test]
    fn rv_library_prefers_active_r_minor_version() {
        let dir = tempfile::tempdir().unwrap();
        let rv_lib = dir.path().join("rv").join("library");
        let lib_44 = rv_lib.join("4.4").join("x86_64-pc-linux-gnu");
        let lib_45 = rv_lib.join("4.5").join("x86_64-pc-linux-gnu");
        for (lib, version, export) in [(&lib_44, "1.0.0", "old_fn"), (&lib_45, "2.0.0", "new_fn")] {
            let pkg = lib.join("mypkg");
            std::fs::create_dir_all(&pkg).unwrap();
            std::fs::write(pkg.join("NAMESPACE"), format!("export({export})\n")).unwrap();
            std::fs::write(
                pkg.join("DESCRIPTION"),
                format!("Package: mypkg\nVersion: {version}\n"),
            )
            .unwrap();
        }
        let roots = vec![LibraryRoot::nested(rv_lib, 3)];

        let (exports_44, resolved_44) = installed_package_info("mypkg", &roots, Some("4.4"));
        assert!(exports_44.contains("old_fn"));
        assert!(!exports_44.contains("new_fn"));
        assert_eq!(resolved_44.unwrap().version.as_deref(), Some("1.0.0"));

        let (exports_45, resolved_45) = installed_package_info("mypkg", &roots, Some("4.5"));
        assert!(exports_45.contains("new_fn"));
        assert!(!exports_45.contains("old_fn"));
        assert_eq!(resolved_45.unwrap().version.as_deref(), Some("2.0.0"));

        // When host R differs from the versions installed in `rv/library`,
        // still fall back to the project library rather than dropping it.
        let (exports_46, resolved_46) = installed_package_info("mypkg", &roots, Some("4.6"));
        assert!(!exports_46.is_empty());
        assert!(resolved_46.is_some());
    }

    fn install_pkg(library: &Path, name: &str, version: &str, exports: &[&str]) {
        let dir = library.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let ns: String = exports.iter().map(|e| format!("export({e})\n")).collect();
        std::fs::write(dir.join("NAMESPACE"), ns).unwrap();
        std::fs::write(
            dir.join("DESCRIPTION"),
            format!("Package: {name}\nVersion: {version}\n"),
        )
        .unwrap();
    }

    #[test]
    fn sibling_script_projects_group_separately_from_each_other_and_loose_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let proj_renv = root.join("proj_renv");
        std::fs::create_dir_all(proj_renv.join("renv/library")).unwrap();
        let proj_rv = root.join("proj_rv");
        std::fs::create_dir_all(proj_rv.join("rv/library")).unwrap();
        std::fs::write(proj_rv.join("rproject.toml"), "[project]\nname = \"b\"\n").unwrap();
        let proj_uvr = root.join("proj_uvr");
        std::fs::create_dir_all(proj_uvr.join(".uvr/library")).unwrap();
        std::fs::write(proj_uvr.join("uvr.lock"), "version = 1\n").unwrap();

        let a1 = proj_renv.join("a1.R");
        let a2 = proj_renv.join("sub/a2.R");
        let b1 = proj_rv.join("b1.R");
        let c1 = proj_uvr.join("c1.R");
        let loose_1 = root.join("loose1.R");
        let loose_2 = root.join("misc/loose2.R");
        for path in [&a1, &a2, &b1, &c1, &loose_1, &loose_2] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x <- 1L\n").unwrap();
        }
        let paths: Vec<String> = [&a1, &a2, &b1, &c1, &loose_1, &loose_2]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let groups = group_by_package_root(paths.iter().map(String::as_str));
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[&Some(canonicalize_dir(&proj_renv))], vec![0, 1]);
        assert_eq!(groups[&Some(canonicalize_dir(&proj_rv))], vec![2]);
        assert_eq!(groups[&Some(canonicalize_dir(&proj_uvr))], vec![3]);
        assert_eq!(groups[&None], vec![4, 5]);
        assert_eq!(
            script_project_start_dir(Path::new("analysis.R")),
            Some(Path::new("."))
        );
        assert_eq!(
            script_project_start_dir(Path::new("./analysis.R")),
            Some(Path::new("."))
        );
        assert_eq!(script_project_start_dir(Path::new("")), None);
        assert_eq!(
            enclosing_script_project_root(Path::new("analysis.R")),
            enclosing_script_project_root(Path::new("./analysis.R"))
        );
        assert_eq!(enclosing_script_project_root(Path::new("")), None);
    }

    #[test]
    fn sibling_script_projects_isolate_exports_and_drift_in_grouped_and_direct_resolution() {
        if installed_libraries_disabled() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let audited_vctrs = ry_typeshed::audited_version("vctrs").unwrap();
        let major: u64 = audited_vctrs.split('.').next().unwrap().parse().unwrap();
        let drifted_vctrs = format!("{}.0.0", major + 1);

        let proj_a = root.join("proj_a");
        let lib_a = proj_a.join("renv/library/R-4.5/x86_64-pc-linux-gnu");
        install_pkg(&lib_a, "sharedpkg", "1.0.0", &["only_a"]);
        install_pkg(&lib_a, "onlyinapkg", "0.1.0", &["exclusive_a"]);
        install_pkg(&lib_a, "vctrs", audited_vctrs, &["vec_size"]);

        let proj_b = root.join("proj_b");
        let lib_b = proj_b.join("rv/library/4.5/x86_64-pc-linux-gnu");
        std::fs::create_dir_all(&lib_b).unwrap();
        std::fs::write(proj_b.join("rproject.toml"), "[project]\nname = \"b\"\n").unwrap();
        install_pkg(&lib_b, "sharedpkg", "2.0.0", &["only_b"]);
        install_pkg(&lib_b, "vctrs", &drifted_vctrs, &["vec_size"]);

        let file_a_path = proj_a.join("a.R");
        let file_b_path = proj_b.join("b.R");
        let src_a = "library(sharedpkg)\nlibrary(onlyinapkg)\nlibrary(vctrs)\n";
        let src_b = "library(sharedpkg)\nlibrary(onlyinapkg)\nlibrary(vctrs)\n";
        std::fs::write(&file_a_path, src_a).unwrap();
        std::fs::write(&file_b_path, src_b).unwrap();

        let mut parser = ry_core::RParser::new().unwrap();
        let file_a = parser.parse(file_a_path.to_str().unwrap(), src_a).unwrap();
        let file_b = parser.parse(file_b_path.to_str().unwrap(), src_b).unwrap();
        let config = ry_config::Config::default();
        let stubs = BTreeMap::new();

        // Grouped resolution isolates exports, resolved_packages, and stub_drift.
        let grouped = resolve_grouped(&[&file_a, &file_b], &config, &stubs, root);
        assert_eq!(grouped.len(), 2);
        let group_a = grouped
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .find(|g| g.key == Some(canonicalize_dir(&proj_a)))
            .expect("proj_a group");
        let group_b = grouped
            .iter()
            .filter_map(|r| r.as_ref().ok())
            .find(|g| g.key == Some(canonicalize_dir(&proj_b)))
            .expect("proj_b group");

        let a_bindings = &group_a.context.external_bindings[&file_a.path];
        assert!(a_bindings.contains("only_a"), "{a_bindings:?}");
        assert!(!a_bindings.contains("only_b"), "{a_bindings:?}");
        assert!(a_bindings.contains("exclusive_a"), "{a_bindings:?}");
        assert_eq!(
            group_a.context.resolved_packages["sharedpkg"]
                .version
                .as_deref(),
            Some("1.0.0")
        );
        assert!(
            !group_a.context.stub_drift.contains_key("vctrs"),
            "proj_a uses audited vctrs: {:?}",
            group_a.context.stub_drift
        );

        let b_bindings = &group_b.context.external_bindings[&file_b.path];
        assert!(b_bindings.contains("only_b"), "{b_bindings:?}");
        assert!(!b_bindings.contains("only_a"), "{b_bindings:?}");
        assert!(
            !b_bindings.contains("exclusive_a"),
            "proj_a's onlyinapkg leaked into proj_b: {b_bindings:?}"
        );
        assert_eq!(
            group_b.context.resolved_packages["sharedpkg"]
                .version
                .as_deref(),
            Some("2.0.0")
        );
        assert_eq!(group_b.context.stub_drift["vctrs"].installed, drifted_vctrs);

        // Even direct resolve_workspace_context over both files keeps exports isolated.
        let direct =
            resolve_workspace_context(root, &config, vec![&file_a, &file_b], &stubs).unwrap();
        let da = &direct.external_bindings[&file_a.path];
        let db = &direct.external_bindings[&file_b.path];
        assert!(da.contains("only_a") && !da.contains("only_b") && da.contains("exclusive_a"));
        assert!(db.contains("only_b") && !db.contains("only_a") && !db.contains("exclusive_a"));
    }
}

#[cfg(test)]
mod stub_drift_tests {
    use super::*;

    fn install(library: &Path, package: &str, description: &str) {
        let dir = library.join(package);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("NAMESPACE"), "").unwrap();
        std::fs::write(dir.join("DESCRIPTION"), description).unwrap();
    }

    /// Only an embedded stub package without a user stub, installed at a
    /// readable non-base release whose major or minor version differs from
    /// the audited one, drifts (#811).
    #[test]
    fn drift_needs_a_readable_release_of_an_embedded_package() {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path();
        let audited = |package| ry_typeshed::audited_version(package).unwrap();
        // A release one major version past the audited one.
        let major: u64 = audited("vctrs").split('.').next().unwrap().parse().unwrap();
        let drifted = format!("{}.0.0", major + 1);
        install(
            library,
            "vctrs",
            &format!("Package: vctrs\nVersion: {drifted}\n"),
        );
        install(
            library,
            "glue",
            &format!("Package: glue\nVersion: {}\n", audited("glue")),
        );
        install(
            library,
            "purrr",
            "Package: purrr\nVersion: 9.0\nPriority: base\n",
        );
        install(library, "dplyr", "Package: dplyr\nVersion: unknown\n");
        install(library, "rlang", "Package: rlang\n");
        install(library, "tibble", "Package: tibble\nVersion: 9.0.0\n");
        install(library, "notastub", "Package: notastub\nVersion: 9.0.0\n");
        let roots = [LibraryRoot::exact(library)];
        let mut user_stubs = BTreeMap::new();
        user_stubs.insert(
            "tibble".to_string(),
            ry_typeshed::load_package("tibble").unwrap().clone(),
        );
        let drift = stub_drift(&roots, None, &user_stubs);
        assert_eq!(drift.keys().collect::<Vec<_>>(), ["vctrs"]);
        let vctrs = &drift["vctrs"];
        assert_eq!(
            (vctrs.installed.as_str(), vctrs.audited, vctrs.level),
            (
                drifted.as_str(),
                audited("vctrs"),
                ry_typeshed::DriftLevel::Major
            )
        );
        assert_eq!(vctrs.library, library);
        use ry_config::TypeshedDrift::{Major, Minor, Off};
        assert!(vctrs.degrades(Major) && vctrs.degrades(Minor) && !vctrs.degrades(Off));
        let minor = StubDrift {
            level: ry_typeshed::DriftLevel::Minor,
            ..vctrs.clone()
        };
        assert!(!minor.degrades(Major) && minor.degrades(Minor) && !minor.degrades(Off));
        // No library roots (hermetic runs): nothing is probed.
        assert!(stub_drift(&[], None, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn library_index_matches_find_package_namespace_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let exact_root = tmp.path().join("exact");
        let nested_root = tmp.path().join("nested");
        let strict_root = tmp.path().join("strict");

        // Empty decoy directory (no NAMESPACE) in an earlier root must fall
        // through to the real package in a later root.
        std::fs::create_dir_all(exact_root.join("shadowed")).unwrap();
        install(
            &exact_root,
            "direct_win",
            "Package: direct_win\nVersion: 1.0\n",
        );

        // Nested root has both a direct package and versioned subdirs.
        install(
            &nested_root,
            "direct_win",
            "Package: direct_win\nVersion: 2.0\n",
        );
        let nested_44 = nested_root.join("R-4.4/x86_64");
        let nested_45 = nested_root.join("R-4.5/x86_64");
        install(&nested_44, "shadowed", "Package: shadowed\nVersion: 1.0\n");
        install(&nested_44, "ver_pkg", "Package: ver_pkg\nVersion: 4.4.0\n");
        install(&nested_45, "ver_pkg", "Package: ver_pkg\nVersion: 4.5.0\n");

        // Strict root skips non-matching R version dirs when preferred_version is set.
        let strict_44 = strict_root.join("arch/4.4");
        let strict_45 = strict_root.join("arch/4.5");
        install(&strict_44, "only44", "Package: only44\nVersion: 1.0\n");
        install(&strict_45, "only45", "Package: only45\nVersion: 1.0\n");

        let roots = vec![
            LibraryRoot::exact(&exact_root),
            LibraryRoot::nested(&nested_root, 3),
            LibraryRoot::version_scoped(&strict_root, 2),
        ];

        for preferred in [None, Some("4.4"), Some("4.5"), Some("4.6")] {
            let index = LibraryIndex::build(&roots, preferred);
            for pkg in [
                "direct_win",
                "shadowed",
                "ver_pkg",
                "only44",
                "only45",
                "missing",
                "",
                ".",
                "..",
                "a/b",
            ] {
                let expected = roots.iter().find_map(|root| {
                    find_package_namespace(
                        &root.path,
                        pkg,
                        root.max_depth,
                        preferred,
                        root.strict_version,
                    )
                });
                assert_eq!(
                    index.find_package_namespace(pkg),
                    expected,
                    "mismatch for pkg={pkg:?} preferred={preferred:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod description_tests {
    use super::*;

    #[test]
    fn description_packages_extracts_all_dependency_fields_and_continuation_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("DESCRIPTION"),
            concat!(
                "Package: demo\n",
                "Depends:\n",
                "    R (>= 4.1.0),\n",
                "    Matrix(>=1.5-0)\n",
                "Imports:\n",
                "    rlang (>= 1.1.0),\n",
                "    cli,\n",
                "    dplyr(>= 1.1.0)\n",
                "Suggests: testthat (>= 3.0.0),\n",
                "    jsonlite\n",
                "Enhances: data.table\n",
            ),
        )
        .unwrap();
        let parsed = read_description_packages(root, &MetadataOverlays::new());
        assert!(parsed.depends.contains("Matrix"));
        assert!(!parsed.depends.contains("R"));
        assert!(parsed.imports.contains("rlang"));
        assert!(parsed.imports.contains("cli"));
        assert!(parsed.imports.contains("dplyr"));
        assert!(parsed.suggests.contains("testthat"));
        assert!(parsed.suggests.contains("jsonlite"));
        assert!(parsed.enhances.contains("data.table"));

        let r_allowed = parsed.allowed_for_r("demo");
        assert!(r_allowed.contains("demo"));
        assert!(r_allowed.contains("base"));
        assert!(r_allowed.contains("stats"));
        assert!(r_allowed.contains("rlang"));
        assert!(r_allowed.contains("data.table"));
        assert!(!r_allowed.contains("methods"));
        assert!(!r_allowed.contains("stats4"));
        assert!(!r_allowed.contains("httr"));

        let vignette_allowed = parsed.allowed_for_vignettes("demo");
        assert!(vignette_allowed.contains("methods"));
        assert!(vignette_allowed.contains("stats4"));
        assert!(!vignette_allowed.contains("httr"));
    }

    #[test]
    fn collate_field_parsing_handles_continuations_quotes_escapes_and_duplicates() {
        let fields = parse_dcf_fields(concat!(
            "Package: demo\n",
            "Collate:\n",
            "    z_defs.R\n",
            "    'my file.R'\n",
            "    \"other file.R\" 'a\\'b.R' \"c\\\"d.R\"\n",
            "    unix/helper.R\n",
            "    #hash.R\n",
            "    z_defs.R\n",
            "    a_uses.R\n",
        ));
        let raw = active_collate_field(&fields, "unix").unwrap();
        assert_eq!(
            parse_collate_field(raw),
            vec![
                "z_defs.R",
                "my file.R",
                "other file.R",
                "a'b.R",
                "c\"d.R",
                "unix/helper.R",
                "#hash.R",
                "a_uses.R",
            ]
        );
        assert!(parse_collate_field("   \n\t  ").is_empty());
    }

    #[test]
    fn collate_field_prefers_os_specific_variant_with_fallback() {
        let both = parse_dcf_fields(concat!(
            "Package: demo\n",
            "Collate: fallback.R a.R\n",
            "Collate.unix: unix_first.R a.R\n",
            "Collate.windows: win_first.R a.R\n",
        ));
        assert_eq!(
            parse_collate_field(active_collate_field(&both, "unix").unwrap()),
            vec!["unix_first.R", "a.R"]
        );
        assert_eq!(
            parse_collate_field(active_collate_field(&both, "windows").unwrap()),
            vec!["win_first.R", "a.R"]
        );

        let fallback_only = parse_dcf_fields("Package: demo\nCollate: z.R a.R\n");
        assert_eq!(
            parse_collate_field(active_collate_field(&fallback_only, "unix").unwrap()),
            vec!["z.R", "a.R"]
        );
        assert_eq!(
            parse_collate_field(active_collate_field(&fallback_only, "windows").unwrap()),
            vec!["z.R", "a.R"]
        );

        // An empty OS-specific field overrides `Collate:` in R.
        let empty_unix = parse_dcf_fields("Package: demo\nCollate: z.R a.R\nCollate.unix:\n");
        assert!(parse_collate_field(active_collate_field(&empty_unix, "unix").unwrap()).is_empty());
        assert_eq!(
            parse_collate_field(active_collate_field(&empty_unix, "windows").unwrap()),
            vec!["z.R", "a.R"]
        );
    }

    #[test]
    fn resolve_grouped_orders_package_files_by_collate_and_appends_unlisted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pkg");
        std::fs::create_dir_all(root.join("R/unix")).unwrap();
        std::fs::create_dir_all(root.join("tests/testthat")).unwrap();
        let os_field = format!("Collate.{}", target_os_type());
        std::fs::write(
            root.join("DESCRIPTION"),
            format!(
                "Package: demo\nVersion: 0.0.1\nCollate: a_fallback.R z_fallback.R\n{os_field}:\n    z_defs.R\n    missing.R\n    'my file.R'\n    unix/helper.R\n    a_uses.R\n"
            ),
        )
        .unwrap();
        let names = [
            "R/a_uses.R",
            "R/extra_b.R",
            "R/extra_a.R",
            "R/my file.R",
            "R/unix/helper.R",
            "R/z_defs.R",
            "tests/testthat/test-a.R",
        ];
        let mut parser = ry_core::RParser::new().unwrap();
        let owned: Vec<SourceFile> = names
            .iter()
            .map(|rel| {
                let path = root.join(rel);
                std::fs::write(&path, "x <- 1L\n").unwrap();
                parser.parse(path.to_str().unwrap(), "x <- 1L\n").unwrap()
            })
            .collect();
        let refs: Vec<&SourceFile> = owned.iter().collect();
        let groups = resolve_grouped(
            &refs,
            &ry_config::Config::default(),
            &BTreeMap::new(),
            &root,
        );
        assert_eq!(groups.len(), 1);
        let group = groups.into_iter().next().unwrap().unwrap();
        let ordered: Vec<String> = group
            .indices
            .iter()
            .map(|&i| {
                Path::new(&owned[i].path)
                    .strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            ordered,
            vec![
                "R/z_defs.R",
                "R/my file.R",
                "R/unix/helper.R",
                "R/a_uses.R",
                "R/extra_a.R",
                "R/extra_b.R",
                "tests/testthat/test-a.R",
            ]
        );
        assert_eq!(
            group.context.package_collate.unwrap().files,
            vec![
                "z_defs.R",
                "missing.R",
                "my file.R",
                "unix/helper.R",
                "a_uses.R",
            ]
        );
    }

    #[test]
    fn resolve_grouped_orders_package_files_alphabetically_without_collate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("pkg");
        std::fs::create_dir_all(root.join("R")).unwrap();
        std::fs::write(root.join("DESCRIPTION"), "Package: demo\nVersion: 0.0.1\n").unwrap();
        let names = ["R/z.R", "R/b.R", "R/a.R"];
        let mut parser = ry_core::RParser::new().unwrap();
        let owned: Vec<SourceFile> = names
            .iter()
            .map(|rel| {
                let path = root.join(rel);
                std::fs::write(&path, "x <- 1L\n").unwrap();
                parser.parse(path.to_str().unwrap(), "x <- 1L\n").unwrap()
            })
            .collect();
        let refs: Vec<&SourceFile> = owned.iter().collect();
        let groups = resolve_grouped(
            &refs,
            &ry_config::Config::default(),
            &BTreeMap::new(),
            &root,
        );
        let group = groups.into_iter().next().unwrap().unwrap();
        let ordered: Vec<String> = group
            .indices
            .iter()
            .map(|&i| {
                Path::new(&owned[i].path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(ordered, vec!["a.R", "b.R", "z.R"]);
        assert!(group.context.package_collate.is_none());
    }
}
