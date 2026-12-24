//! Bounded source discovery and package file eligibility.

use super::*;

/// Check file eligibility with an already-compiled exclude matcher.
/// Directory walkers should build this once per owning configuration.
fn is_file_eligible_with_excludes(
    path: &Path,
    root: &Path,
    excludes: &ry_config::Excludes,
) -> bool {
    if excludes.is_empty() {
        return true;
    }
    // Match the workspace entry name, not a canonicalized symlink target: an
    // explicit exclude for `linked.R` must exclude that entry regardless of
    // where it points.
    // `absolute` only joins the working directory, so a relative walk root
    // such as `.` still lines up with the config root.
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let relative = path.trim_prefix(&root);
    !excludes.matches(&relative.to_string_lossy().replace('\\', "/"))
}

/// Component depth of `path` relative to `root`: the number of components
/// below `root` (`root` itself is 0). `None` when `path` is not under `root`.
fn relative_depth(path: &Path, root: &Path) -> Option<usize> {
    path.strip_prefix(root)
        .ok()
        .map(|relative| relative.components().count())
}

/// Whether `path`'s directory sits at most `max_depth` components below
/// `root`: the walk's descent bound as a path property. A path outside
/// `root` passes.
fn is_within_depth(path: &Path, root: &Path, max_depth: usize) -> bool {
    let parent = path.parent().unwrap_or(path);
    relative_depth(parent, root).is_none_or(|depth| depth <= max_depth)
}

/// Per-file eligibility shared by the directory walk and open-buffer
/// admission: the reports opt-in, `exclude` patterns, depth, and size.
///
/// Depth counts from `depth_root`. `exclude_anchor` anchors the exclude
/// patterns, and `None` skips them. `content_len` is the byte length to
/// check against `index.max-file-bytes`, or `None` to skip the size gate.
/// Open buffers pass their text length because unsaved content never
/// touches disk. Indexed disk files pass `None` because the walk already
/// measured them.
pub fn is_file_eligible_with_limits(
    path: &Path,
    depth_root: &Path,
    exclude_anchor: Option<&Path>,
    excludes: &ry_config::Excludes,
    limits: &DiscoveryLimits,
    content_len: Option<u64>,
) -> bool {
    if !limits.admits_report(path) {
        return false;
    }
    if exclude_anchor.is_some_and(|anchor| !is_file_eligible_with_excludes(path, anchor, excludes))
    {
        return false;
    }
    if !is_within_depth(path, depth_root, limits.max_depth) {
        return false;
    }
    content_len.is_none_or(|len| len <= limits.max_file_bytes)
}

