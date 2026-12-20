//! LSP backend: `Backend`, `State`, and the request and notification
//! handlers in [`handlers`]. Open documents live in [`documents`]; index
//! maintenance and publication run in [`writer`].

mod documents;
mod handlers;
mod hover;
mod navigation;
mod writer;

use documents::{Analysis, CachedAnalysis, Documents};
use writer::{IndexWriter, SettingsUpdate, Work};

use crate::diagnostics::{
    diagnostic_origin, diagnostic_to_lsp_with_related, make_ignore_action, make_ignore_file_action,
};
use crate::hints::collect_inlay_hints;
use crate::settings::{FolderSettings, ServerSettings};
#[cfg(feature = "test-util")]
use crate::test_seam::Seam;

use crate::server::Client;
use crate::uri::{
    dir_path_to_uri, file_path_to_uri, normalize_path, path_to_uri, uri_file_name,
    uri_to_file_path, uri_to_path,
};
use lsp_types::Diagnostic as LspDiagnostic;
use lsp_types::*;
use ry_checker::Project;
use ry_core::{RParser, SourceFile};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub(crate) use handlers::{handle_notification, handle_request};

#[derive(Clone)]
pub(crate) struct Backend {
    state: Arc<Mutex<State>>,
    writer: crossbeam_channel::Sender<Work>,
}

/// Lock `mutex`. A handler that panicked while holding it left the data
/// usable, as the async mutex this replaced did.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
pub(super) struct State {
    /// Open documents. Each joins the project so cross-file resolution sees
    /// unsaved edits.
    docs: Documents,
    /// Bumped by every document change and every publication pass. A pass
    /// publishes only while its own generation holds, and diagnostic data
    /// carries it so code actions can reject findings from older passes.
    diag_generation: u64,
    /// Last `diag_generation` actually sent via `publishDiagnostics` per URI,
    /// so `code_action` keeps accepting un-republished sibling diagnostics
    /// while still rejecting stale generations on republished files (#1025).
    published_generation: HashMap<Uri, u64>,

    /// Analysis context for files no workspace folder owns. Its `root` is the
    /// client's `rootUri` (empty without one); it is never indexed.
    fallback: FolderAnalysisContext,
    /// The full settings envelope received at initialize; dynamically
    /// added folders take their settings from it.
    server_settings: ServerSettings,
    /// Whether the client supports `workspace/configuration` pull (then
    /// `didChangeConfiguration` re-pulls instead of parsing the payload).
    supports_workspace_configuration: bool,
    /// Whether workspace edits can carry the document version they modify.
    supports_document_changes: bool,
    /// Whether the client preserves diagnostic data in code-action requests.
    supports_diagnostic_data: bool,
    /// Whether the client accepts `relatedInformation` on published diagnostics.
    supports_related_information: bool,
    /// Whether the client re-pulls inlay hints on `workspace/inlayHint/refresh`.
    supports_inlay_hint_refresh: bool,
    /// Whether `workspace/didChangeWatchedFiles` can be registered dynamically.
    supports_did_change_watched_files: bool,
    supports_relative_patterns: bool,

    /// Per-root analysis contexts, ordered by root path length descending
    /// for longest-prefix ownership.
    folder_contexts: Vec<FolderAnalysisContext>,
    /// Notices already sent for the currently installed serialized scopes.
    /// A repaired scope leaves this set on the next context install, so a
    /// later failure can be reported again without repeating unchanged ones.
    notified_degraded_scopes: std::collections::BTreeSet<(PathBuf, ry_workspace::InventoryFailure)>,
    /// On-disk sources discovered by the background indexer, keyed by
    /// absolute path. Open documents shadow these.
    disk_files: HashMap<String, Arc<SourceFile>>,
}

/// The analysis session, editor settings, and package metadata of one
/// folder, so two roots defining the same package differently never collide.
#[derive(Clone, Default)]
pub(super) struct FolderAnalysisContext {
    pub root: PathBuf,
    pub folder_settings: FolderSettings,
    /// Config, stubs, baseline, and excludes, assembled as `ry check` does.
    pub session: ry_workspace::AnalysisSession,
    /// Resolution contexts keyed by package group: each package is its
    /// own library scope.
    pub workspace_contexts: HashMap<Option<PathBuf>, ry_workspace::WorkspaceContext>,
    /// Input keys describing the files and metadata overlays that produced
    /// each entry in `workspace_contexts`. Cleared when config/stubs reload.
    pub workspace_inputs: HashMap<Option<PathBuf>, WorkspaceInputKey>,
    /// Severity filter, per-path rule policy, and confidence threshold
    /// compiled from the session's config and `folder_settings`.
    pub filter: ry_checker::SeverityFilter,
    pub scoped_policy: ry_checker::ScopedRulePolicy,
    pub min_confidence: Option<ry_checker::Confidence>,
    /// One project cache per package group, so packages under one folder
    /// never share top-level bindings. Carried across context rebuilds.
    pub package_caches: HashMap<Option<PathBuf>, Arc<Mutex<ProjectCache>>>,
}

impl FolderAnalysisContext {
    /// Load `root`'s session. A failed reload falls back to `previous` as
    /// [`ry_workspace::AnalysisSession::load`] documents. This reads disk,
    /// so callers run it outside the state lock.
    pub(super) fn load(
        root: PathBuf,
        folder_settings: FolderSettings,
        previous: Option<&FolderAnalysisContext>,
    ) -> Self {
        let spec = session_spec(&root, &folder_settings);
        let loaded = ry_workspace::AnalysisSession::load(&spec, previous.map(|old| &old.session));
        for problem in &loaded.problems {
            log_session_problem(&root, problem);
        }
        let mut ctx = FolderAnalysisContext {
            root,
            folder_settings,
            session: loaded.session,
            workspace_contexts: previous
                .map(|old| old.workspace_contexts.clone())
                .unwrap_or_default(),
            workspace_inputs: HashMap::new(),
            package_caches: previous
                .map(|old| old.package_caches.clone())
                .unwrap_or_default(),
            ..Default::default()
        };
        ctx.refresh_policy();
        // Compile excludes now so an invalid pattern warns at load.
        ctx.session.excludes();
        ctx
    }

    /// Recompile the filter, rule policy, and threshold from the session's
    /// config and the editor settings.
    fn refresh_policy(&mut self) {
        let lint = &self.folder_settings.lint;
        let config = self.session.config();
        self.filter = ry_checker::filter_from_config(&lint.apply(config));
        let protected: Vec<String> = [&lint.error, &lint.warn, &lint.ignore]
            .into_iter()
            .flatten()
            .flatten()
            .cloned()
            .collect();
        self.scoped_policy = ry_checker::ScopedRulePolicy::new(config, &protected);
        self.min_confidence = self.folder_settings.min_confidence;
    }

