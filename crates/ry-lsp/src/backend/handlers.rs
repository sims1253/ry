//! LSP request and notification handlers, and the tables that route
//! messages to them. A new request handler takes `&Backend` and its typed
//! params, returns its typed result, and gets one `.on` line below.

use super::*;
use crate::server::{NotificationDispatcher, RequestDispatcher};
use lsp_types::notification::{
    DidChangeConfiguration, DidChangeTextDocument, DidChangeWatchedFiles,
    DidChangeWorkspaceFolders, DidCloseTextDocument, DidOpenTextDocument, Initialized,
};
use lsp_types::request::{
    CodeActionRequest, GotoDefinition, HoverRequest, InlayHintRequest, References, Shutdown,
};

/// Route a request after `initialize`. Each handler runs on its own thread.
pub(crate) fn handle_request(dispatcher: RequestDispatcher<'_>) {
    dispatcher
        .on::<Shutdown>(|backend, ()| backend.shutdown())
        .on::<InlayHintRequest>(Backend::inlay_hint)
        .on::<HoverRequest>(Backend::hover)
        .on::<GotoDefinition>(Backend::goto_definition)
        .on::<References>(Backend::references)
        .on::<CodeActionRequest>(Backend::code_action)
        .finish();
}

/// Route a notification after `initialize`. Each handler runs on the main
/// loop, in arrival order.
pub(crate) fn handle_notification(dispatcher: NotificationDispatcher<'_>) {
    dispatcher
        .on::<Initialized>(Backend::initialized)
        .on::<DidOpenTextDocument>(Backend::did_open)
        .on::<DidChangeTextDocument>(Backend::did_change)
        .on::<DidChangeConfiguration>(Backend::did_change_configuration)
        .on::<DidChangeWorkspaceFolders>(Backend::did_change_workspace_folders)
        .on::<DidChangeWatchedFiles>(Backend::did_change_watched_files)
        .on::<DidCloseTextDocument>(Backend::did_close)
        .finish();
}