/// Whether the walk from `walk_root` would land the on-disk file `path`,
/// decided without walking. It applies the rules of `discover_recursive`
/// to the file and to each ancestor below `walk_root`: symlinks, `exclude`
/// patterns (a bare `exclude = ["vendor"]` prunes the directory but never
/// matches `vendor/defs.R` itself), pruned directory shapes, depth,
/// `.Rbuildignore` with the `include_build_ignored` rescue, test fixtures,
/// and the size cap. As in [`discover_r_files`], `exclude` anchors at
/// `exclude_anchor` and the rescue at `exclude_anchor.unwrap_or(walk_root)`.
///
/// `index.max-files` is not a path property, so callers enforce it when
/// they commit. The checks read the filesystem one entry at a time, so a
/// concurrent edit can change the answer. Callers re-validate under the
/// state lock, and a rescan fixes anything left over.
pub fn is_single_file_walk_admitted(
    path: &Path,
    walk_root: &Path,
    exclude_anchor: Option<&Path>,
    excludes: &ry_config::Excludes,
    include_build_ignored: &[String],
    limits: &DiscoveryLimits,
    check_test_fixtures: bool,
) -> bool {
    if !is_source_path(path) || !limits.admits_report(path) {
        return false;
    }
    // The walk never follows symlinks; classify the entry itself.
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink()) {
        return false;
    }
    // No walk reaches outside its root. Without this check the ancestor
    // loop below would climb past the root.
    if !walk_root.is_empty() && path.strip_prefix(walk_root).is_err() {
        return false;
    }
    // An empty `walk_root` (the server fallback with no root) has no walk
    // to agree with, so only the file checks below apply.
    if !walk_root.is_empty() {
        // The outermost package level, as in `discover_r_files`: the nearest
        // DESCRIPTION at or above the walk root. It can sit above the folder
        // when the config was inherited.
        let mut package_root = walk_root
            .ancestors()
            .find(|ancestor| ancestor.join("DESCRIPTION").is_file())
            .map(Path::to_path_buf);
        let mut buildignore = package_root
            .as_deref()
            .map(read_rbuildignore)
            .unwrap_or_default();
        let includes = compile_build_ignored_includes(
            exclude_anchor.unwrap_or(walk_root),
            include_build_ignored,
        );
        let has_excludes = !excludes.is_empty();
        // Visit ancestors top-down, from the walk root's child to the
        // file's parent. Once an ancestor is build-ignored, everything below
        // it is, as with the walk's `inherited_buildignore`.
        let mut chain = Vec::new();
        let mut dir = path.parent();
        while let Some(current) = dir {
            if current == walk_root {
                break;
            }
            chain.push(current);
            dir = current.parent();
        }
        let mut inherited_buildignore = false;
        for dir in chain.into_iter().rev() {
            // The walk never descends into a symlinked directory.
            if std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_symlink()) {
                return false;
            }
            // The walk also prunes directories that match `exclude`.
            if has_excludes
                && let Some(anchor) = exclude_anchor
                && !is_file_eligible_with_excludes(dir, anchor, excludes)
            {
                return false;
            }
            // Pruned shapes use the current package level, not the
            // innermost. Above a nested DESCRIPTION there is no package yet,
            // so `renv/` there is kept (and `rv/` without a project marker).
            let pruned = is_pruned_directory(dir, package_root.is_some())
                || package_root
                    .as_deref()
                    .is_some_and(|root| is_excluded_package_directory(root, dir));
            if pruned {
                return false;
            }
            // The walk never enters a directory more than `max_depth`
            // components below its root.
            if relative_depth(dir, walk_root).is_some_and(|depth| depth > limits.max_depth) {
                return false;
            }
            if package_root
                .as_deref()
                .is_some_and(|root| is_rbuildignored(root, dir, &buildignore))
            {
                inherited_buildignore = true;
            }
            if inherited_buildignore && includes.is_empty() {
                return false;
            }
            // A nested package swaps the pattern set. The inherited flag
            // keeps the outer verdict, as in the walk.
            if dir.join("DESCRIPTION").is_file() {
                package_root = Some(dir.to_path_buf());
                buildignore = read_rbuildignore(dir);
            }
        }
        // The walk's file rule: build-ignored by itself or by an ancestor,
        // and rescued only by an explicit include.
        let build_ignored = inherited_buildignore
            || package_root
                .as_deref()
                .is_some_and(|root| is_rbuildignored(root, path, &buildignore));
        if build_ignored && !includes.matches(path) {
            return false;
        }
    }
    if !check_test_fixtures && is_test_fixture(path) {
        return false;
    }
    // `None` skips the length gate. The check below measures the file on
    // disk, as the walk does.
    if !is_file_eligible_with_limits(path, walk_root, exclude_anchor, excludes, limits, None) {
        return false;
    }
    // The walk descends a directory named like a source (`pkg.R/`) instead
    // of landing it, and such a directory passes every check above.
    // Requiring a regular file also refuses a FIFO named `x.R`, which the
    // walk would land but nothing can read as a source. An entry that
    // cannot be measured passes, as in the walk. The caller's own read
    // decides a missing or unreadable file.
    if std::fs::metadata(path)
        .map(|metadata| !metadata.is_file() || metadata.len() > limits.max_file_bytes)
        .unwrap_or(false)
    {
        return false;
    }
    true
}

