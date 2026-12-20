//! The index writer: the one thread that writes the disk index, the folder
//! analysis contexts, and the publication record, and the only place
//! diagnostics are published.
//!
//! Handlers update open documents themselves, because requests must see
//! the latest buffer, and then queue [`Work`]. Everything that follows
//! from an event runs here, one item at a time, in arrival order, so no
//! write needs a generation guard.

// `lsp_types::Uri` (`fluent_uri::Uri`) caches parsed authority offsets in a
// `Cell`, which does not participate in `Hash` or `Eq`.
#![allow(clippy::mutable_key_type)]

use super::*;
use crate::server::{ClientError, REPLY_LIMIT};
use crossbeam_channel::{Receiver, Sender, unbounded};
use lsp_server::RequestId;
use std::time::Instant;

/// Quiet period after the last publication request before a pass runs.
const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(180);

pub(super) enum Work {
    /// `initialized` or a configuration change: apply the settings, reload
    /// the folder contexts when asked, rescan, and republish open documents.
    Configure {
        settings: Option<SettingsUpdate>,
        reload: bool,
    },
    Folders {
        added: Vec<PathBuf>,
        removed: Vec<PathBuf>,
    },
    Watched(Vec<FileEvent>),
    /// An open document changed.
    Publish(String),
    /// `uri` closed at display path `path`. `shared` when another URI is
    /// still open there.
    Closed {
        uri: Uri,
        path: String,
        shared: bool,
    },
    /// Stop after the work queued before it, dropping any pending pass.
    /// The reply means nothing more will be published.
    Shutdown(Sender<()>),
    /// Panic while handled, so tests can check the writer outlives it.
    #[cfg(test)]
    Panic,
}

pub(super) enum SettingsUpdate {
    /// Pull `workspace/configuration` for the folders installed when the
    /// work runs, so a folder change queued before it is covered.
    Pull,
    /// Settings sent inline by the client apply to every context.
    Inline(FolderSettings),
    /// Panic during `Work::Configure` before `rescan()`, for unit tests.
    #[cfg(test)]
    Panic,
}

/// What was last sent to the client for one URI via
/// `textDocument/publishDiagnostics`.
#[derive(Clone, Debug, PartialEq)]
struct LastPublished {
    version: Option<i32>,
    normalized_diagnostics: Vec<LspDiagnostic>,
}

/// Compare two `data.ry` origin objects ignoring `generation`.
fn ry_origin_eq_without_generation(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    let (Some(l), Some(r)) = (left.as_object(), right.as_object()) else {
        return left == right;
    };
    let l_len = l.len() - usize::from(l.contains_key("generation"));
    let r_len = r.len() - usize::from(r.contains_key("generation"));
    if l_len != r_len {
        return false;
    }
    l.iter()
        .filter(|(k, _)| k.as_str() != "generation")
        .all(|(k, lv)| r.get(k) == Some(lv))
}

fn json_eq_without_ry_generation(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    match (left, right) {
        (serde_json::Value::Object(l), serde_json::Value::Object(r)) => {
            if l.len() != r.len() {
                return false;
            }
            l.iter().all(|(k, lv)| {
                let Some(rv) = r.get(k) else {
                    return false;
                };
                if k == "ry" {
                    ry_origin_eq_without_generation(lv, rv)
                } else {
                    lv == rv
                }
            })
        }
        _ => left == right,
    }
}

fn diagnostic_eq_without_generation(left: &LspDiagnostic, right: &LspDiagnostic) -> bool {
    left.range == right.range
        && left.severity == right.severity
        && left.code == right.code
        && left.code_description == right.code_description
        && left.source == right.source
        && left.message == right.message
        && left.related_information == right.related_information
        && left.tags == right.tags
        && match (&left.data, &right.data) {
            (Some(l), Some(r)) => json_eq_without_ry_generation(l, r),
            (None, None) => true,
            _ => false,
        }
}

impl LastPublished {
    fn matches(&self, version: Option<i32>, diagnostics: &[LspDiagnostic]) -> bool {
        self.version == version
            && self.normalized_diagnostics.len() == diagnostics.len()
            && self
                .normalized_diagnostics
                .iter()
                .zip(diagnostics)
                .all(|(prev, current)| diagnostic_eq_without_generation(prev, current))
    }
}

/// Strip `data.ry.generation` when storing a published snapshot so stored
/// entries stay generation-independent when `publishDiagnostics.dataSupport`
/// is enabled.
fn normalize_for_dedup(diagnostics: &[LspDiagnostic]) -> Vec<LspDiagnostic> {
    diagnostics
        .iter()
        .map(|diag| {
            let mut copy = diag.clone();
            if let Some(serde_json::Value::Object(root)) = &mut copy.data
                && let Some(serde_json::Value::Object(ry)) = root.get_mut("ry")
            {
                ry.remove("generation");
            }
            copy
        })
        .collect()
}

/// What a pass checked for one display path: every destination URI, those
/// that currently carry diagnostics, and notifications actually sent.
struct Published {
    path: String,
    destinations: HashSet<Uri>,
    non_empty: HashSet<Uri>,
    sent: Vec<(Uri, LastPublished)>,
}

/// Replies to asynchronous server-initiated requests routed back from the
/// main loop so the writer never blocks waiting on the client (#976).
enum ClientReply {
    SettingsPulled {
        generation: u64,
        result: Result<Vec<serde_json::Value>, ClientError>,
    },
    WatcherUnregistered {
        generation: u64,
        result: Result<(), ClientError>,
    },
    WatcherRegistered {
        generation: u64,
        result: Result<(), ClientError>,
    },
}

struct PendingPull {
    generation: u64,
    request_id: RequestId,
    scopes: Vec<Option<PathBuf>>,
    reload: bool,
    deadline: Instant,
}

enum WatcherState {
    Idle {
        registered: Option<WatchedPaths>,
        /// Set after a register/unregister timeout when the client may still
        /// have applied the timed-out request. The next refresh runs an
        /// error-tolerant unregister before registering so a slow client never
        /// rejects a duplicate watcher id and a late unregister never leaves
        /// watchers permanently absent.
        uncertain: bool,
    },
    Unregistering {
        generation: u64,
        request_id: RequestId,
        previous: Option<WatchedPaths>,
        desired: WatchedPaths,
        relative: bool,
        tolerate_error: bool,
        deadline: Instant,
    },
    Registering {
        generation: u64,
        request_id: RequestId,
        pending: WatchedPaths,
        desired: WatchedPaths,
        deadline: Instant,
    },
}

impl WatcherState {
    fn deadline(&self) -> Option<Instant> {
        match self {
            WatcherState::Idle { .. } => None,
            WatcherState::Unregistering { deadline, .. }
            | WatcherState::Registering { deadline, .. } => Some(*deadline),
        }
    }

    fn request_id(&self) -> Option<&RequestId> {
        match self {
            WatcherState::Idle { .. } => None,
            WatcherState::Unregistering { request_id, .. }
            | WatcherState::Registering { request_id, .. } => Some(request_id),
        }
    }

    fn is_idle(&self) -> bool {
        matches!(self, WatcherState::Idle { .. })
    }
}

/// Which open paths a deferred rescan should republish once watcher
/// registration settles.
enum PendingRescan {
    AllOpen,
    Filtered(Vec<String>),
}

pub(super) struct IndexWriter {
    client: Client,
    state: Arc<Mutex<State>>,
    work: Receiver<Work>,
    reply_tx: Sender<ClientReply>,
    replies: Receiver<ClientReply>,
    next_generation: u64,
    pending_pull: Option<PendingPull>,
    watcher_state: WatcherState,
    /// Set when a rescan is waiting for an in-flight watcher registration
    /// to finish so disk reads happen after watchers are installed.
    pending_rescan: Option<PendingRescan>,
    /// Paths requested since the last pass, and when the next pass runs.
    pending: HashSet<String>,
    deadline: Option<Instant>,
    /// Passes wait for the first scan so they see the workspace bindings.
    indexed: bool,
    /// URIs whose last publication carried diagnostics, keyed by display
    /// path. A URI that stops receiving publications gets an empty one.
    published_uris: HashMap<String, HashSet<Uri>>,
    /// Last diagnostics and version actually sent per URI, used to skip
    /// redundant `textDocument/publishDiagnostics` notifications (#1025).
    last_published: HashMap<Uri, LastPublished>,
}

