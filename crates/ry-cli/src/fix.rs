//! `ry check --fix`: apply safe fixes in place (#817).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use miette::{IntoDiagnostic, Result};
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
    native_paths: &HashMap<String, PathBuf>,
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
        let (Some(source), Some(native)) = (srcs.get(path), native_paths.get(path)) else {
            continue;
        };
        if std::fs::read(native).ok().as_deref() != Some(source.as_bytes()) {
            crate::eprintln_safe!("ry: {path}: not fixed: the file differs from the checked text");
            continue;
        }
        let applied = ry_checker::fixes::apply(source, path, fixes);
        if applied.applied == 0 || applied.source == *source {
            continue;
        }
        write_atomically(native, &applied.source)?;
        *summary.0.entry(path.to_string()).or_default() += applied.applied;
        wrote = true;
    }
    Ok(wrote)
}

/// Replace `path` by renaming a sibling temporary file over it, keeping
/// the original permissions.
fn write_atomically(path: &Path, contents: &str) -> Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| miette::miette!("{}: not a file", path.display()))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(".ry-fix");
    let temporary = path.with_file_name(temporary_name);
    let permissions = std::fs::metadata(path).into_diagnostic()?.permissions();
    let result = std::fs::write(&temporary, contents)
        .and_then(|()| std::fs::set_permissions(&temporary, permissions))
        .and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
        .into_diagnostic()
        .map_err(|error| miette::miette!("{}: cannot write fixes: {error}", path.display()))
}