/// Compile `include_build_ignored` against `anchor`, the walk's
/// `exclude_root.unwrap_or(walk_root)`. Config loading rejects invalid
/// patterns.
fn compile_build_ignored_includes(anchor: &Path, patterns: &[String]) -> ry_config::ScopedPaths {
    ry_config::ScopedPaths::new(anchor, patterns).unwrap_or_default()
}

/// Bounded directory discovery limits from `[index]` in `ry.toml`, shared
/// by CLI discovery and LSP indexing.
#[derive(Clone, Copy, Debug)]
pub struct DiscoveryLimits {
    /// Maximum number of R source files discovered per root.
    pub max_files: usize,
    /// Maximum size in bytes of a single R file to include.
    pub max_file_bytes: u64,
    /// Maximum directory depth to descend from each root.
    pub max_depth: usize,
    /// Whether `.Rmd`/`.qmd` reports are analyzed (`reports.enabled`).
    pub reports_enabled: bool,
}

impl DiscoveryLimits {
    pub fn from_config(config: &ry_config::Config) -> Self {
        Self {
            max_files: config.index.max_files as usize,
            max_file_bytes: config.index.max_file_bytes,
            max_depth: config.index.max_depth as usize,
            reports_enabled: config.reports.enabled,
        }
    }

    /// False only for a report while reports are not opted in.
    pub fn admits_report(&self, path: &Path) -> bool {
        self.reports_enabled || !crate::reports::is_report_path(path)
    }
}

/// Which discovery caps were hit, for the caller to warn about.
#[derive(Clone, Debug, Default)]
pub struct TruncationReport {
    /// `true` when `max-files` stopped discovery before exhausting the tree.
    pub max_files_hit: bool,
    /// Files omitted because they exceeded `max-file-bytes` (path, size).
    pub oversized_files: Vec<(PathBuf, u64)>,
    /// Directories whose contents were pruned by `max-depth`.
    pub depth_pruned_dirs: Vec<PathBuf>,
}

impl TruncationReport {
    /// Returns `true` when any cap was hit.
    pub fn any_hit(&self) -> bool {
        self.max_files_hit || !self.oversized_files.is_empty() || !self.depth_pruned_dirs.is_empty()
    }
}

/// Paths pruned during discovery. A directory entry covers its whole subtree.
#[derive(Clone, Debug, Default)]
pub struct SkippedPaths {
    pub entries: Vec<(PathBuf, &'static str)>,
    /// Additional entries omitted when the report reached `index.max-files`.
    pub omitted: usize,
}

impl SkippedPaths {
    fn record(&mut self, path: &Path, directory: bool, reason: &'static str, limit: usize) {
        if !directory && !is_source_path(path) {
            return;
        }
        if self.entries.len() < limit {
            self.entries.push((path.to_path_buf(), reason));
        } else {
            self.omitted += 1;
        }
    }
}

/// Whether `path` carries an extension the directory walk admits:
/// conventional `.R`/`.r`, the historical S-dialect `.S`/`.s`/`.q`
/// spellings, and report extensions in any case. `reports.enabled` is
/// applied separately through [`DiscoveryLimits::admits_report`].
pub fn is_source_path(path: &Path) -> bool {
    crate::reports::is_report_path(path)
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| R_EXTENSIONS.contains(&ext))
}

const R_EXTENSIONS: [&str; 5] = ["R", "r", "S", "s", "q"];

/// Glob alternatives for every extension discovery admits: R, the
/// S-dialect spellings, and reports as case-insensitive character classes.
pub fn source_extension_globs() -> impl Iterator<Item = String> {
    R_EXTENSIONS
        .into_iter()
        .map(str::to_owned)
        .chain(crate::reports::REPORT_EXTENSIONS.iter().map(|extension| {
            extension
                .chars()
                .map(|letter| format!("[{}{letter}]", letter.to_ascii_uppercase()))
                .collect()
        }))
}

/// Result of a bounded directory discovery.
#[derive(Clone, Debug, Default)]
pub struct DiscoveryResult {
    /// Discovered R source file paths (sorted and deduplicated).
    pub files: Vec<PathBuf>,
    /// Structured cap report. Empty when no limit was reached.
    pub truncated: TruncationReport,
    pub skipped: SkippedPaths,
    /// Directories the walk could not read, with the error, including a
    /// nonexistent root. A tree that could not be walked must not look
    /// like a clean, empty check.
    pub read_errors: Vec<(PathBuf, String)>,
}

