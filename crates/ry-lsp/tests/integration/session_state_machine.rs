//! After every quiescent operation, the live server publishes what a fresh
//! server initialized on the same final workspace publishes.
//!
//! Each seed drives a proptest `TestRunner` with a fixed ChaCha RNG, so runs
//! replay exactly and failures still shrink. `pr_session_seeds` runs a small
//! seed set on every PR. `nightly_session_seeds` runs 1,000 seeds and is
//! `#[ignore]`d. Quiescence is the `textDocument/publishDiagnostics`
//! notification, not a sleep.

use proptest::collection;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use ry_testkit::FixtureProject;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::harness;

use harness::{
    ClientSession, file_uri, join_session, normalize_diagnostics, sorted_diagnostics, spawn_server,
    spawn_session, sync_barrier,
};

// ──────────────────────────────────────────────────────────────────────────
// Fixture layout
// ──────────────────────────────────────────────────────────────────────────

/// Five on-disk file slots in the primary root.
const FILES: &[&str] = &["a.R", "b.R", "c.R", "d.R", "e.R"];

/// Initial content for every workspace file (clean — no diagnostics).
const INITIAL_DISK: &str = "x <- 1L\ny <- 2L\n";

/// Name of the secondary workspace folder.
const SECOND: &str = "second";

/// Drain idle-timeout: stop draining when no message arrives within this
/// duration. This detects end-of-stream after the quiescence publication;
/// it does not wait for computation or debounce.
const DRAIN_IDLE: Duration = Duration::from_millis(60);

// ──────────────────────────────────────────────────────────────────────────
// Source variants
// ──────────────────────────────────────────────────────────────────────────

/// Line-0 prefixes that move incremental-edit ranges across ASCII and
/// astral-plane UTF-16 positions. The diagnostic variants emit RY090 and
/// RY091, so the comparison with a fresh server is not vacuous.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SourceVariant {
    Clean,
    AsciiDiagnostic,
    AstralDiagnostic,
}

impl SourceVariant {
    fn text(self) -> &'static str {
        match self {
            Self::Clean => "x <- 1L\ny <- 2L\n",
            Self::AsciiDiagnostic => "z <- length(xx = 1L)\ny <- 2L\n",
            Self::AstralDiagnostic => "\u{1f600} <- length(xx = 1L)\ny <- 2L\n",
        }
    }

    /// Line 0 without its newline: the replacement text of an incremental
    /// edit of line 0.
    fn first_line(self) -> &'static str {
        self.text().lines().next().unwrap()
    }
}

/// The UTF-16 length of the first line of `text`: the LSP column at the end
/// of line 0.
fn first_line_utf16_len(text: &str) -> u32 {
    let end = text.find('\n').unwrap_or(text.len());
    text[..end].encode_utf16().count() as u32
}

/// Replace line 0 of `old` with the first line of `source`, as the server
/// applies the incremental edit from (0, 0) to the end of line 0.
fn apply_incremental_edit(old: &str, source: SourceVariant) -> String {
    let first_line_end_byte = old.find('\n').unwrap_or(old.len());
    format!("{}{}", source.first_line(), &old[first_line_end_byte..])
}

fn source_strategy() -> impl Strategy<Value = SourceVariant> {
    prop_oneof![
        Just(SourceVariant::Clean),
        Just(SourceVariant::AsciiDiagnostic),
        Just(SourceVariant::AstralDiagnostic)
    ]
}

// ──────────────────────────────────────────────────────────────────────────
// Operation alphabet
// ──────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
enum Operation {
    // Base alphabet
    Open {
        file: u8,
        source: SourceVariant,
    },
    FullEdit {
        file: u8,
        source: SourceVariant,
    },
    IncrementalEdit {
        file: u8,
        source: SourceVariant,
    },
    Close {
        file: u8,
    },
    Restart,

    // State-machine extensions
    /// Create an on-disk R file (if the slot is empty).
    CreateFile {
        file: u8,
        source: SourceVariant,
    },
    /// Delete an on-disk R file (if the slot has a file).
    DeleteFile {
        file: u8,
    },
    /// Rename an on-disk R file to another slot.
    RenameFile {
        from: u8,
        to: u8,
    },
    /// Edit `ry.toml`: toggle the ignore list.
    EditConfig {
        ignore_diagnostic: bool,
    },
    /// Edit `baseline.json`: toggle baseline suppression.
    EditBaseline {
        suppress: bool,
    },
    /// Edit `second/NAMESPACE`.
    EditNamespace,
    /// Edit `second/DESCRIPTION`.
    EditDescription,
    /// Edit `second/typesheds/localdep.json`.
    EditTypeshed,
    /// Edit discovery caps in `ry.toml`.
    EditDiscoveryCaps {
        max_files: u8,
    },
    /// Rapid consecutive edits to the same file without quiescing —
    /// controlled parse completion from an older generation.
    RapidEdit {
        file: u8,
        source: SourceVariant,
    },
    /// Add the secondary workspace folder.
    AddFolder,
    /// Remove the secondary workspace folder.
    RemoveFolder,
}

fn file_slot() -> BoxedStrategy<u8> {
    (0u8..FILES.len() as u8).boxed()
}

fn operation_strategy() -> BoxedStrategy<Operation> {
    prop_oneof![
        // Base alphabet (higher weight: these are the bread-and-butter ops)
        3 => (file_slot(), source_strategy())
            .prop_map(|(f, s)| Operation::Open { file: f, source: s }),
        2 => (file_slot(), source_strategy())
            .prop_map(|(f, s)| Operation::FullEdit { file: f, source: s }),
        2 => (file_slot(), source_strategy())
            .prop_map(|(f, s)| Operation::IncrementalEdit { file: f, source: s }),
        1 => file_slot().prop_map(|f| Operation::Close { file: f }),
        1 => Just(Operation::Restart),
        // State-machine extensions: on-disk file lifecycle, config, baseline,
        // discovery caps, parse races, and workspace-folder mutation.
        // Metadata edits (NAMESPACE/DESCRIPTION/typesheds) are exercised
        // by dedicated regression tests, not the random alphabet, because
        // they interact with package resolution in ways that require
        // package-structured fixtures.
        2 => (file_slot(), source_strategy())
            .prop_map(|(f, s)| Operation::CreateFile { file: f, source: s }),
        1 => file_slot().prop_map(|f| Operation::DeleteFile { file: f }),
        1 => (file_slot(), file_slot())
            .prop_map(|(from, to)| Operation::RenameFile { from, to }),
        1 => Just(true).prop_map(|v| Operation::EditConfig { ignore_diagnostic: v }),
        1 => Just(false).prop_map(|v| Operation::EditConfig { ignore_diagnostic: v }),
        1 => Just(true).prop_map(|v| Operation::EditBaseline { suppress: v }),
        1 => Just(false).prop_map(|v| Operation::EditBaseline { suppress: v }),
        1 => (1u8..5).prop_map(|n| Operation::EditDiscoveryCaps { max_files: n }),
        2 => (file_slot(), source_strategy())
            .prop_map(|(f, s)| Operation::RapidEdit { file: f, source: s }),
        1 => Just(Operation::AddFolder),
        1 => Just(Operation::RemoveFolder),
    ]
    .boxed()
}

