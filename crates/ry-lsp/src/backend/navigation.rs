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
        let target = self.with_project_navigation(&path, |cache, sync, checked_files, text| {
            let offset =
                position_to_byte_offset(text, position.position.line, position.position.character)?;
            let location = cache.goto_definition_with_workspace(&path, offset, sync)?;
            Some((location, checked_files.clone()))
        })?;
        let (location, checked_files) = target;
        let lsp_location = self.symbol_location_to_lsp(&location, &checked_files)?;
        Some(GotoDefinitionResponse::Scalar(lsp_location))
    }

    pub(super) fn references(&self, params: ReferenceParams) -> Option<Vec<Location>> {
        let position = params.text_document_position;
        let path = uri_to_path(&position.text_document.uri);
        let include_declaration = params.context.include_declaration;
        if lock(&self.state).analysis_disabled(&path) {
            return None;
        }
        let (raw_locations, checked_files) =
            self.with_project_navigation(&path, |cache, sync, checked_files, text| {
                let offset = position_to_byte_offset(
                    text,
                    position.position.line,
                    position.position.character,
                )?;
                let locations =
                    cache.find_references_with_workspace(&path, offset, include_declaration, sync);
                Some((locations, checked_files.clone()))
            })?;
        if raw_locations.is_empty() {
            return None;
        }
        let mut locations: Vec<Location> = raw_locations
            .iter()
            .filter_map(|loc| self.symbol_location_to_lsp(loc, &checked_files))
            .collect();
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
        if locations.is_empty() {
            None
        } else {
            Some(locations)
        }
    }

    /// Convert a resolved [`SymbolLocation`] into an LSP [`Location`] using
    /// the target file's actual source text (open buffer snapshot, indexed
    /// `SourceFile::source`, or a bounded on-disk read for script-entrypoint
    /// sourced files). Never falls back to an empty string.
    fn symbol_location_to_lsp(
        &self,
        location: &SymbolLocation,
        checked_files: &HashMap<String, Arc<SourceFile>>,
    ) -> Option<Location> {
        let uri = path_to_uri(&location.path);
        let source = if let Some(file) = checked_files.get(&location.path) {
            file.source.clone()
        } else {
            let from_state = {
                let state = lock(&self.state);
                state
                    .docs
                    .active(&location.path)
                    .map(|doc| doc.text.clone())
                    .or_else(|| {
                        state
                            .disk_files
                            .get(&location.path)
                            .map(|file| file.source.clone())
                    })
            };
            match from_state {
                Some(text) => text,
                None => read_target_source_from_disk(Path::new(&location.path))?,
            }
        };
        if location.span.start > source.len() || location.span.end > source.len() {
            return None;
        }
        let range = Range {
            start: byte_offset_to_position(&source, location.span.start),
            end: byte_offset_to_position(&source, location.span.end),
        };
        Some(Location { uri, range })
    }
}

/// Read an unopened target file's source text from disk (used when
/// `script-entrypoint` mode jumps to a `source()`d file outside the open
/// workspace index).
fn read_target_source_from_disk(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
        return None;
    }
    let file = ry_workspace::parse_source_file(path, None).ok()?;
    Some(file.source)
}