/// Discover the eligible R sources under `walk_root` with the rules the CLI
/// and the LSP share. `exclude_root` anchors the `exclude` patterns and is
/// the directory holding `ry.toml`. `None` skips them. A cap hit fills
/// [`TruncationReport`].
pub fn discover_r_files(
    walk_root: &Path,
    exclude_root: Option<&Path>,
    config: &ry_config::Config,
    check_test_fixtures: bool,
) -> DiscoveryResult {
    // A single file passed directly is included regardless of package
    // rules: it is the explicit subject of the analysis. Only a report
    // still needs the explicit opt-in.
    let limits = DiscoveryLimits::from_config(config);
    if walk_root.is_file() {
        let mut result = DiscoveryResult::default();
        if limits.admits_report(walk_root) {
            result.files.push(walk_root.to_path_buf());
        } else {
            result
                .skipped
                .record(walk_root, false, "reports.enabled = false", usize::MAX);
        }
        return result;
    }
    let excludes = ry_config::Excludes::from_config(config);
    let has_excludes = !excludes.is_empty();
    let mut files = Vec::new();
    let mut truncated = TruncationReport::default();
    let mut skipped = SkippedPaths::default();
    let mut read_errors = Vec::new();
    let include_root = exclude_root.unwrap_or(walk_root);
    let includes = compile_build_ignored_includes(include_root, &config.include_build_ignored);
    let package_root = walk_root
        .ancestors()
        .find(|ancestor| ancestor.join("DESCRIPTION").is_file())
        .map(Path::to_path_buf);
    let buildignore = package_root
        .as_deref()
        .map(read_rbuildignore)
        .unwrap_or_default();
    discover_recursive(
        walk_root,
        walk_root,
        &mut files,
        &mut truncated,
        &mut skipped,
        &mut read_errors,
        &includes,
        false,
        package_root.as_deref(),
        &buildignore,
        check_test_fixtures,
        0,
        &limits,
        &excludes,
        has_excludes,
        exclude_root,
    );
    files.sort();
    files.dedup();
    skipped.entries.sort_by(|a, b| a.0.cmp(&b.0));
    read_errors.sort();
    read_errors.dedup();
    DiscoveryResult {
        files,
        truncated,
        skipped,
        read_errors,
    }
}

/// Whether `path` is test data under a package's `tests/` tree rather than
/// code the package test runner executes. Testthat only sources runner
/// files at `tests/` root and files with its executable prefixes directly
/// under `tests/testthat/`; deeper R files are data consumed by tests.
///
/// A two-segment `tests/<file>` path is code only for R source names, a
/// three-segment `tests/testthat/<file>` path only for R source names
/// with a testthat executable prefix, and every other `tests/` path is a
/// fixture.
pub(super) fn is_test_fixture(path: &Path) -> bool {
    let Some(root) = path
        .parent()
        .and_then(|parent| parent.ancestors().find(|p| p.join("DESCRIPTION").is_file()))
    else {
        return false;
    };
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let components: Vec<&str> = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    if components.first() != Some(&"tests") {
        return false;
    }
    match components.as_slice() {
        [_, file] => !is_r_source_name(file),
        [_, "testthat", file] => !(is_r_source_name(file) && is_testthat_code_name(file)),
        _ => true,
    }
}

/// Whether `name` uses the conventional `.R`/`.r` spelling. testthat and
/// `R CMD check` execute only `.R`/`.r` under `tests/`, so the historical
/// S-dialect spellings (`.S`/`.s`/`.q`) stay discoverable as R source
/// outside `tests/` but classify as fixtures inside it.
pub(super) fn is_r_source_name(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "R" | "r"))
}

