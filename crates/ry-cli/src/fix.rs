//! `ry check --fix`: apply safe fixes in place (#817).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use ry_checker::{Applicability, Diagnostic, Fix};

/// Passes of fix-then-recheck before giving up. A fix refused because it
/// overlapped another lands on a later pass, against fresh diagnostics.
pub(crate) const MAX_PASSES: usize = 8;

/// Fixes applied per display path, and files that could not be fixed,
/// accumulated across passes.
#[derive(Default)]
pub(crate) struct Summary {
    applied: BTreeMap<String, usize>,
    applied_unsafe: BTreeMap<String, usize>,
    failed: usize,
}

impl Summary {
    /// Report what changed on stderr, so stdout keeps the diagnostics.
    pub(crate) fn report(&self, include_unsafe: bool) {
        for (path, count) in &self.applied {
            let unsafe_count = self.applied_unsafe.get(path).copied().unwrap_or(0);
            if unsafe_count > 0 {
                crate::eprintln_safe!(
                    "ry: {path}: applied {count} fix(es) ({unsafe_count} unsafe)"
                );
            } else {
                crate::eprintln_safe!("ry: {path}: applied {count} fix(es)");
            }
        }
        let total: usize = self.applied.values().sum();
        let total_unsafe: usize = self.applied_unsafe.values().sum();
        if total == 0 {
            if include_unsafe {
                crate::eprintln_safe!("ry: no fixes to apply");
            } else {
                crate::eprintln_safe!("ry: no safe fixes to apply");
            }
        } else if total_unsafe > 0 {
            crate::eprintln_safe!(
                "ry: applied {total} fix(es) ({total_unsafe} unsafe) in {} file(s)",
                self.applied.len()
            );
        } else {
            crate::eprintln_safe!(
                "ry: applied {total} fix(es) in {} file(s)",
                self.applied.len()
            );
        }
    }

    /// Whether a file could not be read or written; the run then fails.
    pub(crate) fn failed(&self) -> bool {
        self.failed > 0
    }
}

/// Apply the safe (and, when `include_unsafe` is set, unsafe) fixes of
/// `diagnostics` to their files, each file rewritten whole or not at all.
/// A file whose disk bytes no longer equal the checked `srcs` text (edited
/// meanwhile, or decoded from another encoding) is left alone; one that
/// cannot be read or written is reported and the others are still fixed.
/// Returns whether anything was written.
pub(crate) fn apply_fixes(
    diagnostics: &[Diagnostic],
    srcs: &HashMap<String, String>,
    native_paths: &HashMap<String, Option<PathBuf>>,
    include_unsafe: bool,
    summary: &mut Summary,
) -> bool {
    let mut by_path: BTreeMap<&str, Vec<&Fix>> = BTreeMap::new();
    for diagnostic in diagnostics {
        if let Some(fix) = diagnostic
            .fix
            .as_ref()
            .filter(|fix| include_unsafe || fix.applicability == Applicability::Safe)
        {
            by_path.entry(&diagnostic.path).or_default().push(fix);
        }
    }
    let mut wrote = false;
    for (path, fixes) in by_path {
        // `run_check_once` already dropped fixes for shared display paths.
        let (Some(source), Some(Some(native))) = (srcs.get(path), native_paths.get(path)) else {
            continue;
        };
        let applied = ry_checker::fixes::apply(source, path, fixes);
        if applied.applied == 0 || applied.source == *source {
            continue;
        }
        match write_if_unchanged(native, source, &applied.source) {
            Ok(true) => {
                *summary.applied.entry(path.to_string()).or_default() += applied.applied;
                if applied.applied_unsafe > 0 {
                    *summary.applied_unsafe.entry(path.to_string()).or_default() +=
                        applied.applied_unsafe;
                }
                wrote = true;
            }
            Ok(false) => crate::eprintln_safe!(
                "ry: {path}: not fixed: the file differs from the checked text"
            ),
            Err(error) => {
                crate::eprintln_safe!("ry: {path}: not fixed: {error}");
                summary.failed += 1;
            }
        }
    }
    wrote
}

/// Replace the file at `path` (through a symlink, its target) with
/// `contents`, keeping its permissions, but only while its bytes still
/// equal `checked`; `Ok(false)` when they do not. The new text is staged
/// in a fresh sibling temporary file, flushed, and renamed over the
/// target, so a reader sees the old or the new file whole. A save that
/// lands between the last comparison and the rename is still lost; only a
/// lock could close that window.
fn write_if_unchanged(path: &Path, checked: &str, contents: &str) -> std::io::Result<bool> {
    use std::io::Write as _;
    let unchanged =
        |target: &Path| Ok::<_, std::io::Error>(std::fs::read(target)? == checked.as_bytes());
    let target = std::fs::canonicalize(path)?;
    if std::fs::metadata(&target)?.permissions().readonly() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "file is read-only",
        ));
    }
    if !unchanged(&target)? {
        return Ok(false);
    }
    let directory = target.parent().unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    staged.write_all(contents.as_bytes())?;
    staged.as_file().sync_all()?;
    let permissions = std::fs::metadata(&target)?.permissions();
    if permissions.readonly() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "file is read-only",
        ));
    }
    std::fs::set_permissions(staged.path(), permissions)?;
    // An editor may have saved since the first comparison.
    if !unchanged(&target)? {
        return Ok(false);
    }
    staged.persist(&target).map_err(|error| error.error)?;
    Ok(true)
}