impl Backend {
    /// Answer `initialize`. It runs on the main loop, before any other
    /// message is handled.
    pub(crate) fn initialize(&self, params: InitializeParams) -> InitializeResult {
        // Older LSP clients still send `root_uri` without `workspace_folders`.
        #[allow(deprecated)]
        let root = params.root_uri.and_then(|uri| uri_to_file_path(&uri));

        // initializationOptions is the only settings channel Zed can
        // drive, so it must be sufficient on its own. The shape mirrors
        // ruff-vscode's: per-folder settings plus a global fallback.
        let server_settings: ServerSettings = params
            .initialization_options
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let fallback_settings = server_settings
            .settings
            .first()
            .cloned()
            .unwrap_or_else(|| server_settings.global_settings.clone());

        let workspace = params.capabilities.workspace.as_ref();
        let publish_diagnostics = params
            .capabilities
            .text_document
            .as_ref()
            .and_then(|document| document.publish_diagnostics.as_ref());
        let watched_files = workspace.and_then(|w| w.did_change_watched_files.as_ref());
        let supports_workspace_configuration =
            workspace.and_then(|w| w.configuration).unwrap_or(false);
        let supports_diagnostic_data = publish_diagnostics
            .and_then(|diagnostics| diagnostics.data_support)
            .unwrap_or(false);
        let supports_related_information = publish_diagnostics
            .and_then(|diagnostics| diagnostics.related_information)
            .unwrap_or(false);
        let supports_inlay_hint_refresh = workspace
            .and_then(|w| w.inlay_hint.as_ref())
            .and_then(|hints| hints.refresh_support)
            .unwrap_or(false);
        let supports_document_changes = workspace
            .and_then(|w| w.workspace_edit.as_ref())
            .and_then(|edit| edit.document_changes)
            .unwrap_or(false);
        let supports_did_change_watched_files = watched_files
            .and_then(|f| f.dynamic_registration)
            .unwrap_or(false);
        let supports_relative_patterns = watched_files
            .and_then(|f| f.relative_pattern_support)
            .unwrap_or(false);
        let ws_folder_paths: Vec<(usize, PathBuf)> = params
            .workspace_folders
            .as_ref()
            .map(|folders| {
                folders
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, f)| uri_to_file_path(&f.uri).map(|path| (idx, path)))
                    .collect()
            })
            .unwrap_or_default();
        // Without workspace folders, the root is the single folder.
        let ws_folder_paths = match (&root, ws_folder_paths.is_empty()) {
            (Some(root), true) => vec![(0, root.clone())],
            _ => ws_folder_paths,
        };
        let settings = server_settings.clone();
        let fallback_root = root.unwrap_or_default();
        let folder_contexts = load_folder_contexts(&ws_folder_paths, &settings);
        let fallback = FolderAnalysisContext::load(fallback_root, fallback_settings, None);

        let mut state = lock(&self.state);
        state.fallback = fallback;
        state.server_settings = server_settings;
        state.supports_workspace_configuration = supports_workspace_configuration;
        state.supports_document_changes = supports_document_changes;
        state.supports_diagnostic_data = supports_diagnostic_data;
        state.supports_related_information = supports_related_information;
        state.supports_inlay_hint_refresh = supports_inlay_hint_refresh;
        state.supports_did_change_watched_files = supports_did_change_watched_files;
        state.supports_relative_patterns = supports_relative_patterns;
        state.folder_contexts = folder_contexts;
        InitializeResult {
            capabilities: ServerCapabilities {
                // Every position conversion here is UTF-16.
                position_encoding: Some(PositionEncodingKind::UTF16),
                // Edited ranges also drive incremental tree-sitter reparses.
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::INCREMENTAL,
                )),
                // Inlay hints are the primary way users see the checker's
                // inference: R has no annotation syntax to attach types to.
                inlay_hint_provider: Some(OneOf::Left(true)),
                // The inferred type at a use, or a call head's callee.
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                // Cross-file Go-to-Definition and Find-References via resolved
                // symbol identity. Rename is intentionally deferred to Post-1.0.
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                // `# ry: ignore[CODE]` and `# ry: ignore-file` quick fixes.
                code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
                workspace: Some(WorkspaceServerCapabilities {
                    workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                        supported: Some(true),
                        change_notifications: Some(OneOf::Left(true)),
                    }),
                    file_operations: None,
                }),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "ry".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        }
    }

    fn initialized(&self, _: InitializedParams) {
        tracing::info!("ry LSP initialized");

        // If the client supports workspace/configuration, the writer pulls
        // the `ry.*` section before the first scan. This is the primary
        // settings path for VS Code and supersedes initializationOptions.
        let should_pull = lock(&self.state).supports_workspace_configuration;
        // Documents opened meanwhile publish only after the first scan
        // installed their workspace bindings and package metadata.
        self.send(Work::Configure {
            settings: should_pull.then_some(SettingsUpdate::Pull),
            reload: should_pull,
        });
    }

    fn did_open(&self, params: DidOpenTextDocumentParams) {
        let document = params.text_document;
        let path = uri_to_path(&document.uri);
        let mut state = lock(&self.state);
        state.published_generation.remove(&document.uri);
        state
            .docs
            .open(document.uri, document.text, document.version);
        state.diag_generation = state.diag_generation.wrapping_add(1);
        self.send(Work::Publish(path));
    }

    fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri.clone();
        let path = uri_to_path(&uri);
        let version = params.text_document.version;
        let mut state = lock(&self.state);
        if state.docs.change(&uri, params.content_changes, version) {
            state.diag_generation = state.diag_generation.wrapping_add(1);
            self.send(Work::Publish(path));
            #[cfg(feature = "test-util")]
            crate::test_seam::signal(Seam::DidChange);
        }
    }

    fn did_change_configuration(&self, params: DidChangeConfigurationParams) {
        // Pull-capable clients re-pull `ry.*`; others send settings inline.
        let should_pull = lock(&self.state).supports_workspace_configuration;
        let settings = if should_pull {
            Some(SettingsUpdate::Pull)
        } else {
            // The client sent settings inline. They may be wrapped in
            // an outer "ry" key (VS Code) or be the raw ry settings.
            let raw = &params.settings;
            let ry_section = raw.get("ry").unwrap_or(raw);
            serde_json::from_value::<FolderSettings>(ry_section.clone())
                .ok()
                .map(SettingsUpdate::Inline)
        };
        self.send(Work::Configure {
            settings,
            reload: true,
        });
    }

    fn did_change_workspace_folders(&self, params: DidChangeWorkspaceFoldersParams) {
        let paths = |folders: &[WorkspaceFolder]| -> Vec<PathBuf> {
            folders
                .iter()
                .filter_map(|folder| uri_to_file_path(&folder.uri))
                .collect()
        };
        self.send(Work::Folders {
            added: paths(&params.event.added),
            removed: paths(&params.event.removed),
        });
    }

    fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        self.send(Work::Watched(params.changes));
    }

    fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        let path = uri_to_path(&uri);
        let mut state = lock(&self.state);
        state.published_generation.remove(&uri);
        state.docs.close(&uri);
        let shared = state.docs.contains(&path);
        state.diag_generation = state.diag_generation.wrapping_add(1);
        self.send(Work::Closed { uri, path, shared });
    }

    fn shutdown(&self) {
        // Answered once the writer finished its current work, so no
        // publication follows the response.
        let (done, stopped) = crossbeam_channel::bounded(1);
        self.send(Work::Shutdown(done));
        let _ = stopped.recv();
    }

    fn inlay_hint(&self, params: InlayHintParams) -> Option<Vec<InlayHint>> {
        let uri = params.text_document.uri.clone();
        let path = uri_to_path(&uri);
        let range = params.range;

        // Hints are document-local, so they ignore the size and depth caps
        // but not a disabled folder or an unopted report.
        if lock(&self.state).analysis_disabled(&path) {
            return None;
        }

        let mut hints = self.analysis_for(&path)?.hints.clone();

        // Keep the hints inside the requested range.
        hints.retain(|h| {
            let within_start = h.position.line > range.start.line
                || (h.position.line == range.start.line
                    && h.position.character >= range.start.character);
            let within_end = h.position.line < range.end.line
                || (h.position.line == range.end.line
                    && h.position.character <= range.end.character);
            within_start && within_end
        });
        if hints.is_empty() { None } else { Some(hints) }
    }

    fn code_action(&self, params: CodeActionParams) -> Option<CodeActionResponse> {
        if params.context.only.as_ref().is_some_and(|kinds| {
            !kinds
                .iter()
                .any(|kind| *kind == CodeActionKind::EMPTY || *kind == CodeActionKind::QUICKFIX)
        }) {
            return None;
        }
        if !params
            .context
            .diagnostics
            .iter()
            .any(|diag| diag.source.as_deref() == Some("ry"))
        {
            return None;
        }
        let uri = params.text_document.uri.clone();
        let path = uri_to_path(&uri);
        if ry_workspace::reports::is_report_path(std::path::Path::new(&path)) {
            // Masked prose and cell metadata are not editable R source.
            return None;
        }

        // Skip the parse for paths that cannot get actions anyway.
        {
            let state = lock(&self.state);
            if !state.eligibility_for_path(&path) || state.docs.at(&path).len() > 1 {
                return None;
            }
        }
        let Ok((file, _)) = parsed_file(&self.state, &path) else {
            return None;
        };
        let (versioned_edits, required_origin) = {
            let state = lock(&self.state);
            let doc = state.docs.active(&path)?;
            // Another URI at this display path may own the parse, so no
            // edit can be tied to the requesting buffer.
            if !doc
                .parsed
                .as_ref()
                .is_some_and(|parsed| Arc::ptr_eq(parsed, &file))
                || state.docs.at(&path).len() > 1
                || !state.eligibility_for_path(&path)
            {
                return None;
            }
            let expected_generation = state
                .published_generation
                .get(&uri)
                .copied()
                .unwrap_or(state.diag_generation);
            (
                state.supports_document_changes.then_some(doc.version),
                state
                    .supports_diagnostic_data
                    .then(|| diagnostic_origin(&path, doc.version, expected_generation)),
            )
        };

        let diagnostics: Vec<_> = params
            .context
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.source.as_deref() == Some("ry"))
            .filter(|diagnostic| {
                // The origin stamp must match the last publication sent for
                // this URI; a `fix` member may ride along.
                required_origin.as_ref().is_none_or(|origin| {
                    diagnostic.data.as_ref().and_then(|data| data.get("ry")) == origin.get("ry")
                })
            })
            .collect();
        // Stale ranges must not suppress unrelated current lines. Requiring
        // preserved data is safe only for clients that negotiated it.
        if diagnostics.is_empty() {
            return None;
        }

        // One quick fix per suppressible diagnostic, reusing a single parser
        // across the request. Lines that already suppress it get none, and
        // `# ry: ignore-file` is omitted when only unsuppressible codes
        // (`RY112`/`RY113`) are in range (#930).
        // Machine-applicable fixes (#817) come first, and only when the
        // origin check above proved them current.
        let mut actions: CodeActionResponse = if required_origin.is_some() {
            diagnostics
                .iter()
                .filter_map(|diag| crate::diagnostics::make_fix_action(&uri, diag))
                .map(CodeActionOrCommand::CodeAction)
                .collect()
        } else {
            Vec::new()
        };
        let has_suppressible = diagnostics.iter().any(|diag| {
            let code = crate::diagnostics::diag_code_from_lsp(diag);
            code.is_empty() || ry_checker::rules::suppressible(&code)
        });
        if has_suppressible && let Ok(mut parser) = RParser::new() {
            for diag in diagnostics {
                if let Some(action) = make_ignore_action(&uri, diag, &file, &mut parser) {
                    actions.push(CodeActionOrCommand::CodeAction(action));
                }
            }
        }

        if has_suppressible && let Some(action) = make_ignore_file_action(&uri, &file) {
            actions.push(CodeActionOrCommand::CodeAction(action));
        }

        if let Some(version) = versioned_edits {
            for action in &mut actions {
                if let CodeActionOrCommand::CodeAction(action) = action
                    && let Some(edit) = &mut action.edit
                    && let Some(changes) = edit.changes.take()
                {
                    edit.document_changes = Some(DocumentChanges::Edits(
                        changes
                            .into_iter()
                            .map(|(uri, edits)| TextDocumentEdit {
                                text_document: OptionalVersionedTextDocumentIdentifier {
                                    uri,
                                    version: Some(version),
                                },
                                edits: edits.into_iter().map(OneOf::Left).collect(),
                            })
                            .collect(),
                    ));
                }
            }
        }

        if actions.is_empty() {
            None
        } else {
            Some(actions)
        }
    }
}