    /// Post-process through the pipeline `ry check` uses, so the editor
    /// sees what the CLI reports. Scoped rule severities match
    /// `policy_path`; without one, the base filter applies.
    #[allow(clippy::too_many_arguments)]
    fn publish<'a>(
        &self,
        diagnostics: Vec<ry_checker::Diagnostic>,
        path: &str,
        policy_path: Option<&Path>,
        file: &SourceFile,
        origin: Option<serde_json::Value>,
        related_uri: Option<&Uri>,
        resolve_related: &(dyn Fn(&str) -> Option<(Uri, &'a str)> + 'a),
    ) -> Vec<LspDiagnostic> {
        let diagnostics = self.post_process(diagnostics, path, policy_path, Some(file));
        to_lsp(
            &diagnostics,
            &file.source,
            related_uri,
            resolve_related,
            origin,
        )
    }

    /// The RY000 for an open buffer ry cannot parse, which `ry check` lets
    /// through its severity filter and baseline like any file-level finding.
    fn publish_parse_failure(
        &self,
        path: &str,
        text: &str,
        error: ry_core::ParseError,
        origin: Option<serde_json::Value>,
    ) -> Vec<LspDiagnostic> {
        let error = ry_workspace::SourceError::Parse {
            error,
            text: text.to_owned(),
        };
        let diagnostic = ry_checker::frontend::parse_failure(path, &error);
        let diagnostics = self.post_process(vec![diagnostic], path, Some(Path::new(path)), None);
        to_lsp(&diagnostics, text, None, &|_| None, origin)
    }

    fn post_process(
        &self,
        diagnostics: Vec<ry_checker::Diagnostic>,
        path: &str,
        policy_path: Option<&Path>,
        file: Option<&SourceFile>,
    ) -> Vec<ry_checker::Diagnostic> {
        let filter = policy_path.map(|native| self.scoped_policy.filter_for(native, &self.filter));
        let post = ry_checker::PostProcess {
            filter: filter.as_deref().unwrap_or(&self.filter),
            baseline: self.session.baseline(),
            min_confidence: self.min_confidence.unwrap_or(ry_checker::Confidence::Low),
            repo_root: self.session.anchor(),
        };
        let mut diagnostics = post.pre_demotion(diagnostics, path, file);
        post.post_demotion(&mut diagnostics);
        diagnostics
    }
}

/// Convert post-processed diagnostics against `source`, each stamped with
/// the publication's `origin`. A fix rides along in the same `data` only
/// with an origin, so a code action can tell it is current.
fn to_lsp<'a>(
    diagnostics: &[ry_checker::Diagnostic],
    source: &str,
    related_uri: Option<&Uri>,
    resolve_related: &(dyn Fn(&str) -> Option<(Uri, &'a str)> + 'a),
    origin: Option<serde_json::Value>,
) -> Vec<LspDiagnostic> {
    let fixable = origin.is_some() && !crate::diagnostics::has_lone_carriage_return(source);
    diagnostics
        .iter()
        .map(|ry_diagnostic| {
            let mut diagnostic =
                diagnostic_to_lsp_with_related(ry_diagnostic, source, related_uri, resolve_related);
            diagnostic.data = origin.clone().map(|mut data| {
                if fixable && let Some(fix) = crate::diagnostics::fix_data(ry_diagnostic, source) {
                    data["fix"] = fix;
                }
                data
            });
            diagnostic
        })
        .collect()
}

#[derive(Default)]
pub(super) struct ProjectCache {
    project: Project,
    /// Version and snapshot of every installed file. Indexed files all
    /// carry version zero, so `Arc` identity also decides freshness.
    files: HashMap<String, (i32, Arc<SourceFile>)>,
    /// Literal sourced dependency paths observed in the last script-entrypoint
    /// check, used to invalidate the cache when watched non-R dependencies edit.
    script_sourced_paths: HashSet<PathBuf>,
}

pub(super) struct ProjectCheckResult {
    pub diagnostics: Vec<(String, Vec<ry_checker::Diagnostic>)>,
    /// The snapshots this check saw. Publication reads source and comments
    /// from these, never from a newer document.
    files: HashMap<String, Arc<SourceFile>>,
    /// Source files for cross-file `related` locations not present in `files`
    /// (for example, disk-sourced dependencies in script-entrypoint mode),
    /// captured from the same `Project` snapshot without copying source text.
    related_sources: HashMap<String, Arc<SourceFile>>,
}

/// One file fed into a package check: its path, the open document's
/// version (zero for indexed disk files), and the parsed snapshot.
type PackageFile = (String, i32, Arc<SourceFile>);
type GroupCandidates = (Vec<(String, i32)>, Vec<(String, Arc<SourceFile>)>);

/// Inputs synchronized into a [`ProjectCache`] before checking or computing
/// editor facts.
pub(super) struct WorkspaceSync<'a> {
    pub files: Vec<(String, i32, Arc<SourceFile>)>,
    pub user_stubs: Arc<std::collections::BTreeMap<String, ry_typeshed::Typeshed>>,
    pub workspace: ry_workspace::WorkspaceContext,
    pub records: Vec<ry_core::declarations::DeclarationRecord>,
    pub open_paths: &'a HashSet<String>,
    pub script_entrypoint: Option<ry_checker::ScriptEntrypointOptions>,
}

impl ProjectCache {
    fn sync_workspace(&mut self, sync: WorkspaceSync<'_>) -> HashMap<String, Arc<SourceFile>> {
        let WorkspaceSync {
            files,
            user_stubs,
            workspace,
            records,
            open_paths,
            script_entrypoint,
        } = sync;
        let checked_files = files
            .iter()
            .map(|(path, _, file)| (path.clone(), Arc::clone(file)))
            .collect();
        let current_paths: std::collections::HashSet<&str> =
            files.iter().map(|(path, _, _)| path.as_str()).collect();
        let removed: Vec<String> = self
            .files
            .keys()
            .filter(|path| !current_paths.contains(path.as_str()))
            .cloned()
            .collect();
        for path in removed {
            self.project.remove_file(&path);
            self.files.remove(&path);
        }

        self.project.set_user_stubs(user_stubs);
        self.project.set_declaration_records(records);
        self.project.set_open_buffer_paths(open_paths.clone());
        self.project.set_script_entrypoint(script_entrypoint);
        let mut order: Vec<String> = files.iter().map(|(path, _, _)| path.clone()).collect();
        if let Some(root) = workspace.package_root.as_deref() {
            ry_workspace::order_package_paths(root, workspace.package_collate.as_ref(), &mut order);
        }
        ry_checker::frontend::set_workspace_context(&mut self.project, workspace);
        for (path, version, file) in files {
            let changed = self
                .files
                .get(&path)
                .is_none_or(|(cached_version, cached)| {
                    *cached_version != version || !Arc::ptr_eq(cached, &file)
                });
            if changed {
                self.project.update_file(path.clone(), Arc::clone(&file));
                self.files.insert(path, (version, file));
            }
        }
        // `update_file` appends re-added paths at the end, so insertion
        // history would decide which same-named definition wins; the
        // incoming sequence is the canonical one.
        self.project.reorder_files(&order);
        checked_files
    }

