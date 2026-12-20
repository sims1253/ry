//! Cross-file Go-to-Definition and Find-References backed by `ry-checker`'s
//! resolved symbol identity (`SymbolId`).
//!
//! `textDocument/rename` is intentionally out of scope (deferred to Post-1.0).

use super::*;
use crate::positions::{byte_offset_to_position, position_to_byte_offset};
use ry_checker::SymbolLocation;

impl Backend {
    pub(super) fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Option<GotoDefinitionResponse> {
        let position = params.text_document_position_params;
        let path = uri_to_path(&position.text_document.uri);
        if lock(&self.state).analysis_disabled(&path) {
            return None;
        }
        let lsp_location =
            self.with_project_navigation(&path, |cache, sync, checked_files, text| {
                let offset = position_to_byte_offset(
                    text,
                    position.position.line,
                    position.position.character,
                )?;
                cache.goto_definition_with_workspace(&path, offset, sync, |loc, snapshot| {
                    self.symbol_location_to_lsp(loc, snapshot, checked_files)
                })
            })?;
        Some(GotoDefinitionResponse::Scalar(lsp_location))
    }

    pub(super) fn references(&self, params: ReferenceParams) -> Option<Vec<Location>> {
        let position = params.text_document_position;
        let path = uri_to_path(&position.text_document.uri);
        let include_declaration = params.context.include_declaration;
        if lock(&self.state).analysis_disabled(&path) {
            return None;
        }
        let mut locations =
            self.with_project_navigation(&path, |cache, sync, checked_files, text| {
                let offset = position_to_byte_offset(
                    text,
                    position.position.line,
                    position.position.character,
                )?;
                Some(cache.find_references_with_workspace(
                    &path,
                    offset,
                    include_declaration,
                    sync,
                    |loc, snapshot| self.symbol_location_to_lsp(loc, snapshot, checked_files),
                ))
            })?;
        if locations.is_empty() {
            return None;
        }
        locations.sort_by(|a, b| {
            a.uri
                .as_str()
                .cmp(b.uri.as_str())
                .then(a.range.start.line.cmp(&b.range.start.line))
                .then(a.range.start.character.cmp(&b.range.start.character))
                .then(a.range.end.line.cmp(&b.range.end.line))
                .then(a.range.end.character.cmp(&b.range.end.character))
        });
        locations.dedup();
        Some(locations)
    }

    /// Convert a resolved [`SymbolLocation`] into an LSP [`Location`] using
    /// the exact borrowed source snapshot (from `Project::source_text_for` or
    /// `checked_files`), falling back to in-memory `docs`/`disk_files` only if
    /// absent. Never re-reads disk or falls back to an empty string.
    fn symbol_location_to_lsp(
        &self,
        location: &SymbolLocation,
        snapshot_source: Option<&str>,
        checked_files: &HashMap<String, Arc<SourceFile>>,
    ) -> Option<Location> {
        let uri = path_to_uri(&location.path);
        let owned_fallback;
        let source = if let Some(text) = snapshot_source {
            text
        } else if let Some(file) = checked_files.get(&location.path) {
            file.source.as_str()
        } else {
            let state = lock(&self.state);
            owned_fallback = state
                .docs
                .active(&location.path)
                .map(|doc| doc.text.clone())
                .or_else(|| {
                    state
                        .disk_files
                        .get(&location.path)
                        .map(|file| file.source.clone())
                })?;
            owned_fallback.as_str()
        };
        if location.span.start > source.len() || location.span.end > source.len() {
            return None;
        }
        let range = Range {
            start: byte_offset_to_position(source, location.span.start),
            end: byte_offset_to_position(source, location.span.end),
        };
        Some(Location { uri, range })
    }
}
