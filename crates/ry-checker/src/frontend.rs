//! Inputs the CLI and the language server prepare identically for a
//! [`Project`]: the resolved workspace context and adopted typehint records,
//! and the file-level diagnostics both report the same way.

use crate::{Diagnostic, Project, Severity};
use ry_core::SourceFile;
use ry_core::declarations::DeclarationRecord;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

/// Whether a resolved workspace group should run in isolated
/// script-entrypoint mode rather than pooled-project or package-namespace mode.
pub fn is_script_entrypoint_group(
    key: Option<&Path>,
    workspace: &ry_workspace::WorkspaceContext,
    config: &ry_config::Config,
) -> bool {
    config.script_mode == ry_config::ScriptMode::Entrypoint
        && workspace.package_root.is_none()
        && !key.is_some_and(ry_workspace::reports::is_report_path)
}

/// Build [`crate::ScriptEntrypointOptions`] for a non-package group when
/// `script-mode = "entrypoint"` is enabled, anchoring relative
/// `script-working-dir` values at `config.root` (falling back to
/// `fallback_root` when `config.root` is unset).
pub fn script_entrypoint_options(
    key: Option<&Path>,
    workspace: &ry_workspace::WorkspaceContext,
    config: &ry_config::Config,
    fallback_root: &Path,
) -> Option<crate::ScriptEntrypointOptions> {
    if !is_script_entrypoint_group(key, workspace, config) {
        return None;
    }
    let anchor = || {
        config
            .root
            .clone()
            .unwrap_or_else(|| fallback_root.to_path_buf())
    };
    let working_dir = match &config.script_working_dir {
        Some(dir) if dir.is_absolute() => dir.clone(),
        Some(dir) => anchor().join(dir),
        None => anchor(),
    };
    Some(crate::ScriptEntrypointOptions::new(working_dir))
}

/// Install one package group's resolved workspace context.
pub fn set_workspace_context(project: &mut Project, workspace: ry_workspace::WorkspaceContext) {
    project.set_loaded(workspace.attached_packages);
    project.set_loaded_selections(workspace.attached_selections);
    project.set_bare_loaded(workspace.bare_bindings);
    project.set_external_bindings(workspace.external_bindings);
    project.set_package_facts(workspace.package_facts);
    project.set_imported_from(workspace.imported_bindings);
    project.set_external_s3_methods(workspace.s3_methods);
    project.set_external_s3_method_functions(workspace.s3_method_functions);
    project.set_load_bindings(workspace.load_bindings);
    project.set_degraded_stubs(workspace.stub_drift.into_keys().collect());
    project.set_typeshed_trust(match workspace.typeshed_trust {
        ry_config::TypeshedTrust::Off => None,
        ry_config::TypeshedTrust::Authored => Some(ry_typeshed::ProvenanceTier::Authored),
        ry_config::TypeshedTrust::FormalsAudited => {
            Some(ry_typeshed::ProvenanceTier::FormalsAudited)
        }
        ry_config::TypeshedTrust::Audited => Some(ry_typeshed::ProvenanceTier::Audited),
    });
}