    pub(super) fn check_with_workspace(&mut self, sync: WorkspaceSync<'_>) -> ProjectCheckResult {
        let checked_files = self.sync_workspace(sync);
        let mut diagnostics = self.project.check_incremental();
        self.script_sourced_paths = self.project.script_sourced_paths().into_iter().collect();
        ry_checker::append_declaration_diagnostics(
            &mut diagnostics,
            self.project.declaration_findings(),
        );
        let mut related_sources = HashMap::new();
        for (_, file_diags) in &diagnostics {
            for diag in file_diags {
                for related in &diag.related {
                    if !checked_files.contains_key(&related.path)
                        && !related_sources.contains_key(&related.path)
                        && let Some(file) = self.project.source_file_for(&related.path)
                    {
                        related_sources.insert(related.path.clone(), file);
                    }
                }
            }
        }
        ProjectCheckResult {
            diagnostics,
            files: checked_files,
            related_sources,
        }
    }

    pub(super) fn references_script_dep(&self, path: &Path) -> bool {
        self.script_sourced_paths.contains(path)
    }

    pub(super) fn invalidate_script_sources(&mut self) -> Vec<String> {
        self.project.invalidate_script_sources();
        self.files.keys().cloned().collect()
    }

    pub(super) fn editor_facts_for_with_workspace(
        &mut self,
        target_path: &str,
        sync: WorkspaceSync<'_>,
    ) -> ry_checker::project::EditorFacts {
        let _ = self.sync_workspace(sync);
        self.project.editor_facts_for(target_path)
    }

    pub(super) fn goto_definition_with_workspace(
        &mut self,
        target_path: &str,
        byte_offset: usize,
        sync: WorkspaceSync<'_>,
        convert: impl FnOnce(&ry_checker::SymbolLocation, Option<&str>) -> Option<Location>,
    ) -> Option<Location> {
        let _ = self.sync_workspace(sync);
        let location = self.project.goto_definition(target_path, byte_offset)?;
        let source = self.project.source_text_for(&location.path);
        convert(&location, source)
    }

    pub(super) fn find_references_with_workspace(
        &mut self,
        target_path: &str,
        byte_offset: usize,
        include_declaration: bool,
        sync: WorkspaceSync<'_>,
        convert: impl Fn(&ry_checker::SymbolLocation, Option<&str>) -> Option<Location>,
    ) -> Vec<Location> {
        let _ = self.sync_workspace(sync);
        self.project
            .find_references(target_path, byte_offset, include_declaration)
            .into_iter()
            .filter_map(|location| {
                let source = self.project.source_text_for(&location.path);
                convert(&location, source)
            })
            .collect()
    }
}

impl State {
    fn newly_degraded_scopes(&mut self) -> Vec<(PathBuf, ry_workspace::InventoryFailure)> {
        let current: std::collections::BTreeSet<_> = self
            .folder_contexts
            .iter()
            .flat_map(|folder| folder.workspace_contexts.values())
            .flat_map(|context| context.degraded_scopes.iter().cloned())
            .collect();
        let new = current
            .difference(&self.notified_degraded_scopes)
            .cloned()
            .collect();
        self.notified_degraded_scopes = current;
        new
    }

    /// The innermost folder containing `doc_path`.
    pub(super) fn folder_context_for_path(&self, doc_path: &str) -> Option<&FolderAnalysisContext> {
        let path = std::path::Path::new(doc_path);
        self.folder_contexts
            .iter()
            .find(|ctx| path.starts_with(&ctx.root))
    }

    /// The owning folder's context, else the fallback context.
    pub(super) fn context_for_path(&self, doc_path: &str) -> &FolderAnalysisContext {
        self.folder_context_for_path(doc_path)
            .unwrap_or(&self.fallback)
    }