/// Whether a `tests/testthat/` file name is runner code under testthat's
/// documented contract: `test-`/`test_` test files plus `helper`, `setup`,
/// and `teardown` prefixes. A name merely starting with the letters
/// "test" (`testing.R`, `testthat.R`) is data. testthat's implementation
/// regex `^test.*\.[rR]$` is broader than its docs and would execute a
/// lookalike; ry follows the documented contract, so a lookalike is
/// skipped unless `check_test_fixtures` is enabled.
pub(super) fn is_testthat_code_name(name: &str) -> bool {
    let stem = std::path::Path::new(name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    ["test-", "test_", "helper", "setup", "teardown"]
        .iter()
        .any(|prefix| stem.starts_with(prefix))
}

#[allow(clippy::too_many_arguments)]
fn discover_recursive(
    dir: &Path,
    walk_root: &Path,
    out: &mut Vec<PathBuf>,
    truncated: &mut TruncationReport,
    skipped: &mut SkippedPaths,
    read_errors: &mut Vec<(PathBuf, String)>,
    includes: &ry_config::ScopedPaths,
    inherited_buildignore: bool,
    package_root: Option<&Path>,
    buildignore: &[glob::Pattern],
    check_test_fixtures: bool,
    depth: usize,
    limits: &DiscoveryLimits,
    excludes: &ry_config::Excludes,
    has_excludes: bool,
    exclude_root: Option<&Path>,
) {
    // A failed read_dir — the root does not exist, or permissions (or a
    // race) denied the listing — is recorded rather than swallowed: the
    // caller decides whether an unwalkable tree fails the run.
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            read_errors.push((dir.to_path_buf(), error.to_string()));
            return;
        }
    };
    for entry in entries.flatten() {
        // Skip symlinks and entries whose type cannot be classified;
        // following either could make recursive discovery escape the
        // requested tree.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        let directory = file_type.is_dir();
        if file_type.is_symlink() {
            skipped.record(&path, false, "symlink", limits.max_files);
            continue;
        }
        // Apply ry.toml exclude patterns (relative to the config root).
        if has_excludes
            && let Some(anchor) = exclude_root
            && !is_file_eligible_with_excludes(&path, anchor, excludes)
        {
            skipped.record(&path, directory, "ry.toml exclude", limits.max_files);
            continue;
        }
        // Apply .Rbuildignore patterns (relative to the package root).
        let build_ignored = inherited_buildignore
            || package_root.is_some_and(|root| {
                path.ancestors()
                    .take_while(|p| *p != root && *p != walk_root)
                    .any(|ancestor| is_rbuildignored(root, ancestor, buildignore))
            });
        if build_ignored
            && ((directory && includes.is_empty()) || (!directory && !includes.matches(&path)))
        {
            skipped.record(&path, directory, ".Rbuildignore", limits.max_files);
            continue;
        }
        if path.is_dir() {
            // Fixed pruned-directory shapes, shared with the single-file
            // verdict so they cannot drift (`renv` only inside a package,
            // `rv` inside a package or beside `rproject.toml`/`rv.lock`).
            if is_pruned_directory(&path, package_root.is_some()) {
                skipped.record(
                    &path,
                    true,
                    "hidden or generated directory",
                    limits.max_files,
                );
                continue;
            }
            if package_root.is_some_and(|root| is_excluded_package_directory(root, &path)) {
                skipped.record(&path, true, "package support directory", limits.max_files);
                continue;
            }
            // Open-buffer admission applies the same bound through
            // `is_within_depth`.
            if depth >= limits.max_depth {
                truncated.depth_pruned_dirs.push(path);
                continue;
            }
            let (nested_package_root, nested_buildignore) = if path.join("DESCRIPTION").is_file() {
                (Some(path.clone()), read_rbuildignore(&path))
            } else {
                (package_root.map(Path::to_path_buf), buildignore.to_vec())
            };
            discover_recursive(
                &path,
                walk_root,
                out,
                truncated,
                skipped,
                read_errors,
                includes,
                build_ignored,
                nested_package_root.as_deref(),
                &nested_buildignore,
                check_test_fixtures,
                depth + 1,
                limits,
                excludes,
                has_excludes,
                exclude_root,
            );
        } else if is_source_path(&path) {
            if !limits.admits_report(&path) {
                skipped.record(&path, false, "reports.enabled = false", limits.max_files);
                continue;
            }
            if !check_test_fixtures && is_test_fixture(&path) {
                skipped.record(&path, false, "test fixture", limits.max_files);
                continue;
            }
            if out.len() >= limits.max_files {
                truncated.max_files_hit = true;
                break;
            }
            // Only sizes strictly above the cap are omitted, as in
            // `is_file_eligible_with_limits`.
            if let Ok(metadata) = std::fs::metadata(&path) {
                let size = metadata.len();
                if size > limits.max_file_bytes {
                    truncated.oversized_files.push((path, size));
                    continue;
                }
            }
            out.push(path);
        }
    }
}

