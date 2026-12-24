//! Shared diagnostic post-processing for `ry check` and the LSP server.
//!
//! Both frontends apply the stages in this order:
//!
//!   1. inline suppression comments (`# ry: ignore`, `# noqa`, ...)
//!   2. severity filter (select/ignore/error/warn)
//!   3. confidence demotion of package non-source paths
//!   4. baseline subtraction
//!   5. min-confidence threshold
//!
//! The order is observable because `subtract_baseline` consumes counts
//! per `(path, code, message)` key in vector order. Suppression and the
//! severity filter run first so a dropped diagnostic never consumes a
//! count its identical twin needs. The threshold runs after, so a
//! below-threshold diagnostic does consume one.
//! [`PostProcess::pre_demotion`] runs steps 1-2 per file, and
//! [`PostProcess::post_demotion`] runs steps 3-5 on the collected result.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::Path;

use ry_config::Baseline;
use ry_core::ast::{Expr, Stmt};
use ry_core::walk::{AstNode, Descend, Walk, walk_stmts};
use ry_core::{SourceFile, Span};

use crate::diagnostics::{
    Confidence, Diagnostic, SeverityFilter, Suppression, SuppressionKind, SuppressionOrigin,
};

/// The unused-ignore audit covers only rules whose premise is local syntax.
/// For an inference-dependent rule, a missing diagnostic can mean the
/// analysis lacked a fact, which does not prove the ignore unused.
const UNUSED_IGNORE_AUDITABLE_CODES: &[&str] = &["RY034", "RY102"];

fn unchecked_audit_regions(file: &SourceFile) -> Vec<Span> {
    // The walk visits an assignment before its value, so a directly
    // assigned function is known by the time its `Expr::Function` is reached.
    let mut assigned_functions = HashSet::new();
    let mut unchecked = Vec::new();
    let _ = walk_stmts(
        &file.stmts,
        Walk::ALL,
        |node, _| -> ControlFlow<(), Descend> {
            match node {
                AstNode::Stmt(Stmt::Assign {
                    value: Expr::Function { span, .. },
                    ..
                }) => {
                    assigned_functions.insert(*span);
                }
                AstNode::Expr(Expr::Function { span, .. })
                    if !assigned_functions.contains(span) =>
                {
                    unchecked.push(*span);
                    return ControlFlow::Continue(Descend::Skip);
                }
                AstNode::Expr(Expr::Unknown(span)) => {
                    unchecked.push(*span);
                    return ControlFlow::Continue(Descend::Skip);
                }
                _ => {}
            }
            ControlFlow::Continue(Descend::Into)
        },
    );
    unchecked
}

/// The post-processing configuration shared by the CLI and the LSP.
pub struct PostProcess<'a> {
    pub filter: &'a SeverityFilter,
    pub baseline: Option<&'a Baseline>,
    /// Diagnostics below this confidence are dropped in step 5.
    /// `Confidence::Low` disables the threshold.
    pub min_confidence: Confidence,
    /// Root the baseline's relative paths are resolved against.
    pub repo_root: Option<&'a Path>,
}