    /// Whether the owning context disabled analysis of `doc_path`: its
    /// folder is set to `enable: false`, it is a non-R metadata file such as
    /// `ry.toml`, `DESCRIPTION`, `NAMESPACE`, or `.Rbuildignore`, or it is a
    /// report and reports are not opted in.
    pub(super) fn analysis_disabled(&self, doc_path: &str) -> bool {
        let path = Path::new(doc_path);
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("ry.toml" | "DESCRIPTION" | "NAMESPACE" | ".Rbuildignore")
        ) {
            return true;
        }
        let ctx = self.context_for_path(doc_path);
        ctx.folder_settings.enable == Some(false)
            || !ry_workspace::DiscoveryLimits::from_config(ctx.session.config()).admits_report(path)
    }

    /// Whether a `disk_files` entry counts against `budget_root`'s
    /// `index.max-files`. Like the walk, each entry counts for its
    /// innermost root only.
    fn entry_consumes_root_budget(&self, existing: &std::path::Path, budget_root: &Path) -> bool {
        existing.starts_with(budget_root)
            && !self.folder_contexts.iter().any(|ctx| {
                ctx.root.as_path() != budget_root
                    && ctx.root.starts_with(budget_root)
                    && existing.starts_with(&ctx.root)
            })
    }

    /// Whether the server analyzes `doc_path`. Beyond a disabled context,
    /// the owning folder's discovery rules apply (excludes, size and depth
    /// caps), so an open buffer cannot add definitions the index omitted.
    /// The size cap measures the open text, which can differ from disk.
    /// Closed paths came through the capped walk and skip it.
    fn eligibility_for_path(&self, doc_path: &str) -> bool {
        let content_len = self.docs.active(doc_path).map(|doc| doc.text.len() as u64);
        self.eligibility_for_path_with_len(doc_path, content_len)
    }

    fn eligibility_for_path_with_len(&self, doc_path: &str, content_len: Option<u64>) -> bool {
        if self.analysis_disabled(doc_path) {
            return false;
        }
        let path = Path::new(doc_path);
        let ctx = self.context_for_path(doc_path);
        if ctx.root.is_empty() || !path.starts_with(&ctx.root) {
            return true;
        }
        ry_workspace::is_file_eligible_with_limits(
            path,
            &ctx.root,
            ctx.session.anchor(),
            ctx.session.excludes(),
            &ry_workspace::DiscoveryLimits::from_config(ctx.session.config()),
            content_len,
        )
    }

    /// Whether any document open at `doc_path` is eligible, each judged by
    /// its own size, so the active text never decides for a sibling.
    fn any_open_source_eligible(&self, doc_path: &str) -> bool {
        match self.docs.at(doc_path) {
            [] => self.eligibility_for_path_with_len(doc_path, None),
            docs => docs.iter().any(|doc| {
                self.eligibility_for_path_with_len(doc_path, Some(doc.text.len() as u64))
            }),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WatchedPaths {
    pub config_paths: Vec<PathBuf>,
    pub baseline_paths: Vec<PathBuf>,
    pub typeshed_dirs: Vec<PathBuf>,
}

fn watch_file_pattern(path: &Path, relative: bool) -> serde_json::Value {
    if relative {
        path.parent()
            .zip(path.file_name())
            .and_then(|(parent, name)| {
                dir_path_to_uri(parent).map(|base| {
                    serde_json::json!({
                        "baseUri": base,
                        "pattern": escape_watch_path(&name.to_string_lossy())
                    })
                })
            })
    } else {
        None
    }
    .unwrap_or_else(|| {
        // String patterns are best effort: clients may only watch
        // workspace files. External watches need RelativePattern.
        let path = path.to_string_lossy();
        let path = if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.into_owned()
        };
        serde_json::json!(escape_watch_path(&path))
    })
}

/// Build the `client/registerCapability` parameters watching standard R
/// workspace metadata/source files plus any configured baseline files,
/// typeshed directories, and custom `configuration` files (kept last).
pub(super) fn build_watcher_registration(
    watched: &WatchedPaths,
    relative: bool,
) -> RegistrationParams {
    let mut watchers = vec![
        serde_json::json!({"globPattern": "**/ry.toml"}),
        serde_json::json!({"globPattern": "**/DESCRIPTION"}),
        serde_json::json!({"globPattern": "**/NAMESPACE"}),
        serde_json::json!({"globPattern": "**/.Rbuildignore"}),
        serde_json::json!({"globPattern": "**/uvr.toml"}),
        serde_json::json!({"globPattern": "**/uvr.lock"}),
        serde_json::json!({"globPattern": "**/rproject.toml"}),
        serde_json::json!({"globPattern": "**/rv.lock"}),
        serde_json::json!({"globPattern": format!(
            "**/src/*.{{{}}}",
            ry_workspace::NATIVE_SOURCE_EXTENSIONS.join(",")
        )}),
        serde_json::json!({"globPattern": "**/*.{rda,RData,rdata}"}),
        // Sources, so edits to unopened files refresh the disk index;
        // per-file walk rules apply when the event is processed.
        serde_json::json!({"globPattern": format!(
            "**/*.{{{}}}",
            ry_workspace::source_extension_globs().collect::<Vec<_>>().join(",")
        )}),
    ];
    for path in &watched.baseline_paths {
        watchers.push(serde_json::json!({"globPattern": watch_file_pattern(path, relative)}));
    }
    for dir in &watched.typeshed_dirs {
        let pattern = if relative {
            dir_path_to_uri(dir).map(|base| {
                serde_json::json!({
                    "baseUri": base,
                    "pattern": "**/*.json"
                })
            })
        } else {
            None
        }
        .unwrap_or_else(|| {
            let path = dir.to_string_lossy();
            let path = if cfg!(windows) {
                path.replace('\\', "/")
            } else {
                path.into_owned()
            };
            serde_json::json!(format!(
                "{}/**/*.json",
                escape_watch_path(path.trim_end_matches('/'))
            ))
        });
        watchers.push(serde_json::json!({"globPattern": pattern}));
    }
    for path in &watched.config_paths {
        watchers.push(serde_json::json!({"globPattern": watch_file_pattern(path, relative)}));
    }
    let registration = Registration {
        id: "ry-workspace-watcher".into(),
        method: "workspace/didChangeWatchedFiles".into(),
        register_options: Some(serde_json::json!({"watchers": watchers})),
    };
    RegistrationParams {
        registrations: vec![registration],
    }
}

/// Return the AST of the document `path` analyzes, with the exact text it
/// was parsed from, so position conversions always match the AST's spans.
/// Parsing runs outside the state lock.
fn parsed_file(state: &Mutex<State>, path: &str) -> Result<(Arc<SourceFile>, String), Unparsed> {
    loop {
        let (edit, text, old_tree, native) = {
            let state = lock(state);
            let doc = state.docs.active(path).ok_or(Unparsed::Closed)?;
            if let Some(file) = &doc.parsed {
                return Ok((Arc::clone(file), doc.text.clone()));
            }
            (
                doc.edit,
                doc.text.clone(),
                doc.tree.clone(),
                doc.native.clone(),
            )
        };
        // A test can park here to land a newer edit before this parse
        // installs. The edit check below then rejects it.
        #[cfg(feature = "test-util")]
        let paused_parse = crate::test_seam::pause(Seam::Parse);
        let result = RParser::new().and_then(|mut parser| {
            ry_workspace::reports::parse_source_with_tree(
                &mut parser,
                path,
                &text,
                old_tree.as_ref(),
            )
        });
        let (mut parsed, new_tree) = match result {
            Ok(parsed) => parsed,
            Err(error) => return Err(Unparsed::Failed { text, error }),
        };
        parsed.native_path = native;
        let mut state = lock(state);
        // A concurrent parse of the same edit may have landed first. Keep
        // its AST, because callers compare ASTs by pointer.
        let stored = state
            .docs
            .active_mut(path)
            .filter(|doc| doc.edit == edit)
            .map(|doc| {
                if doc.parsed.is_none() && new_tree.is_some() {
                    doc.tree = new_tree;
                }
                Arc::clone(doc.parsed.get_or_insert_with(|| Arc::new(parsed)))
            });
        #[cfg(feature = "test-util")]
        if paused_parse {
            crate::test_seam::landed(Seam::Parse);
        }
        if let Some(file) = stored {
            return Ok((file, text));
        }
    }
}

/// Why [`parsed_file`] returned no AST.
#[derive(Debug)]
enum Unparsed {
    /// The path is not open.
    Closed,
    /// The parser rejected `text`, the document's text at the time.
    Failed {
        text: String,
        error: ry_core::ParseError,
    },
}

impl Backend {
    /// A backend with empty state and its index writer running.
    pub(crate) fn new(client: Client) -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new(State::default()));
        let (writer, work) = crossbeam_channel::unbounded();
        let index_writer = IndexWriter::new(client, Arc::clone(&state), work);
        crate::server::try_spawn("ry-lsp-index-writer", move || index_writer.run())?;
        Ok(Backend { state, writer })
    }

    /// Queue work for the index writer. Handlers that changed document
    /// state call this while still holding the state lock, so a pass never
    /// observes the change without its queued follow-up.
    fn send(&self, work: Work) {
        // The writer stops only at shutdown, after which nothing is owed.
        let _ = self.writer.send(work);
    }

    /// Run a read-only navigation query against `path`'s resolved project
    /// group (without holding `self.state` across disk I/O or checker work).
    fn with_project_navigation<T>(
        &self,
        path: &str,
        query: impl FnOnce(
            &mut ProjectCache,
            WorkspaceSync<'_>,
            &HashMap<String, Arc<SourceFile>>,
            &str,
        ) -> Option<T>,
    ) -> Option<T> {
        let (generation, user_stubs, eligible, owner_root, candidate_open, candidate_disk) = {
            let state = lock(&self.state);
            let generation = state.diag_generation;
            let stubs = Arc::clone(state.context_for_path(path).session.stubs());
            let eligible = state.docs.active(path).is_some_and(|doc| {
                state.eligibility_for_path_with_len(path, Some(doc.text.len() as u64))
            });
            let owner_root = state
                .folder_context_for_path(path)
                .map(|ctx| ctx.root.clone());
            let (open, disk) = if eligible {
                self.collect_group_candidates(&state, path, &owner_root)
            } else {
                (Vec::new(), Vec::new())
            };
            (generation, stubs, eligible, owner_root, open, disk)
        };
        if !eligible {
            return None;
        }
        let (file, text) = parsed_file(&self.state, path).ok()?;
        let (target_key, sibling_open_paths, group_disk_files) =
            group_candidates(path, &candidate_open, &candidate_disk);
        let mut parsed_siblings = Vec::with_capacity(sibling_open_paths.len());
        for (sibling_path, version) in sibling_open_paths {
            if let Ok((sibling_file, _)) = parsed_file(&self.state, &sibling_path) {
                parsed_siblings.push((sibling_path, version, sibling_file));
            }
        }
        let (
            cache,
            cached_workspace,
            cached_input,
            config,
            fallback_root,
            group_files,
            open_paths,
            colliding,
            metadata_buffers,
        ) = {
            let mut state = lock(&self.state);
            let target_version = state.docs.active(path).map_or(0, |doc| doc.version);
            let open_paths: HashSet<String> = state.docs.paths().into_iter().collect();
            let colliding: HashSet<String> = open_paths
                .iter()
                .filter(|p| state.docs.at(p).len() > 1)
                .cloned()
                .collect();
            let metadata_buffers = snapshot_metadata_buffers(&state);
            let mut group_files = group_disk_files;
            group_files.extend(parsed_siblings);
            group_files.push((path.to_string(), target_version, Arc::clone(&file)));
            group_files.sort_by(|a, b| a.0.cmp(&b.0));

            let state = &mut *state;
            let ctx = match &owner_root {
                Some(root) => state
                    .folder_contexts
                    .iter_mut()
                    .find(|ctx| &ctx.root == root)
                    .unwrap_or(&mut state.fallback),
                None => &mut state.fallback,
            };
            let cache = Arc::clone(ctx.package_caches.entry(target_key.clone()).or_default());
            let cached_workspace = ctx.workspace_contexts.get(&target_key).cloned();
            let cached_input = ctx.workspace_inputs.get(&target_key).cloned();
            let config = ctx.session.config().clone();
            let fallback_root = ctx.root.clone();
            (
                cache,
                cached_workspace,
                cached_input,
                config,
                fallback_root,
                group_files,
                open_paths,
                colliding,
                metadata_buffers,
            )
        };
        let effective_fallback =
            effective_fallback_root(&fallback_root, &group_files).to_path_buf();
        let (workspace, fresh_entry) = {
            let overlays = build_metadata_overlays(metadata_buffers);
            let resolution_root = group_resolution_root(target_key.as_deref(), &effective_fallback);
            if let (Some(cached), Some(input)) = (cached_workspace.as_ref(), cached_input.as_ref())
                && input.matches(&resolution_root, &group_files, &overlays)
            {
                (cached.clone(), None)
            } else {
                let refs: Vec<&SourceFile> =
                    group_files.iter().map(|(_, _, f)| f.as_ref()).collect();
                match resolve_group_live(
                    target_key.as_deref(),
                    &effective_fallback,
                    &refs,
                    &config,
                    &user_stubs,
                    &overlays,
                ) {
                    Ok(context) => {
                        let input_key = WorkspaceInputKey::from_inputs(
                            resolution_root,
                            &group_files,
                            &overlays,
                        );
                        (context.clone(), Some((context, input_key)))
                    }
                    Err(error) => {
                        tracing::warn!(%error, "navigation workspace resolution degraded");
                        (cached_workspace.unwrap_or_default(), None)
                    }
                }
            }
        };
        if let Some((context, input_key)) = fresh_entry {
            let mut state = lock(&self.state);
            if state.diag_generation == generation {
                let state = &mut *state;
                let ctx = match &owner_root {
                    Some(root) => state
                        .folder_contexts
                        .iter_mut()
                        .find(|ctx| &ctx.root == root)
                        .unwrap_or(&mut state.fallback),
                    None => &mut state.fallback,
                };
                if Arc::ptr_eq(ctx.session.stubs(), &user_stubs) {
                    ctx.workspace_contexts.insert(target_key.clone(), context);
                    ctx.workspace_inputs.insert(target_key.clone(), input_key);
                }
            }
        }
        let checked_files: HashMap<String, Arc<SourceFile>> = group_files
            .iter()
            .map(|(p, _, f)| (p.clone(), Arc::clone(f)))
            .collect();
        let mut guard = lock(&cache);
        catch_unwind("editor navigation", || {
            let adoptable: Vec<Arc<SourceFile>> = group_files
                .iter()
                .filter(|(p, _, _)| !colliding.contains(p))
                .map(|(_, _, f)| Arc::clone(f))
                .collect();
            let adopted = ry_checker::frontend::adopted_records(&adoptable, &config);
            let script_entrypoint = ry_checker::frontend::script_entrypoint_options(
                target_key.as_deref(),
                &workspace,
                &config,
                &effective_fallback,
            );
            query(
                &mut guard,
                WorkspaceSync {
                    files: group_files,
                    user_stubs: Arc::clone(&user_stubs),
                    workspace,
                    records: adopted.records,
                    open_paths: &open_paths,
                    script_entrypoint,
                },
                &checked_files,
                &text,
            )
        })?
    }

    fn collect_group_candidates(
        &self,
        state: &State,
        path: &str,
        owner_root: &Option<PathBuf>,
    ) -> GroupCandidates {
        let open: Vec<(String, i32)> = state
            .docs
            .paths()
            .into_iter()
            .filter(|p| {
                p != path
                    && state.folder_context_for_path(p).map(|ctx| ctx.root.clone()) == *owner_root
            })
            .filter_map(|p| {
                let doc = state.docs.active(&p)?;
                state
                    .eligibility_for_path_with_len(&p, Some(doc.text.len() as u64))
                    .then_some((p, doc.version))
            })
            .collect();
        let disk: Vec<(String, Arc<SourceFile>)> = state
            .disk_files
            .iter()
            .filter(|(p, _)| !state.docs.contains(p))
            .filter(|(p, _)| state.eligibility_for_path(p))
            .filter(|(p, _)| {
                state.folder_context_for_path(p).map(|ctx| ctx.root.clone()) == *owner_root
            })
            .map(|(p, f)| (p.clone(), Arc::clone(f)))
            .collect();
        (open, disk)
    }

    /// The inlay hints and per-use facts of `path`, from one capturing pass
    /// with the file's full project/workspace context (`FnTable`,
    /// `WorkspaceContext`, stubs) when eligible, or a single-file pass for
    /// size-gated buffers. Cached per document until the next edit or
    /// publication. Runs on the request's worker, so concurrent requests do
    /// not stall (#930). A checker panic yields `None` rather than an
    /// unanswered request.
    fn analysis_for(&self, path: &str) -> Option<Arc<Analysis>> {
        // Retry if a concurrent `publish_diagnostics` advances `diag_generation`
        // while hints are being computed, so valid hints are not dropped.
        for _attempt in 0..3 {
            let (generation, user_stubs, eligible, owner_root, candidate_open, candidate_disk) = {
                let state = lock(&self.state);
                let generation = state.diag_generation;
                let stubs = state.context_for_path(path).session.stubs();
                if let Some(cached) = state
                    .docs
                    .active(path)
                    .and_then(|doc| doc.analysis.as_ref())
                    && cached.generation == generation
                    && Arc::ptr_eq(&cached.stubs, stubs)
                {
                    return Some(Arc::clone(&cached.analysis));
                }
                let eligible = state.docs.active(path).is_some_and(|doc| {
                    state.eligibility_for_path_with_len(path, Some(doc.text.len() as u64))
                });
                let owner_root = state
                    .folder_context_for_path(path)
                    .map(|ctx| ctx.root.clone());
                let (candidate_open, candidate_disk) = if eligible {
                    self.collect_group_candidates(&state, path, &owner_root)
                } else {
                    (Vec::new(), Vec::new())
                };
                (
                    generation,
                    Arc::clone(stubs),
                    eligible,
                    owner_root,
                    candidate_open,
                    candidate_disk,
                )
            };

            let (file, text) = parsed_file(&self.state, path).ok()?;

            let analysis = if !eligible {
                // Over-cap buffers stay out of project-wide state while still
                // serving local hints and hover.
                catch_unwind("editor analysis", || {
                    let mut checker = ry_checker::Checker::new(path);
                    checker.set_user_stubs(Arc::clone(&user_stubs));
                    checker.enable_assignment_capture();
                    checker.enable_use_capture();
                    checker.check(&file);
                    Analysis {
                        hints: collect_inlay_hints(&checker.take_assignment_types(), &text),
                        uses: checker.take_use_facts(),
                        text,
                    }
                })?
            } else {
                // Group candidate paths using `group_by_package_root`
                // (`analysis_group_key` with per-dir caching) so reports stay
                // isolated and no disk walks run while holding `self.state`.
                let (target_key, sibling_open_paths, group_disk_files) =
                    group_candidates(path, &candidate_open, &candidate_disk);

                let mut parsed_siblings = Vec::with_capacity(sibling_open_paths.len());
                for (sibling_path, version) in sibling_open_paths {
                    if let Ok((sibling_file, _)) = parsed_file(&self.state, &sibling_path) {
                        parsed_siblings.push((sibling_path, version, sibling_file));
                    }
                }
                let (
                    cache,
                    cached_workspace,
                    cached_input,
                    config,
                    fallback_root,
                    group_files,
                    open_paths,
                    colliding,
                    metadata_buffers,
                ) = {
                    let mut state = lock(&self.state);
                    let target_version = state.docs.active(path).map_or(0, |doc| doc.version);
                    let open_paths: HashSet<String> = state.docs.paths().into_iter().collect();
                    let colliding: HashSet<String> = open_paths
                        .iter()
                        .filter(|p| state.docs.at(p).len() > 1)
                        .cloned()
                        .collect();
                    let metadata_buffers = snapshot_metadata_buffers(&state);
                    let mut group_files = group_disk_files;
                    group_files.extend(parsed_siblings);
                    group_files.push((path.to_string(), target_version, Arc::clone(&file)));
                    group_files.sort_by(|a, b| a.0.cmp(&b.0));

                    let state = &mut *state;
                    let ctx = match &owner_root {
                        Some(root) => state
                            .folder_contexts
                            .iter_mut()
                            .find(|ctx| &ctx.root == root)
                            .unwrap_or(&mut state.fallback),
                        None => &mut state.fallback,
                    };
                    let cache =
                        Arc::clone(ctx.package_caches.entry(target_key.clone()).or_default());
                    let cached_workspace = ctx.workspace_contexts.get(&target_key).cloned();
                    let cached_input = ctx.workspace_inputs.get(&target_key).cloned();
                    let config = ctx.session.config().clone();
                    let fallback_root = ctx.root.clone();
                    (
                        cache,
                        cached_workspace,
                        cached_input,
                        config,
                        fallback_root,
                        group_files,
                        open_paths,
                        colliding,
                        metadata_buffers,
                    )
                };

                // Canonicalize overlays and resolve outside the state lock so
                // open buffers and metadata overlays match diagnostics and CLI
                // checks, while skipping re-resolution when inputs match cache.
                let (workspace, fresh_entry) = {
                    let overlays = build_metadata_overlays(metadata_buffers);
                    let effective_fallback = effective_fallback_root(&fallback_root, &group_files);
                    let resolution_root =
                        group_resolution_root(target_key.as_deref(), effective_fallback);
                    let cache_hit = cached_workspace
                        .as_ref()
                        .zip(cached_input.as_ref())
                        .is_some_and(|(_, input)| {
                            input.matches(&resolution_root, &group_files, &overlays)
                        });
                    if cache_hit {
                        (cached_workspace.expect("checked above"), None)
                    } else {
                        let refs: Vec<&SourceFile> =
                            group_files.iter().map(|(_, _, f)| f.as_ref()).collect();
                        match resolve_group_live(
                            target_key.as_deref(),
                            effective_fallback,
                            &refs,
                            &config,
                            &user_stubs,
                            &overlays,
                        ) {
                            Ok(context) => {
                                let input_key = WorkspaceInputKey::from_inputs(
                                    resolution_root,
                                    &group_files,
                                    &overlays,
                                );
                                (context.clone(), Some((context, input_key)))
                            }
                            Err(error) => {
                                tracing::warn!(%error, "editor workspace resolution degraded");
                                (cached_workspace.unwrap_or_default(), None)
                            }
                        }
                    }
                };
                if let Some((context, input_key)) = fresh_entry {
                    let mut state = lock(&self.state);
                    if state.diag_generation == generation {
                        let state = &mut *state;
                        let ctx = match &owner_root {
                            Some(root) => state
                                .folder_contexts
                                .iter_mut()
                                .find(|ctx| &ctx.root == root)
                                .unwrap_or(&mut state.fallback),
                            None => &mut state.fallback,
                        };
                        if Arc::ptr_eq(ctx.session.stubs(), &user_stubs) {
                            ctx.workspace_contexts.insert(target_key.clone(), context);
                            ctx.workspace_inputs.insert(target_key.clone(), input_key);
                        }
                    }
                }

                let mut guard = lock(&cache);
                // A request superseded while it waited for the package lock
                // would compute a result the final guard discards.
                if lock(&self.state).diag_generation != generation {
                    continue;
                }
                catch_unwind("editor analysis", || {
                    let adoptable: Vec<Arc<SourceFile>> = group_files
                        .iter()
                        .filter(|(p, _, _)| !colliding.contains(p))
                        .map(|(_, _, f)| Arc::clone(f))
                        .collect();
                    let adopted = ry_checker::frontend::adopted_records(&adoptable, &config);
                    let script_entrypoint = ry_checker::frontend::script_entrypoint_options(
                        target_key.as_deref(),
                        &workspace,
                        &config,
                        effective_fallback_root(&fallback_root, &group_files),
                    );
                    let facts = guard.editor_facts_for_with_workspace(
                        path,
                        WorkspaceSync {
                            files: group_files,
                            user_stubs: Arc::clone(&user_stubs),
                            workspace,
                            records: adopted.records,
                            open_paths: &open_paths,
                            script_entrypoint,
                        },
                    );
                    Analysis {
                        hints: collect_inlay_hints(&facts.assignments, &text),
                        uses: facts.uses,
                        text,
                    }
                })?
            };

            let mut state = lock(&self.state);
            state.docs.active(path)?;
            if state.diag_generation != generation
                || !Arc::ptr_eq(state.context_for_path(path).session.stubs(), &user_stubs)
            {
                continue;
            }
            let Some(doc) = state.docs.active_mut(path).filter(|doc| {
                doc.parsed
                    .as_ref()
                    .is_some_and(|parsed| Arc::ptr_eq(parsed, &file))
            }) else {
                continue;
            };
            let analysis = Arc::new(analysis);
            doc.analysis = Some(CachedAnalysis {
                generation,
                stubs: user_stubs,
                analysis: Arc::clone(&analysis),
            });
            return Some(analysis);
        }
        None
    }
}