fn operation_sequence_strategy() -> impl Strategy<Value = Vec<Operation>> {
    collection::vec(operation_strategy(), 1..=8)
}

// ──────────────────────────────────────────────────────────────────────────
// Session model — mirrors the server's authoritative world state
// ──────────────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct SessionModel {
    /// Open documents: file slot → text.
    open_docs: BTreeMap<u8, String>,
    /// Latest LSP document version sent for each open file slot.
    open_doc_versions: BTreeMap<u8, i32>,
    /// Disk files: file slot → text (only slots with files on disk).
    disk_files: BTreeMap<u8, String>,
    /// `ry.toml` ignore list.
    config_ignore: Vec<String>,
    /// Whether the baseline suppresses the diagnostic.
    baseline_suppress: bool,
    /// Whether the secondary workspace folder is added.
    second_folder: bool,
    /// Discovery cap for `index.max-files`.
    max_files: u64,
    /// Monotonic version counter.
    version: i32,
    /// Rotation counter for corrected operations: always correcting to
    /// the lowest open doc / first free slot collapses every correction
    /// onto one file, hollowing out seed coverage.
    correction_step: usize,
}

impl Default for SessionModel {
    fn default() -> Self {
        let disk_files: BTreeMap<u8, String> = (0..FILES.len() as u8)
            .map(|i| (i, INITIAL_DISK.to_string()))
            .collect();
        Self {
            open_docs: BTreeMap::new(),
            open_doc_versions: BTreeMap::new(),
            disk_files,
            config_ignore: Vec::new(),
            baseline_suppress: false,
            second_folder: false,
            max_files: 20_000,
            version: 1,
            correction_step: 0,
        }
    }
}

impl SessionModel {
    fn is_open(&self, file: u8) -> bool {
        self.open_docs.contains_key(&file)
    }
    fn has_disk(&self, file: u8) -> bool {
        self.disk_files.contains_key(&file)
    }

    /// Check whether an operation is valid against the current
    /// model state. If false, the operation would be silently skipped
    /// by the executor, reducing coverage without signal.
    fn is_valid(&self, op: &Operation) -> bool {
        match op {
            Operation::Open { file, .. } => !self.is_open(*file) && self.has_disk(*file),
            Operation::FullEdit { file, .. }
            | Operation::IncrementalEdit { file, .. }
            | Operation::RapidEdit { file, .. } => self.is_open(*file),
            Operation::Close { file } => self.is_open(*file),
            Operation::Restart => true,
            Operation::CreateFile { file, .. } => !self.has_disk(*file),
            Operation::DeleteFile { file } => self.has_disk(*file) && !self.is_open(*file),
            Operation::RenameFile { from, to } => {
                *from != *to
                    && self.has_disk(*from)
                    && !self.has_disk(*to)
                    && !self.is_open(*from)
                    && !self.is_open(*to)
            }
            Operation::EditConfig { .. }
            | Operation::EditBaseline { .. }
            | Operation::EditTypeshed
            | Operation::EditNamespace
            | Operation::EditDescription
            | Operation::EditDiscoveryCaps { .. } => true,
            Operation::AddFolder => !self.second_folder,
            Operation::RemoveFolder => self.second_folder,
        }
    }

    /// Generate a valid alternative for an invalid operation.
    /// Each correction advances `correction_step` and picks the
    /// `step % len`-th candidate slot, so consecutive corrections
    /// rotate across open docs / free slots instead of all funneling
    /// onto the first one. Deterministic: the step is model state, and
    /// every seed lane replays the same sequence.
    fn valid_alternative(&mut self, original: &Operation) -> Option<Operation> {
        let step = self.correction_step;
        self.correction_step = self.correction_step.wrapping_add(1);
        let nth = |slots: &[u8]| -> Option<u8> {
            if slots.is_empty() {
                None
            } else {
                Some(slots[step % slots.len()])
            }
        };
        match original {
            Operation::Open { source, .. } => {
                let closed_on_disk: Vec<u8> = (0..FILES.len() as u8)
                    .filter(|&f| !self.is_open(f) && self.has_disk(f))
                    .collect();
                nth(&closed_on_disk).map(|f| Operation::Open {
                    file: f,
                    source: *source,
                })
            }
            Operation::FullEdit { source, .. } => {
                let open: Vec<u8> = self.open_docs.keys().copied().collect();
                nth(&open).map(|f| Operation::FullEdit {
                    file: f,
                    source: *source,
                })
            }
            Operation::IncrementalEdit { source, .. } => {
                let open: Vec<u8> = self.open_docs.keys().copied().collect();
                nth(&open).map(|f| Operation::IncrementalEdit {
                    file: f,
                    source: *source,
                })
            }
            Operation::RapidEdit { source, .. } => {
                let open: Vec<u8> = self.open_docs.keys().copied().collect();
                nth(&open).map(|f| Operation::RapidEdit {
                    file: f,
                    source: *source,
                })
            }
            Operation::Close { .. } => {
                let open: Vec<u8> = self.open_docs.keys().copied().collect();
                nth(&open).map(|f| Operation::Close { file: f })
            }
            Operation::CreateFile { source, .. } => {
                let empty: Vec<u8> = (0..FILES.len() as u8)
                    .filter(|&f| !self.has_disk(f))
                    .collect();
                nth(&empty).map(|f| Operation::CreateFile {
                    file: f,
                    source: *source,
                })
            }
            Operation::DeleteFile { .. } => {
                let deletable: Vec<u8> = (0..FILES.len() as u8)
                    .filter(|&f| self.has_disk(f) && !self.is_open(f))
                    .collect();
                nth(&deletable).map(|f| Operation::DeleteFile { file: f })
            }
            _ => None,
        }
    }
}

// ──────────────────────────────────────────────────────────────────────────
// Helpers
// ──────────────────────────────────────────────────────────────────────────