/// Read an R `.Rbuildignore` file and translate its conservative regex
/// subset to glob patterns.
fn read_rbuildignore(root: &Path) -> Vec<glob::Pattern> {
    let Ok(contents) = std::fs::read_to_string(root.join(".Rbuildignore")) else {
        return Vec::new();
    };
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(rbuildignore_pattern)
        .collect()
}

/// Translate the regex subset conventional `.Rbuildignore` files use to a
/// glob. A pattern with unsupported regex constructs is skipped.
fn rbuildignore_pattern(regex: &str) -> Option<glob::Pattern> {
    if regex.contains(['(', ')', '|', '{', '}', '+']) {
        return None;
    }
    let anchored_start = regex.starts_with('^');
    let trailing_backslashes = regex
        .strip_suffix('$')
        .map(|prefix| prefix.chars().rev().take_while(|&ch| ch == '\\').count())
        .unwrap_or(0);
    let anchored_end = regex.ends_with('$') && trailing_backslashes.is_multiple_of(2);
    let body = regex.trim_prefix('^');
    let body = if anchored_end {
        body.trim_suffix('$')
    } else {
        body
    };
    let mut glob_str = String::new();
    if !anchored_start {
        glob_str.push('*');
    }
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => glob_str.push(chars.next()?),
            '.' if chars.peek() == Some(&'*') => {
                chars.next();
                glob_str.push('*');
            }
            '.' => glob_str.push('?'),
            '*' | '?' | '[' | ']' => glob_str.push(ch),
            ch => glob_str.push(ch),
        }
    }
    if !anchored_end {
        glob_str.push('*');
    }
    glob::Pattern::new(&glob_str).ok()
}

/// Whether `dir` holds an `rv` project root marker (`rproject.toml` or `rv.lock`).
pub(super) fn has_rv_project_marker(dir: &Path) -> bool {
    dir.join("rproject.toml").is_file() || dir.join("rv.lock").is_file()
}

/// Whether the walk prunes a directory: hidden or generated directories,
/// `renv` inside a package, and `rv` inside a package or beside an `rv`
/// project marker (`rproject.toml` or `rv.lock`).
fn is_pruned_directory(path: &Path, in_package: bool) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with('.')
        || name == "target"
        || name == "node_modules"
        || (name == "renv" && in_package)
        || (name == "rv" && (in_package || path.parent().is_some_and(has_rv_project_marker)))
        || name.ends_with(".Rcheck")
}

/// Whether `path` relative to `package_root` is excluded by
/// `.Rbuildignore`. Files under `R/` or `tests/` are never excluded
/// because they are always part of the package source.
fn is_rbuildignored(root: &Path, path: &Path, patterns: &[glob::Pattern]) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    if relative.starts_with("R") || relative.starts_with("tests") {
        return false;
    }
    let relative = relative.to_string_lossy().replace('\\', "/");
    patterns.iter().any(|pattern| pattern.matches(&relative))
}

/// Whether a directory relative to a package root should be skipped
/// entirely (reverse-dependency check dirs, compiled source, snapshots).
fn is_excluded_package_directory(package_root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(package_root) else {
        return false;
    };
    let components: Vec<_> = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    matches!(components.as_slice(), ["revdep"] | ["src"])
        || matches!(components.as_slice(), ["tests", "testthat", "_snaps"])
}