/// Partition candidate open and disk files into the target file's package
/// group.
fn group_candidates(
    path: &str,
    candidate_open: &[(String, i32)],
    candidate_disk: &[(String, Arc<SourceFile>)],
) -> (Option<PathBuf>, Vec<(String, i32)>, Vec<PackageFile>) {
    let open_len = candidate_open.len();
    let mut all_paths: Vec<&str> = Vec::with_capacity(1 + open_len + candidate_disk.len());
    all_paths.push(path);
    for (p, _) in candidate_open {
        all_paths.push(p.as_str());
    }
    for (p, _) in candidate_disk {
        all_paths.push(p.as_str());
    }
    let groups = ry_workspace::group_by_package_root(all_paths);
    let (key, indices) = groups
        .into_iter()
        .find(|(_, idxs)| idxs.contains(&0))
        .unwrap_or((None, vec![0]));
    let mut matched_open = Vec::new();
    let mut matched_disk = Vec::new();
    for idx in indices {
        if idx == 0 {
            continue;
        } else if idx <= open_len {
            matched_open.push(candidate_open[idx - 1].clone());
        } else {
            let (p, f) = &candidate_disk[idx - 1 - open_len];
            matched_disk.push((p.clone(), 0, Arc::clone(f)));
        }
    }
    (key, matched_open, matched_disk)
}