/// Build the fixture: primary root with five R files, `ry.toml`,
/// `baseline.json`, and a secondary package root for folder ops.
fn build_fixture() -> FixtureProject {
    let fixture = FixtureProject::empty().unwrap();
    for name in FILES {
        fixture.write_file(*name, INITIAL_DISK).unwrap();
    }
    fixture.write_file("ry.toml", "\n").unwrap();
    fixture
        .write_file("baseline.json", r#"{"version": 1, "entries": []}"#)
        .unwrap();
    // Secondary root — a minimal package so NAMESPACE / DESCRIPTION /
    // typeshed edits exercise real resolution paths.
    fixture
        .write_file(
            format!("{SECOND}/DESCRIPTION"),
            "Package: second\nVersion: 0.0.1\nImports: localdep\n",
        )
        .unwrap();
    fixture
        .write_file(
            format!("{SECOND}/NAMESPACE"),
            "importFrom(localdep, my_func)\nexport(use_it)\n",
        )
        .unwrap();
    fixture
        .write_file(format!("{SECOND}/ry.toml"), "typeshed = [\"typesheds\"]\n")
        .unwrap();
    let stub = serde_json::to_string(&json!({
        "schema_version": "1",
        "package": "localdep",
        "version": "test",
        "functions": {
            "my_func": {
                "params": [],
                "return": {"mode": "integer", "length": "1"}
            }
        }
    }))
    .unwrap();
    fixture
        .write_file(format!("{SECOND}/typesheds/localdep.json"), &stub)
        .unwrap();
    fixture
        .write_file(format!("{SECOND}/R/main.R"), "if (my_func()) print(1)\n")
        .unwrap();
    fixture
}

fn file_path(fixture: &FixtureProject, slot: u8) -> PathBuf {
    fixture.path(FILES[slot as usize])
}

fn file_uri_str(fixture: &FixtureProject, slot: u8) -> String {
    file_uri(&file_path(fixture, slot))
}

/// Write the current model's `ry.toml` to disk.
fn write_config(fixture: &FixtureProject, model: &SessionModel) {
    let mut toml = String::new();
    if !model.config_ignore.is_empty() {
        let items: Vec<String> = model
            .config_ignore
            .iter()
            .map(|r| format!("\"{r}\""))
            .collect();
        toml.push_str(&format!("ignore = [{}]\n", items.join(", ")));
    }
    toml.push_str("baseline = \"baseline.json\"\n");
    toml.push_str(&format!("[index]\nmax-files = {}\n", model.max_files));
    std::fs::write(fixture.path("ry.toml"), &toml).unwrap();
}

/// Write the current model's `baseline.json` to disk.
fn write_baseline(fixture: &FixtureProject, model: &SessionModel) {
    let baseline = if model.baseline_suppress {
        r#"{"version": 1, "entries": [{"path": "", "code": "RY090", "message": "", "count": 1}]}"#
    } else {
        r#"{"version": 1, "entries": []}"#
    };
    std::fs::write(fixture.path("baseline.json"), baseline).unwrap();
}

/// Collect the full diagnostic snapshot from a quiesced session: wait for
/// the target URI's publication, then drain all remaining publications.
fn collect_snapshot(
    session: &mut ClientSession,
    target_uri: &str,
    mark: u64,
) -> std::io::Result<BTreeMap<String, Vec<Value>>> {
    let raw = session.quiesce_diagnostics(target_uri, mark, DRAIN_IDLE)?;
    Ok(raw
        .into_iter()
        .map(|(uri, diags)| (uri, sorted_diagnostics(&diags)))
        .collect())
}

/// Like [`collect_snapshot`], but require the target URI's publication to
/// carry `expected_version`. That prevents a late broadcast from an earlier
/// non-document operation (e.g., watched config/metadata reload) from
/// satisfying the quiescence wait of a subsequent document edit.
fn collect_snapshot_versioned(
    session: &mut ClientSession,
    target_uri: &str,
    expected_version: i32,
    mark: u64,
) -> std::io::Result<BTreeMap<String, Vec<Value>>> {
    let target = session.notification_after(mark, "textDocument/publishDiagnostics", |msg| {
        msg.pointer("/params/uri").and_then(Value::as_str) == Some(target_uri)
            && msg.pointer("/params/version").and_then(Value::as_i64)
                == Some(i64::from(expected_version))
    })?;
    let after_target = session.publication_mark();
    let mut snapshot = BTreeMap::new();
    for (uri, diags) in session.drain_diagnostics_idle(mark, Duration::ZERO)? {
        snapshot.insert(uri, sorted_diagnostics(&diags));
    }
    let target_diags = target
        .pointer("/params/diagnostics")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    snapshot.insert(target_uri.to_string(), sorted_diagnostics(&target_diags));
    for (uri, diags) in session.drain_diagnostics_idle(after_target, DRAIN_IDLE)? {
        snapshot.insert(uri, sorted_diagnostics(&diags));
    }
    Ok(snapshot)
}

/// Spawn a fresh server on the model's current workspace state, open the
/// same documents, and return the diagnostic snapshot.
fn fresh_server_snapshot(
    fixture: &FixtureProject,
    model: &SessionModel,
    target_slot: u8,
) -> BTreeMap<String, Vec<Value>> {
    let mut roots: Vec<PathBuf> = vec![fixture.root().to_path_buf()];
    if model.second_folder {
        roots.push(fixture.path(SECOND));
    }
    let root_refs: Vec<&Path> = roots.iter().map(|p| p.as_path()).collect();
    let (mut session, server) = spawn_session(&root_refs, json!({}), None);

    // Sync barrier: drain the initialize/index cycle.
    let target_uri = file_uri_str(fixture, target_slot);
    let _ = session.request(
        "textDocument/inlayHint",
        json!({
            "textDocument": {"uri": &target_uri},
            "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}
        }),
    );

    // Capture any publications from the initialize/index cycle before opening
    // buffers so unchanged disk files that `publishDiagnostics` deduplicates
    // after `didOpen` remain present in the snapshot.
    let mut snapshot: BTreeMap<String, Vec<Value>> = session
        .drain_diagnostics_idle(0, Duration::from_millis(50))
        .unwrap_or_default()
        .into_iter()
        .map(|(uri, diags)| (uri, sorted_diagnostics(&diags)))
        .collect();

    let mark = session.publication_mark();
    for (&slot, text) in &model.open_docs {
        session
            .open(&file_uri_str(fixture, slot), model.version, text)
            .unwrap();
    }
    // Wait on an actually open document (whose version transitions from `None`
    // to `Some(model.version)`, guaranteeing a publication even when
    // `publishDiagnostics` deduplicates unchanged unopened disk files or
    // `index.max-files` excluded `target_slot`).
    let wait_slot = if model.is_open(target_slot) {
        target_slot
    } else {
        *model
            .open_docs
            .keys()
            .next()
            .expect("fresh_server_snapshot requires at least one open doc")
    };
    let wait_uri = file_uri_str(fixture, wait_slot);
    let post_open = collect_snapshot(&mut session, &wait_uri, mark).unwrap();
    for (uri, diags) in post_open {
        snapshot.insert(uri, diags);
    }
    join_session(session, server);
    snapshot
}

// ──────────────────────────────────────────────────────────────────────────
// Convergence property
// ──────────────────────────────────────────────────────────────────────────

/// Core property: after each quiescent step, the live server's diagnostic
/// snapshot (every URI + discovered-file set) equals a fresh server on the
/// same workspace.
fn convergence_property(operations: Vec<Operation>) -> Result<(), TestCaseError> {
    let fixture = build_fixture();
    write_config(&fixture, &SessionModel::default());
    write_baseline(&fixture, &SessionModel::default());

    let roots: Vec<&Path> = vec![fixture.root()];
    let (mut live, mut live_server) = spawn_session(&roots, json!({}), None);
    let mut model = SessionModel::default();
    let mut live_store: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut step_mark = live.publication_mark();

    for (step, operation) in operations.into_iter().enumerate() {
        // Correct an invalid operation by retargeting it within the same
        // operation kind (a different open doc, a different free slot).
        // Ops with no valid same-kind target — RenameFile without a free
        // destination slot, AddFolder when the second folder already
        // exists, RemoveFolder when it does not — have no semantic
        // replacement, so they are deliberately skipped.
        let operation = if !model.is_valid(&operation) {
            match model.valid_alternative(&operation) {
                Some(valid) => valid,
                None => continue,
            }
        } else {
            operation
        };

        // NOTE: target_slot is computed AFTER the operation is applied,
        // because some operations (DeleteFile, RenameFile) change which
        // files exist on disk.

        match &operation {
            // ── Base alphabet ──
            Operation::Open { file, source } => {
                if model.is_open(*file) {
                    continue;
                }
                if !model.has_disk(*file) {
                    continue;
                }
                let text = source.text();
                let sent_version = model.version;
                live.open(&file_uri_str(&fixture, *file), sent_version, text)
                    .unwrap();
                model.version += 1;
                model.open_docs.insert(*file, text.to_string());
                model.open_doc_versions.insert(*file, sent_version);
            }
            Operation::FullEdit { file, source } => {
                if !model.is_open(*file) {
                    continue;
                }
                let sent_version = model.version;
                live.change(
                    &file_uri_str(&fixture, *file),
                    sent_version,
                    json!([{ "text": source.text() }]),
                )
                .unwrap();
                model.version += 1;
                model.open_docs.insert(*file, source.text().to_string());
                model.open_doc_versions.insert(*file, sent_version);
            }
            Operation::IncrementalEdit { file, source } => {
                if !model.is_open(*file) {
                    continue;
                }
                let old_text = &model.open_docs[file];
                let range_end = first_line_utf16_len(old_text);
                let sent_version = model.version;
                live.change(
                    &file_uri_str(&fixture, *file),
                    sent_version,
                    json!([{
                        "range": {
                            "start": {"line": 0, "character": 0},
                            "end": {"line": 0, "character": range_end}
                        },
                        "text": source.first_line()
                    }]),
                )
                .unwrap();
                model.version += 1;
                let new_text = apply_incremental_edit(old_text, *source);
                model.open_docs.insert(*file, new_text);
                model.open_doc_versions.insert(*file, sent_version);
            }
            Operation::Close { file } => {
                if !model.is_open(*file) {
                    continue;
                }
                model.open_docs.remove(file);
                model.open_doc_versions.remove(file);
                live.close(&file_uri_str(&fixture, *file)).unwrap();
            }
            Operation::Restart => {
                join_session(live, live_server);
                let mut roots: Vec<PathBuf> = vec![fixture.root().to_path_buf()];
                if model.second_folder {
                    roots.push(fixture.path(SECOND));
                }
                let root_refs: Vec<&Path> = roots.iter().map(|p| p.as_path()).collect();
                let (new_live, new_server) = spawn_session(&root_refs, json!({}), None);
                live = new_live;
                live_server = new_server;
                live_store.clear();
                step_mark = live.publication_mark();
                for (&file, text) in &model.open_docs {
                    let sent_version = model.version;
                    live.open(&file_uri_str(&fixture, file), sent_version, text)
                        .unwrap();
                    model.version += 1;
                    model.open_doc_versions.insert(file, sent_version);
                }
            }

            // ── state-machine extensions ──
            // `.R` create/delete/rename events travel as the file's own
            // watched-file event. The `ry.toml` change in the same event
            // also exercises the config reload. The model never saves
            // buffers, so `disk_index_freshness` covers save-then-close.
            Operation::CreateFile { file, source } => {
                if model.has_disk(*file) {
                    continue;
                }
                fixture
                    .write_file(FILES[*file as usize], source.text())
                    .unwrap();
                model.disk_files.insert(*file, source.text().to_string());
                let created_uri = file_uri(&file_path(&fixture, *file));
                let ry_toml_uri = file_uri(&fixture.path("ry.toml"));
                live.notify(
                    "workspace/didChangeWatchedFiles",
                    json!({"changes": [
                        {"uri": created_uri, "type": 1},
                        {"uri": ry_toml_uri, "type": 2},
                    ]}),
                )
                .unwrap();
            }
            Operation::DeleteFile { file } => {
                if !model.has_disk(*file) {
                    continue;
                }
                // Compute URIs while the file still exists (canonicalize
                // needs a real path). Close before deleting so the server
                // removes the document from state.docs.
                let close_uri = if model.is_open(*file) {
                    Some(file_uri_str(&fixture, *file))
                } else {
                    None
                };
                if let Some(uri) = close_uri {
                    model.open_docs.remove(file);
                    model.open_doc_versions.remove(file);
                    live.close(&uri).unwrap();
                }
                let path = file_path(&fixture, *file);
                let deleted_uri = file_uri(&path);
                let _ = std::fs::remove_file(&path);
                model.disk_files.remove(file);
                let ry_toml_uri = file_uri(&fixture.path("ry.toml"));
                live.notify(
                    "workspace/didChangeWatchedFiles",
                    json!({"changes": [
                        {"uri": deleted_uri, "type": 3},
                        {"uri": ry_toml_uri, "type": 2},
                    ]}),
                )
                .unwrap();
            }
            Operation::RenameFile { from, to } => {
                // Skip if either file is open: the live server holds open
                // documents under their original URIs, and a rename changes
                // the URI. Closing/reopening under the new URI is a separate
                // operation not in this alphabet.
                if !model.has_disk(*from)
                    || from == to
                    || model.is_open(*from)
                    || model.is_open(*to)
                {
                    continue;
                }
                let from_path = file_path(&fixture, *from);
                let to_path = file_path(&fixture, *to);
                let from_uri = file_uri(&from_path);
                let content = model.disk_files[from].clone();
                let _ = std::fs::remove_file(&to_path);
                std::fs::rename(&from_path, &to_path).unwrap();
                model.disk_files.remove(from);
                model.disk_files.insert(*to, content);
                let to_uri = file_uri(&to_path);
                let ry_toml_uri = file_uri(&fixture.path("ry.toml"));
                live.notify(
                    "workspace/didChangeWatchedFiles",
                    json!({"changes": [
                        {"uri": from_uri, "type": 3},
                        {"uri": to_uri, "type": 1},
                        {"uri": ry_toml_uri, "type": 2},
                    ]}),
                )
                .unwrap();
            }
            Operation::EditConfig { ignore_diagnostic } => {
                model.config_ignore = if *ignore_diagnostic {
                    vec!["RY090".to_string()]
                } else {
                    Vec::new()
                };
                write_config(&fixture, &model);
                let ry_toml_uri = file_uri(&fixture.path("ry.toml"));
                harness::notify_changed(&mut live, &ry_toml_uri);
            }
            Operation::EditBaseline { suppress } => {
                model.baseline_suppress = *suppress;
                write_baseline(&fixture, &model);
                let baseline_uri = file_uri(&fixture.path("baseline.json"));
                harness::notify_changed(&mut live, &baseline_uri);
            }
            Operation::EditNamespace => {
                let content =
                    "importFrom(localdep, my_func)\nimportFrom(localdep, other)\nexport(use_it)\n";
                fixture
                    .write_file(format!("{SECOND}/NAMESPACE"), content)
                    .unwrap();
                let ns_uri = file_uri(&fixture.path(format!("{SECOND}/NAMESPACE")));
                harness::notify_changed(&mut live, &ns_uri);
            }
            Operation::EditDescription => {
                let content = "Package: second\nVersion: 0.0.2\nImports: localdep\n";
                fixture
                    .write_file(format!("{SECOND}/DESCRIPTION"), content)
                    .unwrap();
                let desc_uri = file_uri(&fixture.path(format!("{SECOND}/DESCRIPTION")));
                harness::notify_changed(&mut live, &desc_uri);
            }
            Operation::EditTypeshed => {
                let stub = serde_json::to_string(&json!({
                    "schema_version": "1",
                    "package": "localdep",
                    "version": "test2",
                    "functions": {
                        "my_func": {
                            "params": [],
                            "return": {"mode": "character", "length": "1"}
                        }
                    }
                }))
                .unwrap();
                fixture
                    .write_file(format!("{SECOND}/typesheds/localdep.json"), &stub)
                    .unwrap();
                let ts_uri = file_uri(&fixture.path(format!("{SECOND}/typesheds/localdep.json")));
                harness::notify_changed(&mut live, &ts_uri);
            }
            Operation::EditDiscoveryCaps { max_files } => {
                model.max_files = *max_files as u64;
                write_config(&fixture, &model);
                let ry_toml_uri = file_uri(&fixture.path("ry.toml"));
                harness::notify_changed(&mut live, &ry_toml_uri);
            }
            Operation::RapidEdit { file, source } => {
                if !model.is_open(*file) {
                    continue;
                }
                // Three rapid consecutive edits without quiescing — creates
                // in-flight parses from older generations. The version-
                // stamped tree cache rejects stale results.
                let mut sent_version = model.version;
                for _ in 0..3 {
                    sent_version = model.version;
                    live.change(
                        &file_uri_str(&fixture, *file),
                        sent_version,
                        json!([{ "text": source.text() }]),
                    )
                    .unwrap();
                    model.version += 1;
                }
                model.open_docs.insert(*file, source.text().to_string());
                model.open_doc_versions.insert(*file, sent_version);
            }
            Operation::AddFolder => {
                if model.second_folder {
                    continue;
                }
                let second_uri = file_uri(&fixture.path(SECOND));
                live.notify(
                    "workspace/didChangeWorkspaceFolders",
                    json!({
                        "event": {
                            "added": [{"uri": second_uri, "name": SECOND}],
                            "removed": []
                        }
                    }),
                )
                .unwrap();
                model.second_folder = true;
            }
            Operation::RemoveFolder => {
                if !model.second_folder {
                    continue;
                }
                let second_uri = file_uri(&fixture.path(SECOND));
                live.notify(
                    "workspace/didChangeWorkspaceFolders",
                    json!({
                        "event": {
                            "added": [],
                            "removed": [{"uri": second_uri, "name": SECOND}]
                        }
                    }),
                )
                .unwrap();
                model.second_folder = false;
            }
        }

        // ── Quiesce and compare ──
        // Diagnostics are only published through document operations
        // (didOpen / didChange / didClose). When no documents are open,
        // the published set is trivially empty and not observable; skip
        // the comparison. Any latent state change is caught by the next
        // Open, which triggers a full multi-URI broadcast.
        if model.open_docs.is_empty() {
            // Drain any immediate empty publication (e.g., from closing the
            // last open document) and advance `step_mark` so a subsequent
            // `Open` does not match this step's clear as its own publication.
            let sync_uri = file_uri(&fixture.path("ry.toml"));
            sync_barrier(&mut live, &sync_uri);
            if let Ok(updates) = live.drain_diagnostics_idle(step_mark, DRAIN_IDLE) {
                for (uri, diags) in updates {
                    live_store.insert(uri, sorted_diagnostics(&diags));
                }
            }
            step_mark = live.publication_mark();
            continue;
        }
        let target_slot = target_for(&operation, &model);
        if let Some(slot) = target_slot {
            let target_uri = file_uri_str(&fixture, slot);
            sync_barrier(&mut live, &target_uri);
            let fresh_snap = fresh_server_snapshot(&fixture, &model, slot);
            let fresh_filtered: BTreeMap<&str, &Vec<Value>> = fresh_snap
                .iter()
                .filter(|(_, diags)| !diags.is_empty())
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            let updates = match &operation {
                Operation::Open { .. }
                | Operation::FullEdit { .. }
                | Operation::IncrementalEdit { .. }
                | Operation::RapidEdit { .. }
                | Operation::Restart => {
                    let result = if let Some(&expected_version) = model.open_doc_versions.get(&slot)
                    {
                        collect_snapshot_versioned(
                            &mut live,
                            &target_uri,
                            expected_version,
                            step_mark,
                        )
                    } else {
                        collect_snapshot(&mut live, &target_uri, step_mark)
                    };
                    result.map_err(|error| {
                        TestCaseError::fail(format!(
                            "diagnostics quiesce failed after step {step} ({operation:?}): {error}"
                        ))
                    })?
                }
                _ => {
                    // Non-document operations (watched files, config, metadata,
                    // workspace folders) may or may not trigger a broadcast,
                    // and under parallel test load their background rescan can
                    // exceed a single fixed idle window. Drain in short slices
                    // until the live store converges with the fresh snapshot or
                    // a bounded deadline expires, then drain one trailing idle
                    // window to catch any stray follow-up publication.
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    let mut collected = BTreeMap::new();
                    let mut mark = step_mark;
                    loop {
                        let slice = live
                            .drain_diagnostics_idle(mark, Duration::from_millis(200))
                            .map_err(|error| {
                                TestCaseError::fail(format!(
                                    "diagnostics drain failed after step {step} ({operation:?}): {error}"
                                ))
                            })?;
                        for (uri, diags) in slice {
                            collected.insert(uri, sorted_diagnostics(&diags));
                        }
                        mark = live.publication_mark();
                        let mut candidate = live_store.clone();
                        for (uri, diags) in &collected {
                            candidate.insert(uri.clone(), diags.clone());
                        }
                        let candidate_filtered: BTreeMap<&str, &Vec<Value>> = candidate
                            .iter()
                            .filter(|(_, diags)| !diags.is_empty())
                            .map(|(k, v)| (k.as_str(), v))
                            .collect();
                        if candidate_filtered == fresh_filtered
                            || std::time::Instant::now() >= deadline
                        {
                            for (uri, diags) in live
                                .drain_diagnostics_idle(mark, DRAIN_IDLE)
                                .map_err(|error| {
                                    TestCaseError::fail(format!(
                                        "diagnostics drain failed after step {step} ({operation:?}): {error}"
                                    ))
                                })?
                            {
                                collected.insert(uri, sorted_diagnostics(&diags));
                            }
                            break collected;
                        }
                    }
                }
            };
            for (uri, diags) in updates {
                live_store.insert(uri, diags);
            }
            step_mark = live.publication_mark();
            // Filter empty diagnostics: a URI with [] is equivalent to an
            // absent URI. This handles the didClose empty-publish for
            // deleted files and clean files that the fresh server
            // publishes with [].  Only non-empty diagnostic content
            // matters for convergence.
            let live_filtered: BTreeMap<&str, &Vec<Value>> = live_store
                .iter()
                .filter(|(_, diags)| !diags.is_empty())
                .map(|(k, v)| (k.as_str(), v))
                .collect();
            prop_assert_eq!(
                live_filtered,
                fresh_filtered,
                "snapshot mismatch after step {} ({:?}) for {}",
                step,
                operation,
                target_uri
            );
        }
    }

    join_session(live, live_server);
    Ok(())
}

/// Choose the target slot for comparison: a file that exists on disk or is
/// open, relevant to the operation. For delete/rename, the target is a
/// *surviving* file, not the removed one.
fn target_for(operation: &Operation, model: &SessionModel) -> Option<u8> {
    let primary = match operation {
        Operation::Open { file, .. }
        | Operation::FullEdit { file, .. }
        | Operation::IncrementalEdit { file, .. }
        | Operation::CreateFile { file, .. }
        | Operation::RapidEdit { file, .. } => Some(*file),
        Operation::RenameFile { to, .. } => Some(*to),
        // Close and DeleteFile target a *surviving* file: the closed/
        // deleted file gets an immediate empty publish (before the mark),
        // so waiting for it would time out. Target the first remaining
        // open doc so the quiesce captures the debounced re-publication.
        Operation::Close { .. } | Operation::DeleteFile { .. } => None,
        _ => None,
    };
    if let Some(slot) = primary
        && (model.has_disk(slot) || model.is_open(slot))
    {
        return Some(slot);
    }
    // Fallback: first open doc, or first disk file.
    if let Some((&slot, _)) = model.open_docs.iter().next() {
        return Some(slot);
    }
    if let Some((&slot, _)) = model.disk_files.iter().next() {
        return Some(slot);
    }
    None
}

// ──────────────────────────────────────────────────────────────────────────
// Deterministic seed infrastructure
// ──────────────────────────────────────────────────────────────────────────

/// Convert a u64 seed to the 32-byte array ChaCha requires.
fn seed_bytes(seed: u64) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[..8].copy_from_slice(&seed.to_le_bytes());
    bytes
}

