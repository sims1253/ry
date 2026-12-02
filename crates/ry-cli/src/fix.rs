//! `ry check --fix`: apply safe fixes in place (#817).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use miette::Result;
use ry_checker::{Applicability, Diagnostic, Fix};

/// Passes of fix-then-recheck before giving up. A fix refused because it
/// overlapped another lands on a later pass, against fresh diagnostics.
pub(crate) const MAX_PASSES: usize = 8;

/// Fixes applied per display path, accumulated across passes.
#[derive(Default)]
pub(crate) struct Summary(BTreeMap<String, usize>);

impl Summary {
    /// Report what changed on stderr, so stdout keeps the diagnostics.
    pub(crate) fn report(&self) {
        for (path, count) in &self.0 {
            crate::eprintln_safe!("ry: {path}: applied {count} fix(es)");
        }
        let total: usize = self.0.values().sum();
        if total == 0 {
            crate::eprintln_safe!("ry: no safe fixes to apply");
        } else {
            crate::eprintln_safe!("ry: applied {total} fix(es) in {} file(s)", self.0.len());
        }
    }
}

/// Apply the safe fixes of `diagnostics` to their files, each file
/// rewritten whole or not at all. A file whose disk bytes no longer equal
/// the checked `srcs` text (edited meanwhile, or decoded from another
/// encoding) is left alone. Returns whether anything was written.
pub(crate) fn apply_safe_fixes(
    diagnostics: &[Diagnostic],
    srcs: &HashMap<String, String>,
    native_paths: &HashMap<String, Option<PathBuf>>,
    summary: &mut Summary,
) -> Result<bool> {
    let mut by_path: BTreeMap<&str, Vec<&Fix>> = BTreeMap::new();
    for diagnostic in diagnostics {
        if let Some(fix) = diagnostic
            .fix
            .as_ref()
            .filter(|fix| fix.applicability == Applicability::Safe)
        {
            by_path.entry(&diagnostic.path).or_default().push(fix);
        }
    }
    let mut wrote = false;
    for (path, fixes) in by_path {
        // Diagnostics name their file by display path, so a display path
        // two native files share (lossy non-UTF-8 names) names neither.
        let (Some(source), Some(native)) = (srcs.get(path), native_paths.get(path)) else {
            continue;
        };
        let Some(native) = native else {
            crate::eprintln_safe!("ry: {path}: not fixed: more than one file has this name");
            continue;
        };
        let applied = ry_checker::fixes::apply(source, path, fixes);
        if applied.applied == 0 || applied.source == *source {
            continue;
        }
        if write_if_unchanged(native, source, &applied.source)? {
            *summary.0.entry(path.to_string()).or_default() += applied.applied;
            wrote = true;
        } else {
            crate::eprintln_safe!("ry: {path}: not fixed: the file differs from the checked text");
        }
    }
    Ok(wrote)
}

/// Replace the file at `path` (through a symlink, its target) with
/// `contents`, keeping its permissions, but only while its bytes still
/// equal `checked`. The new text is staged in a fresh sibling temporary
/// file and renamed over the target, so a reader sees the old or the new
/// file whole.
fn write_if_unchanged(path: &Path, checked: &str, contents: &str) -> Result<bool> {
    use std::io::Write as _;
    let unchanged =
        |target: &Path| std::fs::read(target).ok().as_deref() == Some(checked.as_bytes());
    let Ok(target) = std::fs::canonicalize(path) else {
        return Ok(false);
    };
    if !unchanged(&target) {
        return Ok(false);
    }
    let fail =
        |error: std::io::Error| miette::miette!("{}: cannot write fixes: {error}", path.display());
    let directory = target.parent().unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(directory).map_err(fail)?;
    staged.write_all(contents.as_bytes()).map_err(fail)?;
    let permissions = std::fs::metadata(&target).map_err(fail)?.permissions();
    std::fs::set_permissions(staged.path(), permissions).map_err(fail)?;
    // An editor may have saved since the first comparison.
    if !unchanged(&target) {
        return Ok(false);
    }
    staged.persist(&target).map_err(|error| fail(error.error))?;
    Ok(true)
}