/// Run an editor request computation, turning a panic into `None` after
/// logging it under `label`.
fn catch_unwind<T>(label: &str, f: impl FnOnce() -> T) -> Option<T> {
    crate::server::contain(label, f)
}

fn watched_paths(state: &State) -> WatchedPaths {
    let mut config_paths: Vec<_> = state
        .folder_contexts
        .iter()
        .filter_map(|ctx| {
            let path = ctx.folder_settings.configuration.as_ref()?;
            Some(normalize_path(&ctx.root.join(path)))
        })
        .collect();
    config_paths.sort();
    config_paths.dedup();

    let all_contexts = state
        .folder_contexts
        .iter()
        .chain(std::iter::once(&state.fallback));
    let mut baseline_paths: Vec<PathBuf> = Vec::new();
    let mut typeshed_dirs: Vec<PathBuf> = Vec::new();
    for ctx in all_contexts {
        let config = ctx.session.config();
        if let Some(baseline) = &config.baseline {
            baseline_paths.push(normalize_path(baseline));
        }
        for dir in &config.typeshed {
            typeshed_dirs.push(normalize_path(dir));
        }
    }
    baseline_paths.sort();
    baseline_paths.dedup();
    typeshed_dirs.sort();
    typeshed_dirs.dedup();

    WatchedPaths {
        config_paths,
        baseline_paths,
        typeshed_dirs,
    }
}