/// Run the convergence property on a single deterministic seed. Uses a
/// `TestRunner` with a fixed ChaCha RNG so generation is reproducible and
/// shrinking is automatic.
fn run_deterministic_seed(seed: u64) {
    let config = Config {
        cases: 1,
        max_shrink_iters: 512,
        failure_persistence: None,
        source_file: None,
        ..Config::default()
    };
    let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &seed_bytes(seed));
    let mut runner = TestRunner::new_with_rng(config, rng);
    let result = runner.run(&operation_sequence_strategy(), convergence_property);
    match result {
        Ok(()) => {}
        Err(e) => panic!("seed {seed:#018x} failed:\n{e}"),
    }
}

macro_rules! pr_session_seed_tests {
    ($($name:ident => $seed:expr),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                run_deterministic_seed($seed);
            }
        )*
    };
}

// Bounded PR seed set. These are explicit, committed seeds — no random
// generation. Each seed is its own `#[test]` so `cargo test`'s thread pool
// runs them in parallel without oversubscribing CI runners.
pr_session_seed_tests! {
    pr_session_seed_01 => 0x0000_0000_0000_0001,
    pr_session_seed_02 => 0x0000_0000_0000_0002,
    pr_session_seed_03 => 0x0000_0000_0000_0003,
    pr_session_seed_04 => 0x0000_0000_0000_0004,
    pr_session_seed_05 => 0x0000_0000_0000_0005,
    pr_session_seed_06 => 0x0000_0000_0000_0006,
    pr_session_seed_07 => 0x1111_1111_1111_1111,
    pr_session_seed_08 => 0x2222_2222_2222_2222,
    pr_session_seed_09 => 0x3333_3333_3333_3333,
    pr_session_seed_10 => 0x4444_4444_4444_4444,
    pr_session_seed_11 => 0x5555_5555_5555_5555,
    pr_session_seed_12 => 0x6666_6666_6666_6666,
    pr_session_seed_13 => 0x7777_7777_7777_7777,
    pr_session_seed_14 => 0x8888_8888_8888_8888,
    pr_session_seed_15 => 0x1234_5678_9abc_def0,
    pr_session_seed_16 => 0x0fed_cba9_8765_4321,
}