impl PostProcess<'_> {
    /// Steps 1-2: drop inline-suppressed diagnostics, then apply the
    /// severity filter. Without a source `file`, suppression is skipped.
    pub fn pre_demotion(
        &self,
        diagnostics: Vec<Diagnostic>,
        path: &str,
        file: Option<&SourceFile>,
    ) -> Vec<Diagnostic> {
        let mut diagnostics = match file {
            Some(file) if crate::has_file_suppression_from_comments(&file.comments) => Vec::new(),
            Some(file) => {
                let directives =
                    crate::parse_suppressions_from_comments(&file.comments, &file.source);
                let audit = self.unused_ignore_diagnostics(&diagnostics, path, file, &directives);
                let mut kept: Vec<_> = diagnostics
                    .into_iter()
                    .filter(|diagnostic| !crate::is_suppressed(diagnostic, &directives))
                    .collect();
                kept.extend(audit);
                kept
            }
            None => diagnostics,
        };
        crate::apply_filter_to_diagnostics(&mut diagnostics, self.filter);
        diagnostics
    }

    fn unused_ignore_diagnostics(
        &self,
        raw: &[Diagnostic],
        path: &str,
        file: &SourceFile,
        directives: &[Suppression],
    ) -> Vec<Diagnostic> {
        if self
            .filter
            .effective(crate::rules::UNUSED_IGNORE, crate::Severity::Warning)
            .is_none()
            || raw.iter().any(|d| d.code == "RY000")
        {
            return Vec::new();
        }
        if !directives.iter().any(|directive| {
            directive.origin == SuppressionOrigin::Ry
                && matches!(directive.kind, SuppressionKind::Selective(_))
        }) {
            return Vec::new();
        }
        // A missing raw finding proves nothing where pass 3 did not visit
        // the source in diagnostic mode. Anonymous function values are
        // traversed for their return signatures with emissions discarded;
        // direct assigned functions and bare function definitions receive
        // a separate diagnostic walk. Unknown AST nodes are also opaque.
        let uncovered = unchecked_audit_regions(file);
        let line_starts = crate::diagnostics::line_starts(&file.source);
        let mut unchecked_lines = vec![false; line_starts.len()];
        for region in uncovered {
            let first = line_starts
                .partition_point(|start| *start <= region.start)
                .saturating_sub(1);
            let last = line_starts
                .partition_point(|start| *start < region.end.max(region.start + 1))
                .saturating_sub(1);
            unchecked_lines[first..=last].fill(true);
        }

        let mut audit = Vec::new();
        for directive in directives {
            if directive.origin != SuppressionOrigin::Ry {
                continue;
            }
            let SuppressionKind::Selective(codes) = &directive.kind else {
                continue;
            };
            if unchecked_lines.get(directive.line).copied().unwrap_or(true)
                || unchecked_lines
                    .get(directive.span.line)
                    .copied()
                    .unwrap_or(true)
            {
                continue;
            }
            for code in codes {
                if !UNUSED_IGNORE_AUDITABLE_CODES.contains(&code.as_str()) {
                    continue;
                }
                let Some(rule) = crate::rules::find(code) else {
                    continue;
                };
                if self.filter.effective(code, rule.default_severity).is_none() {
                    continue;
                }
                if raw
                    .iter()
                    .any(|d| d.code == code && d.span.line == directive.line)
                {
                    continue;
                }
                audit.push(
                    Diagnostic::new(
                        crate::Severity::Warning,
                        directive.span,
                        path,
                        crate::rules::UNUSED_IGNORE,
                        format!("unused ry ignore for `{code}`"),
                    )
                    .with_fix(crate::fixes::remove_ignore_code(
                        &file.source,
                        path,
                        directive,
                        code,
                    )),
                );
            }
        }
        audit
    }

    /// Steps 3-5: demote non-source paths, subtract the baseline, then
    /// apply the min-confidence threshold. The threshold runs after
    /// subtraction so a below-threshold diagnostic still consumes its
    /// baseline count.
    pub fn post_demotion(&self, diagnostics: &mut Vec<Diagnostic>) {
        demote_non_source_paths(diagnostics, self.repo_root);
        if let Some(baseline) = self.baseline {
            ry_config::subtract_baseline(diagnostics, baseline, self.repo_root);
        }
        diagnostics.retain(|diagnostic| diagnostic.confidence >= self.min_confidence);
    }
}

/// Demote diagnostics from a package's non-source trees (`tests/`,
/// `data-raw/`, `demo/`, `vignettes/`, `inst/`) one confidence tier,
/// because CRAN does not ship or check that code first. The package root
/// is the nearest ancestor holding a `DESCRIPTION`. A path with no package
/// root above it is left alone. Relative paths resolve against
/// `repo_root`, or the working directory when it is `None`.
fn demote_non_source_paths(diagnostics: &mut [Diagnostic], repo_root: Option<&Path>) {
    const DEMOTED: [&str; 5] = ["tests", "data-raw", "demo", "vignettes", "inst"];
    for diagnostic in diagnostics {
        let path = Path::new(&diagnostic.path);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            repo_root.unwrap_or_else(|| Path::new(".")).join(path)
        };
        let mut package_root = absolute.parent();
        while let Some(root) = package_root {
            if root.join("DESCRIPTION").is_file() {
                if let Ok(relative) = absolute.strip_prefix(root)
                    && relative.components().any(|component| {
                        component
                            .as_os_str()
                            .to_str()
                            .is_some_and(|name| DEMOTED.contains(&name))
                    })
                {
                    diagnostic.confidence = diagnostic.confidence.demote();
                }
                break;
            }
            package_root = root.parent();
        }
    }
}