/// Lightweight key describing the files and metadata overlays that produced
/// a cached [`ry_workspace::WorkspaceContext`]. Files are tracked with `Weak`
/// pointers so the cache never retains stale ASTs.
#[derive(Clone)]
pub(super) struct WorkspaceInputKey {
    resolution_root: PathBuf,
    files: Vec<(String, i32, std::sync::Weak<SourceFile>)>,
    description_overlay: Option<String>,
    namespace_overlay: Option<String>,
}

impl WorkspaceInputKey {
    pub(super) fn from_inputs(
        resolution_root: PathBuf,
        files: &[PackageFile],
        overlays: &ry_workspace::MetadataOverlays,
    ) -> Self {
        let description_overlay = overlays.get(&resolution_root.join("DESCRIPTION")).cloned();
        let namespace_overlay = overlays.get(&resolution_root.join("NAMESPACE")).cloned();
        let files = files
            .iter()
            .map(|(path, version, file)| (path.clone(), *version, Arc::downgrade(file)))
            .collect();
        Self {
            resolution_root,
            files,
            description_overlay,
            namespace_overlay,
        }
    }

    pub(super) fn matches(
        &self,
        resolution_root: &Path,
        files: &[PackageFile],
        overlays: &ry_workspace::MetadataOverlays,
    ) -> bool {
        if self.resolution_root != resolution_root || self.files.len() != files.len() {
            return false;
        }
        if self.description_overlay.as_deref()
            != overlays
                .get(&resolution_root.join("DESCRIPTION"))
                .map(String::as_str)
            || self.namespace_overlay.as_deref()
                != overlays
                    .get(&resolution_root.join("NAMESPACE"))
                    .map(String::as_str)
        {
            return false;
        }
        self.files.iter().zip(files.iter()).all(
            |((old_path, old_version, old_weak), (new_path, new_version, new_arc))| {
                old_path == new_path
                    && old_version == new_version
                    && old_weak
                        .upgrade()
                        .is_some_and(|old_arc| Arc::ptr_eq(&old_arc, new_arc))
            },
        )
    }
}

/// Snapshot raw unsaved `DESCRIPTION` and `NAMESPACE` buffers without touching
/// the filesystem, so callers can canonicalize keys outside the state lock.
fn snapshot_metadata_buffers(state: &State) -> Vec<(PathBuf, String)> {
    let mut buffers = Vec::new();
    for path_str in state.docs.paths() {
        let Some(doc) = state.docs.active(&path_str) else {
            continue;
        };
        let path = doc
            .native
            .clone()
            .unwrap_or_else(|| PathBuf::from(&path_str));
        if !matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("DESCRIPTION" | "NAMESPACE")
        ) {
            continue;
        }
        buffers.push((path, doc.text.clone()));
    }
    buffers
}

/// Build [`ry_workspace::MetadataOverlays`] from raw buffer snapshots,
/// canonicalizing each parent directory so symlink aliases match package roots.
fn build_metadata_overlays(buffers: Vec<(PathBuf, String)>) -> ry_workspace::MetadataOverlays {
    let mut overlays = ry_workspace::MetadataOverlays::new();
    for (path, text) in buffers {
        let Some(name) = path.file_name() else {
            continue;
        };
        let key = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .and_then(|parent| ry_config::canonical_path(parent).ok())
            .map_or_else(|| path.clone(), |parent| parent.join(name));
        overlays.insert(key, text);
    }
    overlays
}

/// Resolve the effective fallback directory for a group. When `fallback_root`
/// is empty (no workspace folder), derive it from the first file's parent so
/// loose files still receive a populated context.
fn effective_fallback_root<'a>(fallback_root: &'a Path, files: &'a [PackageFile]) -> &'a Path {
    if fallback_root.is_empty()
        && let Some(parent) = files
            .first()
            .and_then(|(path, _, _)| Path::new(path).parent())
            .filter(|parent| !parent.as_os_str().is_empty())
    {
        return parent;
    }
    fallback_root
}