/// 1,000 fixed nightly seeds. `#[ignore]`'d because it takes minutes.
/// Run with: `cargo test -p ry-lsp --test integration session_state_machine -- --ignored nightly`
#[test]
#[ignore = "Nightly: 1,000 fixed seeds — run explicitly"]
fn nightly_session_seeds() {
    for i in 1..=1000u64 {
        run_deterministic_seed(i);
    }
}

// ──────────────────────────────────────────────────────────────────────────
// Fixed regression sequences
// ──────────────────────────────────────────────────────────────────────────

/// Sequences that reach paths the seeds sample only by chance. The metadata
/// edits (NAMESPACE, DESCRIPTION, typeshed) need the package-shaped second
/// folder, so they are not in the random alphabet. Each sequence is its own
/// `#[test]` so `cargo test` schedules them in parallel across its thread pool.
fn assert_regression_sequence(name: &str, operations: Vec<Operation>) {
    convergence_property(operations).unwrap_or_else(|e| panic!("{name}: {e:?}"));
}

#[test]
fn regression_stale_parse_from_rapid_edits() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "stale parse from rapid edits",
        vec![
            Open {
                file: 0,
                source: Clean,
            },
            RapidEdit {
                file: 0,
                source: AsciiDiagnostic,
            },
            IncrementalEdit {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_folder_add_and_remove() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "folder add and remove",
        vec![
            AddFolder,
            RemoveFolder,
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_baseline_reload() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "baseline reload",
        vec![
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
            EditBaseline { suppress: true },
            FullEdit {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_discovery_cap() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "discovery cap",
        vec![
            EditDiscoveryCaps { max_files: 2 },
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_config_reload() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "config reload",
        vec![
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
            EditConfig {
                ignore_diagnostic: true,
            },
            FullEdit {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_disk_file_create_delete_and_rename() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "disk file create, delete, and rename",
        vec![
            DeleteFile { file: 4 },
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
            CreateFile {
                file: 4,
                source: AsciiDiagnostic,
            },
            RenameFile { from: 4, to: 3 },
        ],
    );
}

#[test]
fn regression_restart() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "restart",
        vec![
            Open {
                file: 0,
                source: AsciiDiagnostic,
            },
            Restart,
            IncrementalEdit {
                file: 0,
                source: AstralDiagnostic,
            },
        ],
    );
}

#[test]
fn regression_metadata_edits() {
    use Operation::*;
    use SourceVariant::*;
    assert_regression_sequence(
        "metadata edits",
        vec![
            AddFolder,
            Open {
                file: 0,
                source: Clean,
            },
            EditNamespace,
            EditDescription,
            EditTypeshed,
            IncrementalEdit {
                file: 0,
                source: AsciiDiagnostic,
            },
        ],
    );
}

// ──────────────────────────────────────────────────────────────────────────
// Deterministic session tests
//
// Exact UTF-16 positions across a non-ASCII transcript, and the close and
// reopen publications, which the property only samples.
// ──────────────────────────────────────────────────────────────────────────

/// The transcript document: CRLF terminators, BMP text, a decomposed
/// combining mark, astral-plane characters in strings and backtick
/// identifiers, plus two diagnostic triggers.
const SOURCE: &str = concat!(
    "ascii <- 1L\r\n",
    "frame <- data.frame(column = 1L)\r\n",
    "marker <- \"é e\u{301} 😀\"; target <- 1L\r\n",
    "marker; target\r\n",
    "marker <- \"😀\"; length(xx = 1L)\r\n",
    "`😀` <- 4L\r\n",
    "`😀`\r\n",
);
const OTHER_SOURCE: &str = "\"😀\"; target\r\n";
const DISK_SOURCE: &str = "marker <- \"😀\"; length(xx = 1L)\r\n";

/// A hand-declared point in `SOURCE`. These values intentionally do not use
/// ry-lsp or ry-testkit conversion helpers: byte offsets count UTF-8 bytes
/// and character columns count UTF-16 code units.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    name: &'static str,
    byte: usize,
    line: u32,
    scalar: u32,
    character: u32,
    following: &'static str,
}

// Hand-declared from the literal above.
const ANCHORS: &[Anchor] = &[
    Anchor {
        name: "ascii",
        byte: 0,
        line: 0,
        scalar: 0,
        character: 0,
        following: "ascii",
    },
    Anchor {
        name: "line after CRLF",
        byte: 13,
        line: 1,
        scalar: 0,
        character: 0,
        following: "frame",
    },
    Anchor {
        name: "BMP start",
        byte: 58,
        line: 2,
        scalar: 11,
        character: 11,
        following: "é",
    },
    Anchor {
        name: "BMP end",
        byte: 60,
        line: 2,
        scalar: 12,
        character: 12,
        following: " ",
    },
    Anchor {
        name: "combining base",
        byte: 61,
        line: 2,
        scalar: 13,
        character: 13,
        following: "e",
    },
    Anchor {
        name: "combining mark",
        byte: 62,
        line: 2,
        scalar: 14,
        character: 14,
        following: "\u{301}",
    },
    Anchor {
        name: "combining end",
        byte: 64,
        line: 2,
        scalar: 15,
        character: 15,
        following: " ",
    },
    Anchor {
        name: "astral start",
        byte: 65,
        line: 2,
        scalar: 16,
        character: 16,
        following: "😀",
    },
    Anchor {
        name: "astral end",
        byte: 69,
        line: 2,
        scalar: 17,
        character: 18,
        following: "\"",
    },
    Anchor {
        name: "target declaration",
        byte: 72,
        line: 2,
        scalar: 20,
        character: 21,
        following: "target",
    },
    Anchor {
        name: "target declaration end",
        byte: 78,
        line: 2,
        scalar: 26,
        character: 27,
        following: " ",
    },
    Anchor {
        name: "target read",
        byte: 94,
        line: 3,
        scalar: 8,
        character: 8,
        following: "target",
    },
    Anchor {
        name: "target read end",
        byte: 100,
        line: 3,
        scalar: 14,
        character: 14,
        following: "\r\n",
    },
    Anchor {
        name: "diagnostic name",
        byte: 127,
        line: 4,
        scalar: 22,
        character: 23,
        following: "xx",
    },
    Anchor {
        name: "diagnostic name end",
        byte: 129,
        line: 4,
        scalar: 24,
        character: 25,
        following: " =",
    },
    Anchor {
        name: "diagnostic end",
        byte: 134,
        line: 4,
        scalar: 29,
        character: 30,
        following: ")",
    },
    Anchor {
        name: "backtick astral",
        byte: 138,
        line: 5,
        scalar: 1,
        character: 1,
        following: "😀",
    },
    Anchor {
        name: "backtick astral end",
        byte: 142,
        line: 5,
        scalar: 2,
        character: 3,
        following: "`",
    },
    Anchor {
        name: "multiline backtick read",
        byte: 152,
        line: 6,
        scalar: 1,
        character: 1,
        following: "😀",
    },
];

fn anchor(name: &str) -> Anchor {
    *ANCHORS.iter().find(|anchor| anchor.name == name).unwrap()
}

fn assert_position(actual: &Value, name: &str) {
    let anchor = anchor(name);
    assert_eq!(
        actual,
        &json!({"line": anchor.line, "character": anchor.character}),
        "wrong LSP position for {name}"
    );
}

/// Request inlay hints for a single line of `uri`. The transcript test
/// uses this as its state-observable probe: a response is produced from
/// the cached parse and the checked scope, so it reflects exactly what
/// the server currently believes the document contains.
fn hints_for_line(session: &mut ClientSession, uri: &str, line: u32) -> Value {
    session
        .request(
            "textDocument/inlayHint",
            json!({
                "textDocument": {"uri": uri},
                "range": {
                    "start": {"line": line, "character": 0},
                    "end": {"line": line + 1, "character": 0}
                }
            }),
        )
        .unwrap()
}

/// Assert the server placed a type hint immediately after the binding
/// identifier at (`line`, `character`).
fn assert_hint_at(hints: &Value, line: u32, character: u32) {
    assert!(
        hints
            .as_array()
            .expect("inlay hints should be an array")
            .iter()
            .any(
                |hint| hint["position"] == json!({"line": line, "character": character})
                    && hint["label"]
                        .as_str()
                        .is_some_and(|label| label.starts_with(": "))
            ),
        "expected a type hint at ({line}, {character}); got: {hints}"
    );
}

#[test]
fn utf16_contract_holds_across_one_real_lsp_transcript() {
    utf16_transcript();
}

fn utf16_transcript() {
    for anchor in ANCHORS {
        assert!(
            SOURCE.as_bytes()[anchor.byte..].starts_with(anchor.following.as_bytes()),
            "bad independent byte offset for {}",
            anchor.name
        );
        let prefix = &SOURCE[..anchor.byte];
        let line = prefix.bytes().filter(|byte| *byte == b'\n').count() as u32;
        let line_start = prefix.rfind('\n').map_or(0, |byte| byte + 1);
        let line_prefix = &SOURCE[line_start..anchor.byte];
        assert_eq!(line, anchor.line, "bad line for {}", anchor.name);
        assert_eq!(
            line_prefix.chars().count() as u32,
            anchor.scalar,
            "bad Unicode-scalar column for {}",
            anchor.name
        );
        assert_eq!(
            line_prefix.encode_utf16().count() as u32,
            anchor.character,
            "bad UTF-16 column for {}",
            anchor.name
        );
    }

    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("main.R", SOURCE).unwrap();
    fixture.write_file("other.R", OTHER_SOURCE).unwrap();
    fixture.write_file("disk.R", DISK_SOURCE).unwrap();
    let main_uri = file_uri(&fixture.path("main.R"));
    let other_uri = file_uri(&fixture.path("other.R"));
    let disk_uri = file_uri(&fixture.path("disk.R"));
    let (mut session, server) = spawn_server();
    let initialize = session.initialize(fixture.root()).unwrap();
    assert_eq!(
        initialize.pointer("/capabilities/positionEncoding"),
        Some(&json!("utf-16"))
    );
    let open_mark = session.publication_mark();
    session.open(&main_uri, 1, SOURCE).unwrap();
    session.open(&other_uri, 1, OTHER_SOURCE).unwrap();

    // Byte -> UTF-16: diagnostics publish the exact range after BMP,
    // combining, astral, and CRLF prefixes.
    let publish = session
        .published_diagnostics_after(&main_uri, open_mark)
        .unwrap();
    let diagnostic = publish["params"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "RY090")
        .expect("length's partial argument name should emit RY090");
    assert_position(&diagnostic["range"]["start"], "diagnostic name");
    assert_position(&diagnostic["range"]["end"], "diagnostic end");

    // Unopened indexed files must retain their source text too; otherwise
    // byte columns leak into LSP ranges.
    let disk_publish = session
        .published_diagnostics_after(&disk_uri, open_mark)
        .unwrap();
    let disk_diagnostic = disk_publish["params"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|diagnostic| diagnostic["code"] == "RY090")
        .expect("indexed file should publish RY090");
    assert_eq!(
        disk_diagnostic["range"],
        json!({
            "start": {"line": 0, "character": 23},
            "end": {"line": 0, "character": 30}
        })
    );

    // The state-observable probe through a kept capability: the line-0
    // binding places a type hint right after its identifier. The
    // change-path tests below reuse this probe to observe what the
    // server's cached parse contains after each edit.
    let initial_hints = hints_for_line(&mut session, &main_uri, 0);
    assert_hint_at(&initial_hints, 0, 5);

    // The document-change path must reject the same invalid position rather
    // than corrupting the document by snapping into the backtick identifier.
    let invalid_change_mark = session.publication_mark();
    session
        .change(
            &main_uri,
            2,
            json!([{
                "range": {
                    "start": {"line": 6, "character": 2},
                    "end": {"line": 6, "character": 3}
                },
                "text": "BROKEN"
            }]),
        )
        .unwrap();
    assert!(
        session
            .published_diagnostics_within(
                &main_uri,
                invalid_change_mark,
                Duration::from_millis(400)
            )
            .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut),
        "invalid-only change must not republish unchanged diagnostics"
    );
    // The rejected edit must leave the last-good parse serving content
    // requests unchanged.
    let hints_after_invalid_change = hints_for_line(&mut session, &main_uri, 0);
    assert_hint_at(&hints_after_invalid_change, 0, 5);

    // An out-of-range line is rejected (whereas a character past a valid line's
    // length clamps to EOL per LSP 3.17).
    let out_of_range_change_mark = session.publication_mark();
    session
        .change(
            &main_uri,
            3,
            json!([{
                "range": {
                    "start": {"line": 99, "character": 0},
                    "end": {"line": 99, "character": 0}
                },
                "text": "BROKEN"
            }]),
        )
        .unwrap();
    assert!(
        session
            .published_diagnostics_within(
                &main_uri,
                out_of_range_change_mark,
                Duration::from_millis(400)
            )
            .is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut),
        "out-of-range change must not republish unchanged diagnostics"
    );
    let hints_after_out_of_range_change = hints_for_line(&mut session, &main_uri, 0);
    assert_hint_at(&hints_after_out_of_range_change, 0, 5);

    // A valid incremental edit after BMP, decomposed combining, and astral
    // scalars must use UTF-16 columns in both endpoints.
    let valid_change_mark = session.publication_mark();
    session
        .change(
            &main_uri,
            4,
            json!([{
                "range": {
                    "start": {"line": 2, "character": 21},
                    "end": {"line": 2, "character": 27}
                },
                "text": "changed"
            }]),
        )
        .unwrap();
    let changed_publish = session
        .published_diagnostics_after(&main_uri, valid_change_mark)
        .unwrap();
    assert!(
        changed_publish["params"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "RY090")
    );

    // The re-parse is visible through the kept surface: the edited
    // line-2 binding is now `changed`, so its hint moves to the new
    // identifier's UTF-16 end column.
    let hints_after_valid_change = hints_for_line(&mut session, &main_uri, 2);
    assert_hint_at(&hints_after_valid_change, 2, 28);

    join_session(session, server);
}

/// After a close and reopen the server publishes the reopened document's
/// diagnostics, distinct from the close's clearing `[]`.
#[test]
fn close_reopen_publishes_diagnostics_again() {
    close_reopen_republishes();
}

fn close_reopen_republishes() {
    let fixture = FixtureProject::empty().unwrap();
    fixture.write_file("a.R", INITIAL_DISK).unwrap();
    let uri = file_uri(&fixture.path("a.R"));
    let (mut session, server) = spawn_session(&[fixture.root()], json!({}), None);

    // Barrier + mark before the open, the same pattern
    // `fresh_server_snapshot` uses to drain the initialize cycle's
    // background-index publications.
    sync_barrier(&mut session, &uri);
    let first =
        harness::open_published(&mut session, &uri, 1, SourceVariant::AsciiDiagnostic.text());
    assert!(
        !normalize_diagnostics(&first).is_empty(),
        "initial open must publish diagnostics"
    );

    let close_mark = session.publication_mark();
    session.close(&uri).unwrap();
    let cleared = session
        .published_diagnostics_after(&uri, close_mark)
        .unwrap();
    assert!(
        normalize_diagnostics(&cleared).is_empty(),
        "close must clear diagnostics"
    );

    let republish = harness::open_published(
        &mut session,
        &uri,
        2,
        SourceVariant::AstralDiagnostic.text(),
    );
    assert!(
        !normalize_diagnostics(&republish).is_empty(),
        "reopen must publish diagnostics again, not the close's clearing []"
    );

    join_session(session, server);
}

/// An analysis publication carries the document version; the clear sent on
/// close does not, since no version of a closed document exists.
#[test]
fn analysis_clear_carries_version_but_close_clear_does_not() {
    let fixture = FixtureProject::empty().unwrap();
    let path = fixture
        .write_file("R/a.R", "value <- missing_name\n")
        .unwrap();
    let uri = harness::file_uri(&path);
    let (mut session, server) = harness::spawn_session(&[fixture.root()], json!({}), None);

    let mark = session.publication_mark();
    session.open(&uri, 1, "value <- missing_name\n").unwrap();
    let opened = session
        .quiesce_diagnostics_timed(&uri, mark, DRAIN_IDLE)
        .unwrap();
    assert_eq!(opened.first.pointer("/params/version"), Some(&json!(1)));
    assert!(
        opened.first["params"]["diagnostics"]
            .as_array()
            .is_some_and(|diagnostics| !diagnostics.is_empty())
    );

    let mark = session.publication_mark();
    session
        .change(&uri, 2, json!([{"text": "value <- 1L\n"}]))
        .unwrap();
    let cleared = session
        .quiesce_diagnostics_timed(&uri, mark, DRAIN_IDLE)
        .unwrap();
    assert_eq!(cleared.first.pointer("/params/version"), Some(&json!(2)));
    assert_eq!(cleared.first["params"]["diagnostics"], json!([]));

    let mark = session.publication_mark();
    session.close(&uri).unwrap();
    let closed = session.published_diagnostics_after(&uri, mark).unwrap();
    assert!(closed.pointer("/params/version").is_none_or(Value::is_null));
    assert_eq!(closed["params"]["diagnostics"], json!([]));
    harness::join_session(session, server);
}