impl IndexWriter {
    pub(super) fn new(client: Client, state: Arc<Mutex<State>>, work: Receiver<Work>) -> Self {
        let (reply_tx, replies) = unbounded();
        IndexWriter {
            client,
            state,
            work,
            reply_tx,
            replies,
            next_generation: 0,
            pending_pull: None,
            watcher_state: WatcherState::Idle {
                registered: None,
                uncertain: false,
            },
            pending_rescan: None,
            pending: HashSet::new(),
            deadline: None,
            indexed: false,
            published_uris: HashMap::new(),
            last_published: HashMap::new(),
        }
    }

    fn next_gen(&mut self) -> u64 {
        self.next_generation += 1;
        self.next_generation
    }

    fn next_deadline(&self) -> Option<Instant> {
        [
            self.deadline.filter(|_| self.indexed),
            self.pending_pull.as_ref().map(|pull| pull.deadline),
            self.watcher_state.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Apply one work item; `false` once the writer stopped.
    fn handle_checked(&mut self, work: Work) -> bool {
        let is_configure = matches!(work, Work::Configure { .. });
        match crate::server::contain("index writer work", || self.handle(work)) {
            Some(keep_running) => keep_running,
            None => {
                // If initial `Work::Configure` panicked before `rescan()`,
                // do not leave `self.indexed` permanently false.
                if is_configure {
                    self.indexed = true;
                }
                true
            }
        }
    }

    fn handle_reply_checked(&mut self, reply: ClientReply) {
        if crate::server::contain("index writer client reply", || self.handle_reply(reply))
            .is_none()
            && !self.indexed
            && self.pending_pull.is_none()
            && self.watcher_state.is_idle()
        {
            self.indexed = true;
        }
    }

    /// Process work and async client replies until shutdown or until every
    /// handler is gone. A due pass runs only when no work or reply is queued,
    /// so it never publishes a state a queued event is about to change.
    pub(super) fn run(mut self) {
        loop {
            match self.work.try_recv() {
                Ok(work) => {
                    if !self.handle_checked(work) {
                        return;
                    }
                    continue;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
            if let Ok(reply) = self.replies.try_recv() {
                self.handle_reply_checked(reply);
                continue;
            }
            if let Some(deadline) = self.next_deadline() {
                let now = Instant::now();
                if now >= deadline {
                    self.handle_timeouts(now);
                    continue;
                }
                let timeout = deadline.saturating_duration_since(now);
                crossbeam_channel::select! {
                    recv(self.work) -> msg => match msg {
                        Ok(work) => {
                            if !self.handle_checked(work) {
                                return;
                            }
                        }
                        Err(_) => return,
                    },
                    recv(self.replies) -> msg => if let Ok(reply) = msg {
                        self.handle_reply_checked(reply);
                    },
                    default(timeout) => {
                        self.handle_timeouts(Instant::now());
                    }
                }
            } else {
                crossbeam_channel::select! {
                    recv(self.work) -> msg => match msg {
                        Ok(work) => {
                            if !self.handle_checked(work) {
                                return;
                            }
                        }
                        Err(_) => return,
                    },
                    recv(self.replies) -> msg => if let Ok(reply) = msg {
                        self.handle_reply_checked(reply);
                    },
                }
            }
        }
    }

    fn handle_timeouts(&mut self, now: Instant) {
        if self
            .pending_pull
            .as_ref()
            .is_some_and(|pull| now >= pull.deadline)
            && let Some(pull) = self.pending_pull.take()
        {
            self.client.cancel_pending(&pull.request_id);
            tracing::warn!("workspace/configuration pull failed: no reply within {REPLY_LIMIT:?}");
            if crate::server::contain("index writer configuration fallback", || {
                self.finish_configure(pull.reload);
            })
            .is_none()
            {
                self.indexed = true;
            }
        }
        if self.watcher_state.deadline().is_some_and(|d| now >= d) {
            let state = std::mem::replace(
                &mut self.watcher_state,
                WatcherState::Idle {
                    registered: None,
                    uncertain: true,
                },
            );
            match state {
                WatcherState::Unregistering { request_id, .. } => {
                    self.client.cancel_pending(&request_id);
                    tracing::warn!(
                        "failed to unregister workspace watcher: no reply within {REPLY_LIMIT:?}"
                    );
                    crate::server::contain("index writer deferred rescan", || {
                        self.maybe_finish_rescan();
                    });
                }
                WatcherState::Registering { request_id, .. } => {
                    self.client.cancel_pending(&request_id);
                    tracing::warn!(
                        "failed to register workspace watcher: no reply within {REPLY_LIMIT:?}"
                    );
                    crate::server::contain("index writer deferred rescan", || {
                        self.maybe_finish_rescan();
                    });
                }
                WatcherState::Idle { .. } => {}
            }
        }
        if self.indexed
            && self.deadline.is_some_and(|deadline| now >= deadline)
            && self.work.is_empty()
            && self.replies.is_empty()
        {
            crate::server::contain("index writer publication pass", || {
                self.publish_pass();
            });
        }
    }

    /// Apply one item of work; false once the writer stopped.
    fn handle(&mut self, work: Work) -> bool {
        match work {
            Work::Configure { settings, reload } => match settings {
                Some(SettingsUpdate::Pull) => {
                    self.start_settings_pull(reload);
                }
                Some(SettingsUpdate::Inline(settings)) => {
                    let reload = self.cancel_pending_pull() || reload;
                    self.apply_inline_settings(settings);
                    self.finish_configure(reload);
                }
                #[cfg(test)]
                Some(SettingsUpdate::Panic) => panic!("initial configure panicked before rescan"),
                None => {
                    let reload = self.cancel_pending_pull() || reload;
                    self.finish_configure(reload);
                }
            },
            Work::Folders { added, removed } => self.change_folders(added, removed),
            Work::Watched(changes) => self.watched_files(changes),
            Work::Publish(path) => self.request([path]),
            Work::Closed { uri, path, shared } => self.close(uri, path, shared),
            Work::Shutdown(done) => {
                self.cancel_pending_pull();
                if let Some(id) = self.watcher_state.request_id() {
                    self.client.cancel_pending(id);
                }
                self.watcher_state = WatcherState::Idle {
                    registered: None,
                    uncertain: false,
                };
                let _ = done.send(());
                return false;
            }
            #[cfg(test)]
            Work::Panic => panic!("a work item panicked"),
        }
        true
    }

    fn finish_configure(&mut self, reload: bool) {
        if reload {
            self.reload_folder_contexts();
        }
        self.last_published.clear();
        lock(&self.state).published_generation.clear();
        // Register before the scan reads, so an edit after the read produces
        // an event. If registration is still in flight, defer the scan until
        // it settles without blocking the writer loop.
        self.refresh_watchers();
        self.rescan_or_defer(PendingRescan::AllOpen);
    }

    fn run_rescan(&mut self, republish: PendingRescan) {
        self.rescan();
        let paths = match republish {
            PendingRescan::AllOpen => lock(&self.state).docs.paths(),
            PendingRescan::Filtered(paths) => paths,
        };
        self.request(paths);
    }

    fn rescan_or_defer(&mut self, republish: PendingRescan) {
        if self.watcher_state.is_idle() {
            self.pending_rescan = None;
            self.run_rescan(republish);
        } else {
            self.pending_rescan = Some(republish);
        }
    }

    fn maybe_finish_rescan(&mut self) {
        if self.watcher_state.is_idle()
            && let Some(republish) = self.pending_rescan.take()
        {
            self.run_rescan(republish);
        }
    }

    fn cancel_pending_pull(&mut self) -> bool {
        if let Some(pull) = self.pending_pull.take() {
            self.client.cancel_pending(&pull.request_id);
            pull.reload
        } else {
            false
        }
    }

    fn handle_reply(&mut self, reply: ClientReply) {
        match reply {
            ClientReply::SettingsPulled { generation, result } => {
                if self
                    .pending_pull
                    .as_ref()
                    .is_none_or(|pull| pull.generation != generation)
                {
                    return;
                }
                let pull = self.pending_pull.take().expect("checked above");
                match result {
                    Ok(values) => {
                        let pairs: Vec<_> = pull.scopes.into_iter().zip(values).collect();
                        self.apply_pulled_settings(pairs);
                    }
                    Err(error) => {
                        tracing::warn!("workspace/configuration pull failed: {error}");
                    }
                }
                self.finish_configure(pull.reload);
            }
            ClientReply::WatcherUnregistered { generation, result } => {
                let matches = matches!(
                    self.watcher_state,
                    WatcherState::Unregistering { generation: g, .. } if g == generation
                );
                if !matches {
                    return;
                }
                let WatcherState::Unregistering {
                    previous,
                    desired,
                    relative,
                    tolerate_error,
                    ..
                } = std::mem::replace(
                    &mut self.watcher_state,
                    WatcherState::Idle {
                        registered: None,
                        uncertain: false,
                    },
                )
                else {
                    return;
                };
                match result {
                    Ok(()) => {
                        self.start_register_watchers(desired, relative);
                        self.maybe_finish_rescan();
                    }
                    Err(error) if tolerate_error => {
                        tracing::debug!(
                            %error,
                            "ignoring unregister error while reconciling watcher state"
                        );
                        self.start_register_watchers(desired, relative);
                        self.maybe_finish_rescan();
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to unregister workspace watcher");
                        self.watcher_state = WatcherState::Idle {
                            registered: previous,
                            uncertain: false,
                        };
                        self.maybe_finish_rescan();
                    }
                }
            }
            ClientReply::WatcherRegistered { generation, result } => {
                let matches = matches!(
                    self.watcher_state,
                    WatcherState::Registering { generation: g, .. } if g == generation
                );
                if !matches {
                    return;
                }
                let WatcherState::Registering {
                    pending, desired, ..
                } = std::mem::replace(
                    &mut self.watcher_state,
                    WatcherState::Idle {
                        registered: None,
                        uncertain: false,
                    },
                )
                else {
                    return;
                };
                match result {
                    Ok(()) => {
                        let changed = pending != desired;
                        self.watcher_state = WatcherState::Idle {
                            registered: Some(pending),
                            uncertain: false,
                        };
                        if changed {
                            self.refresh_watchers();
                        }
                        self.maybe_finish_rescan();
                    }
                    Err(error) => {
                        tracing::warn!(%error, "failed to register workspace watcher");
                        self.watcher_state = WatcherState::Idle {
                            registered: None,
                            uncertain: false,
                        };
                        self.maybe_finish_rescan();
                    }
                }
            }
        }
    }

    fn refresh_watchers(&mut self) {
        let (desired, relative) = {
            let state = lock(&self.state);
            if !state.supports_did_change_watched_files {
                return;
            }
            (watched_paths(&state), state.supports_relative_patterns)
        };
        match &mut self.watcher_state {
            WatcherState::Unregistering {
                desired: current,
                relative: current_rel,
                ..
            } => {
                *current = desired;
                *current_rel = relative;
            }
            WatcherState::Registering {
                desired: current, ..
            } => {
                *current = desired;
            }
            WatcherState::Idle {
                registered,
                uncertain,
            } => {
                if !*uncertain && registered.as_ref() == Some(&desired) {
                    return;
                }
                let tolerate_error = *uncertain;
                if let Some(previous) = registered.take() {
                    self.start_unregister_watchers(Some(previous), desired, relative, false);
                } else if tolerate_error {
                    self.start_unregister_watchers(None, desired, relative, true);
                } else {
                    self.start_register_watchers(desired, relative);
                }
            }
        }
    }

    fn start_unregister_watchers(
        &mut self,
        previous: Option<WatchedPaths>,
        desired: WatchedPaths,
        relative: bool,
        tolerate_error: bool,
    ) {
        let generation = self.next_gen();
        let reply_tx = self.reply_tx.clone();
        let params = UnregistrationParams {
            unregisterations: vec![Unregistration {
                id: "ry-workspace-watcher".into(),
                method: "workspace/didChangeWatchedFiles".into(),
            }],
        };
        if let Some(request_id) = self
            .client
            .request_callback::<request::UnregisterCapability>(params, move |result| {
                let _ = reply_tx.send(ClientReply::WatcherUnregistered { generation, result });
            })
        {
            self.watcher_state = WatcherState::Unregistering {
                generation,
                request_id,
                previous,
                desired,
                relative,
                tolerate_error,
                deadline: Instant::now() + REPLY_LIMIT,
            };
        } else {
            self.watcher_state = WatcherState::Idle {
                registered: previous,
                uncertain: tolerate_error,
            };
        }
    }

    fn start_register_watchers(&mut self, desired: WatchedPaths, relative: bool) {
        let generation = self.next_gen();
        let reply_tx = self.reply_tx.clone();
        let params = build_watcher_registration(&desired, relative);
        if let Some(request_id) =
            self.client
                .request_callback::<request::RegisterCapability>(params, move |result| {
                    let _ = reply_tx.send(ClientReply::WatcherRegistered { generation, result });
                })
        {
            self.watcher_state = WatcherState::Registering {
                generation,
                request_id,
                pending: desired.clone(),
                desired,
                deadline: Instant::now() + REPLY_LIMIT,
            };
        } else {
            self.watcher_state = WatcherState::Idle {
                registered: None,
                uncertain: false,
            };
        }
    }

    fn close(&mut self, uri: Uri, path: String, shared: bool) {
        if shared {
            if let Some(uris) = self.published_uris.get_mut(&path) {
                uris.remove(&uri);
                if uris.is_empty() {
                    self.published_uris.remove(&path);
                }
            }
            self.clear([uri]);
            self.request([path]);
            return;
        }
        self.published_uris.remove(&path);
        // The close's empty publication is this path's last word unless
        // another open document requests a pass below.
        self.pending.remove(&path);
        if self.pending.is_empty() {
            self.deadline = None;
        }
        let closed_path = Path::new(&path);
        let is_package_metadata = matches!(
            closed_path.file_name().and_then(|name| name.to_str()),
            Some("DESCRIPTION" | "NAMESPACE")
        );
        if is_package_metadata {
            self.clear([uri]);
            let Some(metadata_dir) = closed_path
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
            else {
                return;
            };
            let canonical_dir = ry_config::canonical_path(metadata_dir)
                .unwrap_or_else(|_| metadata_dir.to_path_buf());
            let has_disk_description = metadata_dir.join("DESCRIPTION").is_file();
            let matching_folder_roots: Vec<PathBuf> = {
                let state = lock(&self.state);
                state
                    .folder_contexts
                    .iter()
                    .filter(|ctx| {
                        ctx.workspace_contexts
                            .contains_key(&Some(canonical_dir.clone()))
                            || ctx.root == metadata_dir
                            || ctx.root == canonical_dir
                    })
                    .map(|ctx| ctx.root.clone())
                    .collect()
            };
            if !has_disk_description && matching_folder_roots.is_empty() {
                return;
            }
            if has_disk_description {
                self.refresh_package_contexts(std::slice::from_ref(&path));
            } else {
                let mut failed = false;
                for folder_root in matching_folder_roots {
                    if !self.refresh_package_context(folder_root, Some(canonical_dir.clone())) {
                        failed = true;
                        break;
                    }
                }
                if failed {
                    self.rescan();
                }
            }
            let under_metadata_dir = |candidate: &str| {
                let p = Path::new(candidate);
                p.starts_with(metadata_dir) || p.starts_with(&canonical_dir)
            };
            let mut to_publish: Vec<String> = lock(&self.state)
                .docs
                .paths()
                .into_iter()
                .filter(|candidate| under_metadata_dir(candidate))
                .collect();
            to_publish.extend(
                self.published_uris
                    .keys()
                    .filter(|candidate| under_metadata_dir(candidate))
                    .cloned(),
            );
            if !to_publish.is_empty() {
                self.request(to_publish);
            }
            return;
        }
        // The last-saved bytes become the indexed snapshot, converging
        // with a fresh server.
        if self.refresh_disk_entry(closed_path) {
            self.refresh_package_contexts(std::slice::from_ref(&path));
        }
        self.clear([uri]);
        // Names the closed buffer defined can change diagnostics in the
        // documents still open.
        let open = lock(&self.state).docs.paths();
        if !open.is_empty() {
            self.request(open);
        }
    }

    fn apply_pulled_settings(&mut self, values: Vec<(Option<PathBuf>, serde_json::Value)>) {
        let mut state = lock(&self.state);
        let state = &mut *state;
        for (root, value) in values {
            let parsed = serde_json::from_value::<FolderSettings>(value).ok();
            let ctx = match &root {
                Some(root) => state
                    .folder_contexts
                    .iter_mut()
                    .find(|ctx| &ctx.root == root),
                None => Some(&mut state.fallback),
            };
            let Some(ctx) = ctx else { continue };
            if let Some(settings) = parsed {
                if root.is_none() {
                    state.server_settings.global_settings = settings.clone();
                }
                ctx.folder_settings = settings;
            }
            ctx.refresh_policy();
        }
    }

    fn apply_inline_settings(&mut self, settings: FolderSettings) {
        let mut state = lock(&self.state);
        let state = &mut *state;
        for ctx in state
            .folder_contexts
            .iter_mut()
            .chain(std::iter::once(&mut state.fallback))
        {
            ctx.folder_settings = settings.clone();
            ctx.refresh_policy();
        }
        state.server_settings.global_settings = settings;
    }

    /// Start an asynchronous `workspace/configuration` pull for each folder
    /// root plus the fallback context, without blocking the index writer (#976).
    fn start_settings_pull(&mut self, reload: bool) {
        let reload = self.cancel_pending_pull() || reload;
        let scopes: Vec<(Option<PathBuf>, PathBuf)> = {
            let state = lock(&self.state);
            state
                .folder_contexts
                .iter()
                .map(|ctx| (Some(ctx.root.clone()), ctx.root.clone()))
                .chain(std::iter::once((None, state.fallback.root.clone())))
                .collect()
        };
        let items = scopes
            .iter()
            .map(|(_, root)| ConfigurationItem {
                scope_uri: file_path_to_uri(root),
                section: Some("ry".to_string()),
            })
            .collect();
        let generation = self.next_gen();
        let reply_tx = self.reply_tx.clone();
        if let Some(request_id) = self
            .client
            .request_callback::<request::WorkspaceConfiguration>(
                ConfigurationParams { items },
                move |result| {
                    let _ = reply_tx.send(ClientReply::SettingsPulled { generation, result });
                },
            )
        {
            self.pending_pull = Some(PendingPull {
                generation,
                request_id,
                scopes: scopes.into_iter().map(|(root, _)| root).collect(),
                reload,
                deadline: Instant::now() + REPLY_LIMIT,
            });
        } else {
            self.finish_configure(reload);
        }
    }

    /// Reload every context outside the state lock; each keeps its last
    /// valid config, baseline, and stubs on failure.
    fn reload_folder_contexts(&self) {
        let (contexts, fallback) = {
            let state = lock(&self.state);
            (state.folder_contexts.clone(), state.fallback.clone())
        };
        let reload = |ctx: &FolderAnalysisContext| {
            FolderAnalysisContext::load(ctx.root.clone(), ctx.folder_settings.clone(), Some(ctx))
        };
        let contexts: Vec<_> = contexts.iter().map(reload).collect();
        let fallback = reload(&fallback);
        let mut state = lock(&self.state);
        state.folder_contexts = contexts;
        state.fallback = fallback;
        tracing::info!("workspace config/baseline reloaded");
    }

    /// Drop everything owned by removed roots, add the new roots, rescan,
    /// and republish what remains.
    fn change_folders(&mut self, added: Vec<PathBuf>, removed: Vec<PathBuf>) {
        let under_removed_root =
            |path: &str| removed.iter().any(|root| Path::new(path).starts_with(root));
        // Clear every URI under a removed root, open or not.
        let (to_clear, to_republish, server_settings) = {
            let state = lock(&self.state);
            let (clear, keep): (Vec<String>, Vec<String>) = state
                .docs
                .paths()
                .into_iter()
                .partition(|path| under_removed_root(path));
            let mut to_clear: HashSet<Uri> = clear
                .iter()
                .flat_map(|path| state.docs.uris(path))
                .collect();
            for (_, uris) in self
                .published_uris
                .iter()
                .filter(|(path, _)| under_removed_root(path))
            {
                to_clear.extend(uris.iter().cloned());
            }
            (to_clear, keep, state.server_settings.clone())
        };
        let had_added = !added.is_empty();
        let added_contexts = if added.is_empty() {
            Vec::new()
        } else {
            let added: Vec<_> = added.into_iter().map(|path| (usize::MAX, path)).collect();
            load_folder_contexts(&added, &server_settings)
        };
        {
            let mut state = lock(&self.state);
            state.disk_files.retain(|path, _| !under_removed_root(path));
            // Replacing removed contexts drops their project caches with
            // them; surviving contexts keep theirs, new ones start fresh.
            state
                .folder_contexts
                .retain(|ctx| !removed.iter().any(|root| root == &ctx.root));
            state.folder_contexts.extend(added_contexts);
            state
                .folder_contexts
                .sort_by_key(|ctx| std::cmp::Reverse(ctx.root.as_os_str().len()));
        }
        self.published_uris
            .retain(|path, _| !under_removed_root(path));
        self.last_published
            .retain(|uri, _| !under_removed_root(&uri_to_path(uri)));
        lock(&self.state)
            .published_generation
            .retain(|uri, _| !under_removed_root(&uri_to_path(uri)));
        self.clear(to_clear);
        if had_added && self.pending_pull.is_some() {
            // Reissue the in-flight pull so newly added folders receive the
            // pulled settings rather than keeping pre-pull global settings.
            self.start_settings_pull(false);
            return;
        }
        self.refresh_watchers();
        self.rescan_or_defer(PendingRescan::Filtered(to_republish));
    }

    /// Reload and rescan when package metadata, data, stub, or config files
    /// change. When only sources changed, refresh their index entries.
    fn watched_files(&mut self, changes: Vec<FileEvent>) {
        // Compare resolved identities: the client may name the configured
        // file through a symlink or a Windows 8.3 alias.
        let identity = |path: PathBuf| ry_config::scoped_path_identity(&path).unwrap_or(path);
        // Release the state lock before resolving, which touches the disk.
        let watched = watched_paths(&lock(&self.state));
        let config_paths: Vec<PathBuf> = watched.config_paths.into_iter().map(identity).collect();
        let baseline_paths: Vec<PathBuf> =
            watched.baseline_paths.into_iter().map(identity).collect();
        let typeshed_dirs: Vec<PathBuf> = watched.typeshed_dirs.into_iter().map(identity).collect();
        let config_or_baseline_changed = changes.iter().any(|change| {
            let name = uri_file_name(&change.uri);
            if name == Some("ry.toml") {
                return true;
            }
            let Some(file_path) = uri_to_file_path(&change.uri) else {
                return false;
            };
            let is_json = name.is_some_and(|n| n.ends_with(".json"));
            if config_paths.is_empty()
                && baseline_paths.is_empty()
                && (!is_json || typeshed_dirs.is_empty())
            {
                return false;
            }
            let resolved = identity(file_path);
            config_paths.contains(&resolved)
                || baseline_paths.contains(&resolved)
                || (is_json && typeshed_dirs.iter().any(|dir| resolved.starts_with(dir)))
        });
        let resolution_changed = config_or_baseline_changed
            || changes.iter().any(|change| {
                let name = uri_file_name(&change.uri);
                let path = change.uri.path().as_str();
                matches!(
                    name,
                    Some(
                        "DESCRIPTION"
                            | "NAMESPACE"
                            | ".Rbuildignore"
                            | "uvr.toml"
                            | "uvr.lock"
                            | "rproject.toml"
                            | "rv.lock"
                    )
                ) || uri_to_file_path(&change.uri).is_some_and(|path| {
                    path.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new("src"))
                        && path
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ry_workspace::NATIVE_SOURCE_EXTENSIONS.contains(&ext)
                            })
                }) || path.ends_with(".rda")
                    || path.ends_with(".RData")
                    || path.ends_with(".rdata")
            });
        let changed_paths: Vec<PathBuf> = changes
            .iter()
            .filter_map(|change| uri_to_file_path(&change.uri))
            .map(identity)
            .collect();
        let sources: Vec<PathBuf> = changes
            .iter()
            .filter_map(|change| uri_to_file_path(&change.uri))
            .filter(|path| ry_workspace::is_source_path(path))
            .collect();
        let candidate_caches: Vec<Arc<Mutex<ProjectCache>>> = if changed_paths.is_empty() {
            Vec::new()
        } else {
            let state = lock(&self.state);
            state
                .folder_contexts
                .iter()
                .chain(std::iter::once(&state.fallback))
                .flat_map(|ctx| ctx.package_caches.values().cloned())
                .collect()
        };
        let mut invalidated_script_files: Vec<String> = Vec::new();
        for cache in candidate_caches {
            let mut guard = lock(&cache);
            if changed_paths
                .iter()
                .any(|path| guard.references_script_dep(path))
            {
                invalidated_script_files.extend(guard.invalidate_script_sources());
            }
        }
        if !resolution_changed && sources.is_empty() && invalidated_script_files.is_empty() {
            return;
        }
        if config_or_baseline_changed {
            self.reload_folder_contexts();
            self.refresh_watchers();
            self.last_published.clear();
            lock(&self.state).published_generation.clear();
        }

        // Closed files to republish alongside every open document.
        let mut publish: Vec<String> = Vec::new();
        if resolution_changed {
            self.rescan();
            publish.extend(self.published_uris.keys().cloned());
        } else {
            for path in sources {
                if self.refresh_disk_entry(&path) {
                    publish.push(path.to_string_lossy().into_owned());
                }
            }
            publish.extend(invalidated_script_files);
            if publish.is_empty() {
                return;
            }
            self.refresh_package_contexts(&publish);
        }
        publish.extend(lock(&self.state).docs.paths());
        self.request(publish);
    }

    /// Index every source under the workspace folders into `disk_files`
    /// and resolve each package group (overlaying eligible open buffers and
    /// open metadata files). The fallback root is never indexed.
    fn rescan(&mut self) {
        self.indexed = true;
        let (roots, open_docs, open_all_paths, metadata_buffers) = {
            let state = lock(&self.state);
            let roots: Vec<_> = state
                .folder_contexts
                .iter()
                .map(|ctx| {
                    (
                        ctx.root.clone(),
                        ctx.session.config_root().map(Path::to_path_buf),
                        ctx.session.config().clone(),
                        Arc::clone(ctx.session.stubs()),
                    )
                })
                .collect();
            let all_paths: HashSet<String> = state.docs.paths().into_iter().collect();
            let open_docs: Vec<(String, i32)> = all_paths
                .iter()
                .filter(|path| state.eligibility_for_path(path))
                .filter_map(|path| Some((path.clone(), state.docs.active(path)?.version)))
                .collect();
            let metadata_buffers = snapshot_metadata_buffers(&state);
            (roots, open_docs, all_paths, metadata_buffers)
        };
        if roots.is_empty() {
            return;
        }
        let overlays = build_metadata_overlays(metadata_buffers);
        let mut parsed_open: HashMap<String, (i32, Arc<SourceFile>)> = HashMap::new();
        for (doc_path, version) in open_docs {
            if let Ok((file, _)) = parsed_file(&self.state, &doc_path) {
                parsed_open.insert(doc_path, (version, file));
            }
        }
        let (disk_files, contexts, truncated) = {
            let mut all_disk_files: HashMap<String, Arc<SourceFile>> = HashMap::new();
            let mut contexts = Vec::new();
            let mut all_truncated: Vec<(PathBuf, ry_workspace::TruncationReport)> = Vec::new();
            for (root, config_root, config, stubs) in &roots {
                let outcome = crate::index::index_workspace(root, config_root.as_deref(), config);
                if let Some(report) = outcome.truncated {
                    all_truncated.push((root.clone(), report));
                }
                // Merge disk files with eligible open buffers (open buffers
                // shadow their disk twins). Each package group resolves
                // against its own root; loose scripts resolve against root.
                let mut merged: Vec<PackageFile> = outcome
                    .files
                    .iter()
                    .filter(|(path, _)| !open_all_paths.contains(path.as_str()))
                    .map(|(path, file)| (path.clone(), 0, Arc::clone(file)))
                    .collect();
                for (path, (version, file)) in &parsed_open {
                    if Path::new(path).starts_with(root) {
                        merged.push((path.clone(), *version, Arc::clone(file)));
                    }
                }
                merged.sort_by(|a, b| a.0.cmp(&b.0));
                let files: Vec<&SourceFile> =
                    merged.iter().map(|(_, _, file)| file.as_ref()).collect();
                let mut folder_contexts = HashMap::new();
                let mut folder_inputs = HashMap::new();
                for group in ry_workspace::resolve_grouped_with_overlays(
                    &files, config, stubs, root, &overlays,
                ) {
                    match group {
                        Ok(group) => {
                            let group_files: Vec<PackageFile> = group
                                .indices
                                .iter()
                                .map(|&idx| merged[idx].clone())
                                .collect();
                            let resolution_root = ry_config::canonical_path(&group.resolution_root)
                                .unwrap_or(group.resolution_root);
                            let input_key = WorkspaceInputKey::from_inputs(
                                resolution_root,
                                &group_files,
                                &overlays,
                            );
                            folder_inputs.insert(group.key.clone(), input_key);
                            folder_contexts.insert(group.key, group.context);
                        }
                        Err(error) => tracing::warn!(%error, "workspace resolution degraded"),
                    }
                }
                contexts.push((root.clone(), folder_contexts, folder_inputs));
                all_disk_files.extend(outcome.files);
            }
            (all_disk_files, contexts, all_truncated)
        };
        #[cfg(feature = "test-util")]
        crate::test_seam::pause(Seam::Scan);
        tracing::info!(
            files = disk_files.len(),
            "background workspace index complete"
        );
        // A cap hit is never silent: a log event per cap plus one
        // user-visible warning per scan.
        for (root, report) in &truncated {
            if report.max_files_hit {
                tracing::warn!(
                    root = %root.display(),
                    cap = "index.max-files",
                    "discovery file-count cap reached; additional R files were not indexed"
                );
            }
            for (path, size) in &report.oversized_files {
                tracing::warn!(
                    root = %root.display(),
                    path = %path.display(),
                    size,
                    cap = "index.max-file-bytes",
                    "file exceeds per-file size cap and was not indexed"
                );
            }
            for dir in &report.depth_pruned_dirs {
                tracing::warn!(
                    root = %root.display(),
                    pruned = %dir.display(),
                    cap = "index.max-depth",
                    "directory depth cap reached; files below were not indexed"
                );
            }
        }
        {
            let mut state = lock(&self.state);
            state.disk_files = disk_files;
            for ctx in &mut state.folder_contexts {
                if let Some((_, wc, inputs)) =
                    contexts.iter().find(|(root, _, _)| root == &ctx.root)
                {
                    ctx.workspace_contexts = wc.clone();
                    ctx.workspace_inputs = inputs.clone();
                }
            }
        }
        self.notify_degraded_scopes();
        if !truncated.is_empty() {
            self.client.log_message(
                MessageType::WARNING,
                "ry: discovery cap reached; some R files were not indexed. See server logs for details (index.max-files / index.max-file-bytes / index.max-depth).",
            );
        }
    }

    /// Refresh one `disk_files` entry with the walk's admission rules and
    /// loader, so a rescan agrees about membership. A missing, inadmissible,
    /// or unreadable file, or one no folder owns, leaves the index. Returns
    /// whether the index changed. An open path is left alone, and a new
    /// entry past `index.max-files` is refused.
    fn refresh_disk_entry(&self, path: &Path) -> bool {
        let path_string = path.to_string_lossy().into_owned();
        let admission = {
            let state = lock(&self.state);
            if state.docs.contains(&path_string) {
                return false;
            }
            state
                .folder_context_for_path(&path_string)
                .filter(|_| state.eligibility_for_path(&path_string))
                .map(WalkAdmission::for_folder)
        };
        let budget = admission
            .as_ref()
            .map(|admission| (admission.root.clone(), admission.limits.max_files));
        let parsed = admission
            .filter(|admission| admission.admits(path))
            .and_then(|_| ry_workspace::parse_source_file(path, None).ok())
            .map(Arc::new);
        let mut state = lock(&self.state);
        match (parsed, budget) {
            (Some(file), Some((budget_root, max_files))) => {
                // `index.max-files` is not a path property: refuse a new
                // entry once the owning root is at its budget, first come
                // first served like the walk.
                let over_budget = !state.disk_files.contains_key(&path_string)
                    && state
                        .disk_files
                        .keys()
                        .filter(|existing| {
                            state.entry_consumes_root_budget(Path::new(existing), &budget_root)
                        })
                        .count()
                        >= max_files;
                if over_budget {
                    tracing::warn!(
                        path = %path_string,
                        root = %budget_root.display(),
                        cap = max_files,
                        "discarding per-file disk refresh over index.max-files"
                    );
                    return false;
                }
                state.disk_files.insert(path_string, file);
            }
            // Inadmissible or unreadable: like the walk, never indexed.
            _ => {
                state.disk_files.remove(&path_string);
            }
        }
        true
    }

    /// Re-resolve the package groups owning `paths` after their disk
    /// entries changed. If one fails, a full rescan resolves every group.
    fn refresh_package_contexts(&mut self, paths: &[String]) {
        let mut groups: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        {
            let state = lock(&self.state);
            for path in paths {
                // The fallback context stores no package contexts.
                let Some(ctx) = state.folder_context_for_path(path) else {
                    continue;
                };
                let group = (
                    ctx.root.clone(),
                    ry_workspace::analysis_group_key(Path::new(path)),
                );
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
        }
        for (folder_root, package_root) in groups {
            if !self.refresh_package_context(folder_root, package_root) {
                self.rescan();
                return;
            }
        }
    }

    /// Resolve and install one package group's context from the folder's
    /// current disk files overlaid with eligible open buffers and open
    /// metadata files. Returns false when resolution failed.
    fn refresh_package_context(&self, folder_root: PathBuf, package_root: Option<PathBuf>) -> bool {
        let (mut candidates, open_to_parse, config, stubs, metadata_buffers) = {
            let state = lock(&self.state);
            let Some(ctx) = state
                .folder_contexts
                .iter()
                .find(|ctx| ctx.root == folder_root)
            else {
                return true;
            };
            let candidates: Vec<PackageFile> = state
                .disk_files
                .iter()
                .filter(|(path, _)| !state.docs.contains(path))
                .filter(|(path, _)| Path::new(path).starts_with(&folder_root))
                .map(|(path, file)| (path.clone(), 0, Arc::clone(file)))
                .collect();
            let open_to_parse: Vec<(String, i32)> = state
                .docs
                .paths()
                .into_iter()
                .filter(|path| {
                    Path::new(path).starts_with(&folder_root) && state.eligibility_for_path(path)
                })
                .filter_map(|path| Some((path.clone(), state.docs.active(&path)?.version)))
                .collect();
            (
                candidates,
                open_to_parse,
                ctx.session.config().clone(),
                Arc::clone(ctx.session.stubs()),
                snapshot_metadata_buffers(&state),
            )
        };
        let overlays = build_metadata_overlays(metadata_buffers);
        for (doc_path, version) in open_to_parse {
            if let Ok((file, _)) = parsed_file(&self.state, &doc_path) {
                candidates.push((doc_path, version, file));
            }
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        let (key, root) = (package_root.clone(), folder_root.clone());
        // Grouping probes the filesystem, so it runs outside the state lock.
        let (context, input_key) = {
            // The full scan's grouping, so a report stays its own group.
            let groups = ry_workspace::group_by_package_root(
                candidates.iter().map(|(path, _, _)| path.as_str()),
            );
            let group_files: Vec<PackageFile> = groups
                .get(&key)
                .into_iter()
                .flatten()
                .map(|&index| candidates[index].clone())
                .collect();
            let refs: Vec<&SourceFile> = group_files
                .iter()
                .map(|(_, _, file)| file.as_ref())
                .collect();
            let effective_fallback = effective_fallback_root(&root, &group_files);
            let resolution_root = group_resolution_root(key.as_deref(), effective_fallback);
            match resolve_group_live(
                key.as_deref(),
                effective_fallback,
                &refs,
                &config,
                &stubs,
                &overlays,
            ) {
                Ok(context) => (
                    context,
                    WorkspaceInputKey::from_inputs(resolution_root, &group_files, &overlays),
                ),
                Err(error) => {
                    tracing::warn!(%error, "incremental workspace resolution degraded");
                    return false;
                }
            }
        };
        if let Some(ctx) = lock(&self.state)
            .folder_contexts
            .iter_mut()
            .find(|ctx| ctx.root == folder_root)
        {
            ctx.workspace_contexts.insert(package_root.clone(), context);
            ctx.workspace_inputs.insert(package_root, input_key);
        }
        self.notify_degraded_scopes();
        true
    }

    /// Log each inventory failure the installed contexts newly report.
    fn notify_degraded_scopes(&self) {
        let newly_degraded = lock(&self.state).newly_degraded_scopes();
        for (path, reason) in &newly_degraded {
            self.client
                .log_message(MessageType::WARNING, reason.notice(path));
        }
    }

    /// Schedule a debounced pass covering `paths`. Every pass publishes all
    /// checked files, so a burst coalesces. With nothing requested, only
    /// dropped URIs are reconciled.
    fn request(&mut self, paths: impl IntoIterator<Item = String>) {
        self.pending.extend(paths);
        if self.pending.is_empty() {
            self.reconcile(&HashSet::new(), Vec::new());
            return;
        }
        self.deadline = Some(Instant::now() + DEBOUNCE);
    }

    fn publish_pass(&mut self) {
        self.deadline = None;
        let requested = std::mem::take(&mut self.pending);
        match self.publish_diagnostics() {
            Some(published) => {
                self.reconcile(&requested, published);
                // A pass follows every change to the index or to an open
                // document, and either can change another file's types.
                // The pass advanced `diag_generation`, so a re-pull misses
                // the hint cache and sees the current state.
                if lock(&self.state).supports_inlay_hint_refresh {
                    // Detached: the writer must not wait on the client.
                    self.client
                        .request_detached::<request::InlayHintRefreshRequest>(());
                }
            }
            // A document changed while the pass ran; the next pass covers
            // these paths too.
            None => self.request(requested),
        }
    }

    /// Check incrementally and publish every checked file, since an edit
    /// can change its cross-file callers. Returns what was published, or
    /// `None` when an edit or queued work made the snapshot stale.
    fn publish_diagnostics(&self) -> Option<Vec<Published>> {
        // Snapshot under the lock, then check without it so a slow check
        // does not block other requests.
        let (
            generation,
            doc_versions,
            supports_diagnostic_data,
            supports_related_information,
            open_uris,
            collision_sources,
        ) = {
            let mut state = lock(&self.state);
            // Handlers queue their work under the lock that applied the
            // document change, so an empty queue means nothing pending
            // can change what this snapshot sees.
            if !self.work.is_empty() || !self.replies.is_empty() {
                return None;
            }
            state.diag_generation = state.diag_generation.wrapping_add(1);
            let paths = state.docs.paths();
            (
                state.diag_generation,
                paths
                    .iter()
                    .filter(|path| state.eligibility_for_path(path))
                    .filter_map(|path| Some((path.clone(), state.docs.active(path)?.version)))
                    .collect::<Vec<_>>(),
                state.supports_diagnostic_data,
                state.supports_related_information,
                // Every open path's URIs and the URI of its active document.
                paths
                    .iter()
                    .filter_map(|path| {
                        let active = state.docs.active(path)?.uri.clone();
                        Some((path.clone(), (state.docs.uris(path), active)))
                    })
                    .collect::<HashMap<_, _>>(),
                // Each colliding path's eligible documents, each judged by
                // its own size.
                paths
                    .iter()
                    .filter(|path| state.docs.at(path).len() > 1)
                    .map(|path| {
                        let eligible: HashMap<Uri, (String, i32)> = state
                            .docs
                            .at(path)
                            .iter()
                            .filter(|doc| {
                                state.eligibility_for_path_with_len(
                                    path,
                                    Some(doc.text.len() as u64),
                                )
                            })
                            .map(|doc| (doc.uri.clone(), (doc.text.clone(), doc.version)))
                            .collect();
                        (path.clone(), state.context_for_path(path).clone(), eligible)
                    })
                    .collect::<Vec<_>>(),
            )
        };

        let mut open_files = Vec::with_capacity(doc_versions.len());
        // Buffers ry cannot parse publish one RY000 each, as in `ry check`.
        let mut unparsed = Vec::new();
        for (doc_path, version) in &doc_versions {
            match parsed_file(&self.state, doc_path) {
                Ok((file, _)) => open_files.push((doc_path.clone(), *version, file)),
                Err(Unparsed::Failed { text, error }) => {
                    unparsed.push((doc_path.clone(), *version, text, error));
                }
                Err(Unparsed::Closed) => {}
            }
        }
        // An open buffer owns its path, eligible or not, so its disk twin
        // never contributes. Sorting by path gives the CLI's order, which
        // decides same-name shadowing. The grouping below keeps it.
        let mut project_files: Vec<(Option<PathBuf>, PackageFile)> = {
            let state = lock(&self.state);
            let disk = state
                .disk_files
                .iter()
                .filter(|(p, _)| !state.docs.contains(p))
                .filter(|(p, _)| state.eligibility_for_path(p))
                .map(|(p, file)| (p.clone(), 0, Arc::clone(file)));
            disk.chain(open_files)
                .map(|file| {
                    let owner = state
                        .folder_context_for_path(&file.0)
                        .map(|ctx| ctx.root.clone());
                    (owner, file)
                })
                .collect()
        };
        project_files.sort_by(|a, b| a.1.0.cmp(&b.1.0));

        // At a colliding display path, each eligible document gets its own
        // RY117 when it has contracts in scope, with its own suppressions
        // and version.
        let mut collision_diagnostics: HashMap<String, HashMap<Uri, Vec<LspDiagnostic>>> =
            HashMap::new();
        for (path, ctx, sources) in collision_sources {
            let mut by_uri = HashMap::new();
            if let Some(scope) = ctx.session.config().annotations.typehint.adopted_scope()
                && !ctx.session.is_excluded(&path)
            {
                for (uri, (text, version)) in sources {
                    if !text.contains("#|") {
                        continue;
                    }
                    let Some(file) = RParser::new().ok().and_then(|mut parser| {
                        ry_workspace::reports::parse_source(&mut parser, &path, &text).ok()
                    }) else {
                        continue;
                    };
                    if ry_checker::typehint::read_records(&file, &scope).is_empty() {
                        continue;
                    }
                    let native = uri_to_file_path(&uri);
                    let warnings = ctx.publish(
                        vec![ry_checker::frontend::ambiguous_typehint_identity(&path)],
                        &path,
                        native.as_deref(),
                        &file,
                        supports_diagnostic_data
                            .then(|| diagnostic_origin(&path, version, generation)),
                        None,
                        &|_| None,
                    );
                    by_uri.insert(uri, warnings);
                }
            }
            collision_diagnostics.insert(path, by_uri);
        }

        // Partition by owning context, then by package group. Each package
        // is its own library scope with its own cache.
        let mut owners: Vec<(Option<PathBuf>, Vec<PackageFile>)> = Vec::new();
        for (owner, file) in project_files {
            match owners.iter_mut().find(|(root, _)| *root == owner) {
                Some((_, files)) => files.push(file),
                None => owners.push((owner, vec![file])),
            }
        }
        let partitions: Vec<(Option<PathBuf>, Option<PathBuf>, Vec<PackageFile>)> = owners
            .into_iter()
            .flat_map(|(owner, files)| {
                let groups =
                    ry_workspace::group_by_package_root(files.iter().map(|file| file.0.as_str()));
                groups
                    .into_iter()
                    .map(|(package_root, indices)| {
                        let files = indices.iter().map(|&index| files[index].clone()).collect();
                        (owner.clone(), package_root, files)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        // Every open buffer, eligible or not, hides its disk copy from box.
        let open_paths: HashSet<String> = open_uris.keys().cloned().collect();

        struct PackageCheckJob {
            owner: Option<PathBuf>,
            ctx: Arc<FolderAnalysisContext>,
            package_root: Option<PathBuf>,
            cached_workspace: Option<ry_workspace::WorkspaceContext>,
            cached_input: Option<WorkspaceInputKey>,
            cache: Arc<Mutex<ProjectCache>>,
            files: Vec<PackageFile>,
        }
        let mut jobs: Vec<PackageCheckJob> = Vec::with_capacity(partitions.len());
        let metadata_buffers = {
            let mut state = lock(&self.state);
            let metadata_buffers = snapshot_metadata_buffers(&state);
            let mut snapshots: HashMap<Option<PathBuf>, Arc<FolderAnalysisContext>> =
                HashMap::new();
            for (owner, package_root, files) in partitions {
                let ctx = match &owner {
                    Some(root) => state
                        .folder_contexts
                        .iter_mut()
                        .find(|ctx| &ctx.root == root),
                    None => Some(&mut state.fallback),
                };
                let Some(ctx) = ctx else {
                    continue;
                };
                let cache = Arc::clone(ctx.package_caches.entry(package_root.clone()).or_default());
                let cached_workspace = ctx.workspace_contexts.get(&package_root).cloned();
                let cached_input = ctx.workspace_inputs.get(&package_root).cloned();
                let ctx = Arc::clone(
                    snapshots
                        .entry(owner.clone())
                        .or_insert_with(|| Arc::new(ctx.clone())),
                );
                jobs.push(PackageCheckJob {
                    owner,
                    ctx,
                    package_root,
                    cached_workspace,
                    cached_input,
                    cache,
                    files,
                });
            }
            metadata_buffers
        };
        let overlays = build_metadata_overlays(metadata_buffers);

        let colliding_paths: HashSet<String> = open_uris
            .iter()
            .filter(|(_, (uris, _))| uris.len() > 1)
            .map(|(path, _)| path.clone())
            .collect();
        let mut all_results: Vec<(Arc<FolderAnalysisContext>, ProjectCheckResult)> = Vec::new();
        let mut updated_contexts: Vec<(
            Option<PathBuf>,
            Option<PathBuf>,
            ry_workspace::WorkspaceContext,
            WorkspaceInputKey,
        )> = Vec::new();
        for job in jobs {
            let effective_fallback = effective_fallback_root(&job.ctx.root, &job.files);
            let resolution_root =
                group_resolution_root(job.package_root.as_deref(), effective_fallback);
            let cache_hit = job
                .cached_workspace
                .as_ref()
                .zip(job.cached_input.as_ref())
                .is_some_and(|(_, input)| input.matches(&resolution_root, &job.files, &overlays));
            let (workspace, pending_context_update) = if cache_hit {
                (job.cached_workspace.expect("checked above"), None)
            } else {
                let refs: Vec<&SourceFile> =
                    job.files.iter().map(|(_, _, file)| file.as_ref()).collect();
                match resolve_group_live(
                    job.package_root.as_deref(),
                    effective_fallback,
                    &refs,
                    job.ctx.session.config(),
                    job.ctx.session.stubs(),
                    &overlays,
                ) {
                    Ok(context) => {
                        let input_key =
                            WorkspaceInputKey::from_inputs(resolution_root, &job.files, &overlays);
                        let pending = Some((context.clone(), input_key));
                        (context, pending)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "live workspace resolution degraded");
                        (job.cached_workspace.unwrap_or_default(), None)
                    }
                }
            };
            let mut project = lock(&job.cache);
            let (ctx, result) = {
                // Colliding paths get their RY117 from the per-URI pass above.
                let adoptable: Vec<Arc<SourceFile>> = job
                    .files
                    .iter()
                    .filter(|(path, _, _)| !colliding_paths.contains(path))
                    .map(|(_, _, file)| Arc::clone(file))
                    .collect();
                let adopted =
                    ry_checker::frontend::adopted_records(&adoptable, job.ctx.session.config());
                let script_entrypoint = ry_checker::frontend::script_entrypoint_options(
                    job.package_root.as_deref(),
                    &workspace,
                    job.ctx.session.config(),
                    effective_fallback,
                );
                if let Some((context, input_key)) = pending_context_update {
                    updated_contexts.push((job.owner, job.package_root, context, input_key));
                }
                let mut result = project.check_with_workspace(WorkspaceSync {
                    files: job.files,
                    user_stubs: Arc::clone(job.ctx.session.stubs()),
                    workspace,
                    records: adopted.records,
                    open_paths: &open_paths,
                    script_entrypoint,
                });
                for diagnostic in adopted.diagnostics {
                    if let Some((_, diagnostics)) = result
                        .diagnostics
                        .iter_mut()
                        .find(|(path, _)| *path == diagnostic.path)
                    {
                        diagnostics.push(diagnostic);
                    }
                }
                (job.ctx, result)
            };
            drop(project);
            all_results.push((ctx, result));
        }

        // An edit during the check invalidates the whole result.
        let installed_contexts = {
            let mut state = lock(&self.state);
            if state.diag_generation != generation {
                return None;
            }
            let had_updates = !updated_contexts.is_empty();
            for (owner, package_root, context, input_key) in updated_contexts {
                let ctx = match &owner {
                    Some(root) => state
                        .folder_contexts
                        .iter_mut()
                        .find(|ctx| &ctx.root == root),
                    None => Some(&mut state.fallback),
                };
                if let Some(ctx) = ctx {
                    ctx.workspace_contexts.insert(package_root.clone(), context);
                    ctx.workspace_inputs.insert(package_root, input_key);
                }
            }
            had_updates
        };
        if installed_contexts {
            self.notify_degraded_scopes();
        }

        let diagnostic_versions: HashMap<_, _> = doc_versions.into_iter().collect();

        let publication_uris = |path: &str| {
            open_uris
                .get(path)
                .map_or_else(|| vec![path_to_uri(path)], |(uris, _)| uris.clone())
        };
        // Post-process each file through the context it was checked under.
        // `None` marks a colliding path that was not checked because its
        // active document is over a cap. Its eligible siblings still own
        // their RY117.
        let mut outgoing: Vec<(String, Option<Vec<LspDiagnostic>>)> = Vec::new();
        for (ctx, result) in all_results {
            let ProjectCheckResult {
                diagnostics: per_file,
                files: checked_files,
                related_sources,
            } = result;
            let resolve_related = |target_path: &str| {
                if !supports_related_information {
                    return None;
                }
                let uri = match open_uris.get(target_path) {
                    Some((uris, _)) if uris.len() == 1 => uris[0].clone(),
                    Some(_) => return None,
                    None => path_to_uri(target_path),
                };
                let text = checked_files
                    .get(target_path)
                    .map(|file| file.source.as_str())
                    .or_else(|| related_sources.get(target_path).map(String::as_str))?;
                Some((uri, text))
            };
            for (diagnostic_path, diagnostics) in per_file {
                let Some(file) = checked_files.get(&diagnostic_path) else {
                    continue;
                };
                if ctx.session.is_excluded(&diagnostic_path) {
                    continue;
                }
                let uris = publication_uris(&diagnostic_path);
                // A related item has a location only when its display path
                // names one unambiguous document.
                let related_uri = uris
                    .first()
                    .filter(|_| uris.len() == 1 && supports_related_information);
                let diagnostics = ctx.publish(
                    diagnostics,
                    &diagnostic_path,
                    Some(Path::new(&diagnostic_path)),
                    file,
                    diagnostic_versions
                        .get(&diagnostic_path)
                        .filter(|_| supports_diagnostic_data)
                        .map(|version| diagnostic_origin(&diagnostic_path, *version, generation)),
                    related_uri,
                    &resolve_related,
                );
                outgoing.push((diagnostic_path, Some(diagnostics)));
            }
        }
        if !unparsed.is_empty() {
            // Snapshot the contexts so post-processing runs without the lock,
            // as it does for checked files.
            let contexts: Vec<FolderAnalysisContext> = {
                let state = lock(&self.state);
                unparsed
                    .iter()
                    .map(|(path, ..)| state.context_for_path(path).clone())
                    .collect()
            };
            for ((path, version, text, error), ctx) in unparsed.into_iter().zip(contexts) {
                if ctx.session.is_excluded(&path) {
                    continue;
                }
                let origin =
                    supports_diagnostic_data.then(|| diagnostic_origin(&path, version, generation));
                let diagnostics = ctx.publish_parse_failure(&path, &text, error, origin);
                outgoing.push((path, Some(diagnostics)));
            }
        }
        for path in collision_diagnostics.keys() {
            if !outgoing.iter().any(|(checked, _)| checked == path) {
                outgoing.push((path.clone(), None));
            }
        }

        let mut published: Vec<Published> = Vec::new();
        let mut to_send: Vec<(Uri, Vec<LspDiagnostic>, Option<i32>)> = Vec::new();
        for (path, diagnostics) in outgoing {
            let uris = publication_uris(&path);
            let active = open_uris.get(&path).map(|(_, active)| active);
            let checked = diagnostics.is_some();
            let mut diagnostics = diagnostics.unwrap_or_default();
            let mut warnings = collision_diagnostics.remove(&path).unwrap_or_default();
            let mut non_empty = HashSet::new();
            let mut sent = Vec::new();
            for uri in &uris {
                // The active document owns the check results. Other URIs at
                // the path get only their own RY117, never its findings.
                let owner = active.is_none_or(|active| active == uri);
                let mut for_uri = if owner {
                    std::mem::take(&mut diagnostics)
                } else {
                    Vec::new()
                };
                for_uri.extend(warnings.remove(uri).unwrap_or_default());
                if !for_uri.is_empty() {
                    non_empty.insert(uri.clone());
                }
                let version = diagnostic_versions
                    .get(&path)
                    .copied()
                    .filter(|_| owner && checked);
                let unchanged = self
                    .last_published
                    .get(uri)
                    .is_some_and(|prev| prev.matches(version, &for_uri));
                if !unchanged {
                    let snapshot = LastPublished {
                        version,
                        normalized_diagnostics: normalize_for_dedup(&for_uri),
                    };
                    to_send.push((uri.clone(), for_uri, version));
                    sent.push((uri.clone(), snapshot));
                }
            }
            published.push(Published {
                path,
                destinations: uris.into_iter().collect(),
                non_empty,
                sent,
            });
        }
        if !to_send.is_empty() {
            let mut state = lock(&self.state);
            if state.diag_generation != generation {
                return None;
            }
            for (uri, _, _) in &to_send {
                state.published_generation.insert(uri.clone(), generation);
            }
        }
        for (uri, for_uri, version) in to_send {
            self.client.publish_diagnostics(uri, for_uri, version);
        }
        Some(published)
    }

    /// Clear every URI that should no longer show diagnostics: ones this
    /// pass stopped publishing to, requested paths that are not analyzed
    /// (acknowledging a document opened into a disabled folder or past a
    /// cap), and tracked paths that are no longer eligible, open, or indexed.
    fn reconcile(&mut self, requested: &HashSet<String>, published: Vec<Published>) {
        let mut stale: HashSet<Uri> = HashSet::new();
        for item in published {
            let previous = self.published_uris.remove(&item.path).unwrap_or_default();
            stale.extend(previous.difference(&item.destinations).cloned());
            if !item.non_empty.is_empty() {
                self.published_uris.insert(item.path, item.non_empty);
            }
            for (uri, snapshot) in item.sent {
                self.last_published.insert(uri, snapshot);
            }
        }
        {
            let state = lock(&self.state);
            for path in requested {
                if !state.any_open_source_eligible(path) {
                    stale.extend(state.docs.uris(path));
                }
            }
            let dropped: Vec<String> = self
                .published_uris
                .keys()
                .filter(|path| {
                    !state.any_open_source_eligible(path)
                        || (!state.docs.contains(path)
                            && !state.disk_files.contains_key(path.as_str()))
                })
                .cloned()
                .collect();
            for path in dropped {
                stale.extend(self.published_uris.remove(&path).unwrap_or_default());
            }
            self.last_published.retain(|uri, _| {
                let path = uri_to_path(uri);
                state.docs.contains(&path) || state.disk_files.contains_key(path.as_str())
            });
        }
        self.clear(stale);
    }

    fn clear(&mut self, uris: impl IntoIterator<Item = Uri>) {
        let uris: Vec<Uri> = uris.into_iter().collect();
        if uris.is_empty() {
            return;
        }
        {
            let mut state = lock(&self.state);
            for uri in &uris {
                state.published_generation.remove(uri);
            }
        }
        for uri in uris {
            self.last_published.remove(&uri);
            self.client.publish_diagnostics(uri, Vec::new(), None);
        }
    }
}

/// A folder's walk-admission inputs, snapshotted for one refresh.
struct WalkAdmission {
    root: PathBuf,
    anchor: PathBuf,
    excludes: ry_config::Excludes,
    include_build_ignored: Vec<String>,
    limits: ry_workspace::DiscoveryLimits,
    check_test_fixtures: bool,
}

impl WalkAdmission {
    fn for_folder(ctx: &FolderAnalysisContext) -> Self {
        WalkAdmission {
            root: ctx.root.clone(),
            anchor: ctx
                .session
                .anchor()
                .map_or_else(|| ctx.root.clone(), Path::to_path_buf),
            excludes: ctx.session.excludes().clone(),
            include_build_ignored: ctx.session.config().include_build_ignored.clone(),
            limits: ry_workspace::DiscoveryLimits::from_config(ctx.session.config()),
            check_test_fixtures: ctx.session.config().check_test_fixtures,
        }
    }

    /// Whether the walk from this folder's root would admit `path`. The
    /// `index.max-files` count is enforced at commit instead.
    fn admits(&self, path: &Path) -> bool {
        ry_workspace::is_single_file_walk_admitted(
            path,
            &self.root,
            Some(&self.anchor),
            &self.excludes,
            &self.include_build_ignored,
            &self.limits,
            self.check_test_fixtures,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use crate::server::Client;

    #[test]
    fn a_panicking_work_item_leaves_the_writer_running() {
        let (outgoing, _sent) = crossbeam_channel::unbounded();
        let backend = Backend::new(Client::new(outgoing)).unwrap();
        backend.send(Work::Panic);
        let (done, stopped) = crossbeam_channel::bounded(1);
        backend.send(Work::Shutdown(done));
        assert!(
            stopped
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok(),
            "the writer stopped at the panic"
        );
    }

    #[test]
    fn a_panicking_initial_configure_does_not_suppress_future_publications() {
        let (outgoing, sent) = crossbeam_channel::unbounded();
        let backend = Backend::new(Client::new(outgoing)).unwrap();
        let uri = crate::uri::parse_uri("file:///tmp/after_panic.R").unwrap();
        let path = uri_to_path(&uri);
        lock(&backend.state)
            .docs
            .open(uri.clone(), "x <- 1 + \"a\"\n".to_string(), 1);
        backend.send(Work::Configure {
            settings: Some(SettingsUpdate::Panic),
            reload: false,
        });
        backend.send(Work::Publish(path));

        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let mut published = false;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(item) = sent.recv_timeout(remaining) else {
                break;
            };
            if let crate::server::Outgoing::Message(lsp_server::Message::Notification(n)) = item
                && n.method == "textDocument/publishDiagnostics"
            {
                let params: PublishDiagnosticsParams = serde_json::from_value(n.params).unwrap();
                if params.uri == uri && !params.diagnostics.is_empty() {
                    published = true;
                    break;
                }
            }
        }
        assert!(
            published,
            "diagnostics were suppressed after initial Work::Configure panicked"
        );
        let (done, stopped) = crossbeam_channel::bounded(1);
        backend.send(Work::Shutdown(done));
        assert!(
            stopped
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok()
        );
    }
}