/// Typehint records adopted from a file set, plus one RY117 per display
/// path whose contracts were declined.
#[derive(Default)]
pub struct AdoptedRecords {
    pub records: Vec<DeclarationRecord>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Adopt typehint contracts in `config`'s scope. Attachment uses the display
/// path, so a file is adopted only when its native path is known and that
/// display path names exactly one native source; otherwise contracts in
/// scope under either path are declined and the loss is reported once per
/// display path.
pub fn adopted_records(files: &[Arc<SourceFile>], config: &ry_config::Config) -> AdoptedRecords {
    let Some(scope) = config.annotations.typehint.adopted_scope() else {
        return AdoptedRecords::default();
    };
    let mut display_counts = HashMap::new();
    for file in files {
        *display_counts.entry(file.path.as_str()).or_insert(0usize) += 1;
    }
    let mut result = AdoptedRecords::default();
    let mut ambiguous = BTreeSet::new();
    for file in files {
        let native = file.native_path.as_deref().filter(|native| {
            display_counts[file.path.as_str()] == 1
                && ry_config::unambiguous_native_display_path(native, &file.path)
        });
        if let Some(native) = native {
            result
                .records
                .extend(crate::typehint::read_records_at(file, native, &scope));
        } else if [file.native_or_display_path(), Path::new(&file.path)]
            .into_iter()
            .any(|path| !crate::typehint::read_records_at(file, path, &scope).is_empty())
        {
            // A contract in scope under either spelling is lost; say so.
            ambiguous.insert(file.path.as_str());
        }
    }
    result.diagnostics = ambiguous
        .into_iter()
        .map(ambiguous_typehint_identity)
        .collect();
    result
}

/// The file-level finding for a file ry could not read or parse at all
/// (#743), at the parser's position in the rejected text when it has one:
/// RY000, or RY129 for source nested deeper than ry analyzes (#887).
/// Renderers convert the byte offsets against that text, as for any finding.
pub fn parse_failure(path: &str, error: &ry_workspace::SourceError) -> Diagnostic {
    let (span, message, code) = match error {
        ry_workspace::SourceError::Read(error) => (
            ry_core::Span::new(0, 1, 0, 0),
            format!("cannot read file: {error}; file not checked"),
            "RY000",
        ),
        ry_workspace::SourceError::Parse { error, text } => {
            let (line, col, message, code) = match error {
                ry_core::ParseError::TreeSitter { line, col, message } => {
                    (line, col, message, "RY000")
                }
                ry_core::ParseError::NestingLimit { line, col, message } => {
                    (line, col, message, crate::rules::NESTING_LIMIT)
                }
            };
            let (line, col) = (line.saturating_sub(1), col.saturating_sub(1));
            let line_start: usize = text.split_inclusive('\n').take(line).map(str::len).sum();
            let mut start = (line_start + col).min(text.len());
            while !text.is_char_boundary(start) {
                start -= 1;
            }
            (
                ry_core::Span::new(start, start, line, col),
                format!("{message}; file not checked"),
                code,
            )
        }
    };
    let severity = if code == crate::rules::NESTING_LIMIT {
        Severity::Warning
    } else {
        Severity::Error
    };
    Diagnostic::new(severity, span, path, code, message)
}

/// RY117 for a display path whose native source identity is ambiguous.
pub fn ambiguous_typehint_identity(path: &str) -> Diagnostic {
    Diagnostic::new(
        Severity::Warning,
        ry_core::Span::new(0, 1, 0, 0),
        path,
        "RY117",
        "Native source paths share one display name; typehint attachment is ambiguous and was skipped.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn relative_script_working_dir_anchors_at_config_root() {
        let workspace = ry_workspace::WorkspaceContext::default();
        let config_root = PathBuf::from("/workspace/project");
        let fallback_root = PathBuf::from("/workspace/project/scripts");
        let config = ry_config::Config {
            root: Some(config_root.clone()),
            script_mode: ry_config::ScriptMode::Entrypoint,
            script_working_dir: Some(PathBuf::from("work")),
            ..ry_config::Config::default()
        };

        let options = script_entrypoint_options(None, &workspace, &config, &fallback_root)
            .expect("entrypoint options");
        assert_eq!(options.working_dir, config_root.join("work"));

        // When config.root is unset, fall back to fallback_root.
        let no_root = ry_config::Config {
            root: None,
            ..config.clone()
        };
        let options = script_entrypoint_options(None, &workspace, &no_root, &fallback_root)
            .expect("entrypoint options");
        assert_eq!(options.working_dir, fallback_root.join("work"));

        // Absolute script-working-dir wins over both roots.
        let abs = PathBuf::from("/abs/workdir");
        let abs_cfg = ry_config::Config {
            script_working_dir: Some(abs.clone()),
            ..config
        };
        let options = script_entrypoint_options(None, &workspace, &abs_cfg, &fallback_root)
            .expect("entrypoint options");
        assert_eq!(options.working_dir, abs);
    }
}