/// Canonical resolution root for `package_root` (or `fallback_root`), matching
/// the canonical keys stored in [`ry_workspace::MetadataOverlays`].
fn group_resolution_root(package_root: Option<&Path>, fallback_root: &Path) -> PathBuf {
    let raw = match package_root {
        Some(path) if ry_workspace::reports::is_report_path(path) => {
            ry_workspace::enclosing_package_root(path)
                .unwrap_or_else(|| fallback_root.to_path_buf())
        }
        Some(path) => path.to_path_buf(),
        None => fallback_root.to_path_buf(),
    };
    if raw.as_os_str().is_empty() {
        raw
    } else {
        ry_config::canonical_path(&raw).unwrap_or(raw)
    }
}

/// Resolve one group's workspace context with live `files` and metadata
/// overlays.
fn resolve_group_live(
    package_root: Option<&Path>,
    effective_fallback: &Path,
    files: &[&SourceFile],
    config: &ry_config::Config,
    stubs: &ry_workspace::UserStubs,
    overlays: &ry_workspace::MetadataOverlays,
) -> Result<ry_workspace::WorkspaceContext, ry_workspace::ResolveError> {
    ry_workspace::resolve_group_with_overlays(
        package_root,
        files.to_vec(),
        config,
        stubs,
        effective_fallback,
        overlays,
    )
}

// LSP does not define literal escaping. Use VS Code/minimatch's bracket
// convention; support for literal brackets varies across client engines.
fn escape_watch_path(path: &str) -> String {
    path.chars()
        .map(|ch| match ch {
            '*' | '?' | '[' | ']' | '{' | '}' => format!("[{ch}]"),
            _ => ch.to_string(),
        })
        .collect()
}

/// The session a folder's settings ask for: the editor's `configuration`
/// file or the nearest `ry.toml`, and its `baseline` as an explicit
/// override, like `--baseline`. A relative path resolves against `root`.
/// Without a root, the config falls back to the defaults and only an
/// absolute `baseline` still applies. Config anchors are normalized to
/// the clean absolute paths client events carry.
pub(super) fn session_spec(root: &Path, settings: &FolderSettings) -> ry_workspace::SessionSpec {
    let rooted = (!root.is_empty()).then_some(root);
    let config = match (rooted, &settings.configuration) {
        (None, _) => ry_workspace::ConfigSource::Defaults,
        (Some(root), Some(path)) => {
            ry_workspace::ConfigSource::File(normalize_path(&root.join(path)))
        }
        (Some(root), None) => ry_workspace::ConfigSource::Discover(normalize_path(root)),
    };
    let baseline = settings
        .baseline
        .as_deref()
        .map(PathBuf::from)
        .and_then(|path| {
            if path.is_absolute() {
                Some(path)
            } else {
                rooted.map(|root| root.join(path))
            }
        });
    ry_workspace::SessionSpec {
        config,
        overrides: ry_config::CliOverrides {
            baseline,
            ..Default::default()
        },
        default_anchor: rooted.map(Path::to_path_buf),
        load_baseline: true,
    }
}

fn log_session_problem(root: &Path, problem: &ry_workspace::SessionProblem) {
    use ry_workspace::SessionProblem;
    let root = root.display();
    match problem {
        SessionProblem::Config(error) => {
            tracing::warn!(root = %root, %error, "failed to load folder config");
        }
        SessionProblem::Stubs(warning) => tracing::warn!(%warning, "user stub load problem"),
        SessionProblem::StubsRetained => tracing::warn!(
            root = %root,
            "every configured typeshed directory failed to load; retaining previous stubs"
        ),
        SessionProblem::Baseline { error, explicit } => {
            tracing::warn!(root = %root, %error, explicit, "failed to load baseline");
        }
    }
}

/// Load one context per workspace folder with its editor settings (by
/// index, else the global ones), innermost roots first.
pub(super) fn load_folder_contexts(
    workspace_folders: &[(usize, PathBuf)],
    server_settings: &ServerSettings,
) -> Vec<FolderAnalysisContext> {
    let mut contexts: Vec<_> = workspace_folders
        .iter()
        .map(|(settings_idx, root)| {
            let settings = server_settings
                .settings
                .get(*settings_idx)
                .cloned()
                .unwrap_or_else(|| server_settings.global_settings.clone());
            FolderAnalysisContext::load(root.clone(), settings, None)
        })
        .collect();
    contexts.sort_by_key(|ctx| std::cmp::Reverse(ctx.root.as_os_str().len()));
    contexts
}

#[cfg(test)]
mod degraded_notice_tests {
    use super::*;

    #[test]
    fn unchanged_scope_does_not_repeat_and_repaired_scope_can_fail_again() {
        let path = PathBuf::from("/project/R/sysdata.rda");
        let failed = ry_workspace::WorkspaceContext {
            degraded_scopes: vec![(
                path.clone(),
                ry_workspace::InventoryFailure::ParserResourceLimit,
            )],
            ..Default::default()
        };
        let mut folder = FolderAnalysisContext::default();
        folder.workspace_contexts.insert(None, failed);
        let mut state = State {
            folder_contexts: vec![folder],
            ..Default::default()
        };
        assert_eq!(state.newly_degraded_scopes().len(), 1);
        assert!(state.newly_degraded_scopes().is_empty());

        state.folder_contexts[0]
            .workspace_contexts
            .insert(None, ry_workspace::WorkspaceContext::default());
        assert!(state.newly_degraded_scopes().is_empty());

        state.folder_contexts[0].workspace_contexts.insert(
            None,
            ry_workspace::WorkspaceContext {
                degraded_scopes: vec![(path, ry_workspace::InventoryFailure::ParserResourceLimit)],
                ..Default::default()
            },
        );
        assert_eq!(state.newly_degraded_scopes().len(), 1);
    }

    #[test]
    fn workspace_input_key_detects_file_and_overlay_changes() {
        let root = PathBuf::from("/project");
        let mut parser = RParser::new().unwrap();
        let path = "/project/R/a.R".to_string();
        let file1 = Arc::new(parser.parse(&path, "x <- 1L\n").unwrap());
        let file2 = Arc::new(parser.parse(&path, "x <- 2L\n").unwrap());
        let files1 = vec![(path.clone(), 1, Arc::clone(&file1))];
        let files1_v2 = vec![(path.clone(), 2, Arc::clone(&file1))];
        let files2 = vec![(path, 1, file2)];

        let overlays_empty = ry_workspace::MetadataOverlays::new();
        let mut overlays_desc = ry_workspace::MetadataOverlays::new();
        overlays_desc.insert(root.join("DESCRIPTION"), "Package: demo\n".to_string());

        let key = WorkspaceInputKey::from_inputs(root.clone(), &files1, &overlays_empty);
        assert!(key.matches(&root, &files1, &overlays_empty));
        assert!(!key.matches(&root, &files1_v2, &overlays_empty));
        assert!(!key.matches(&root, &files2, &overlays_empty));
        assert!(!key.matches(&root, &files1, &overlays_desc));
    }

    #[cfg(unix)]
    #[test]
    fn group_resolution_root_canonicalizes_symlinked_fallback_root() {
        let fixture = ry_testkit::FixtureProject::empty().unwrap();
        let real = fixture.path("real");
        let link = fixture.path("link");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let expected = ry_config::canonical_path(&real).unwrap();
        assert_eq!(group_resolution_root(None, &link), expected);
    }
}
