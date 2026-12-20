//! The `check` command: configuration, discovery, watch mode, and diagnostic output.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::SystemTime;

use clap::ArgMatches;
use clap::parser::ValueSource;
use miette::Result;

use ry_config as config;

use crate::CheckArgs;
use crate::pipeline::{self, SourceOverlay, check_project, sort_and_deduplicate_paths};
use ry_workspace::SessionProblem;

/// Drive `ry check`: merge the CLI flags with `ry.toml`, discover the
/// R files, check them once, and keep re-checking in watch mode.
pub(crate) fn run_check(
    args: CheckArgs,
    cli_verbose: u8,
    cli_quiet: u8,
    check_matches: Option<&ArgMatches>,
) -> Result<ExitCode> {
    let CheckArgs {
        paths,
        stdin_filename,
        error,
        warn,
        ignore,
        typeshed,
        error_on_warning,
        exit_zero,
        profile,
        preview,
        output_format,
        color,
        watch,
        fix,
        unsafe_fixes,
        statistics,
        explain_files,
        write_baseline,
        baseline,
        min_confidence,
    } = args;

    let stdin_count = paths.iter().filter(|path| path.as_os_str() == "-").count();
    let stdin_path = match (stdin_count, stdin_filename) {
        (0, None) => None,
        (0, Some(_)) => return Err(miette::miette!("--stdin-filename requires a `-` input")),
        (1, None) => return Err(miette::miette!("`-` requires --stdin-filename PATH")),
        (1, Some(path)) => Some(path),
        _ => return Err(miette::miette!("stdin (`-`) may be supplied only once")),
    };
    if watch && stdin_path.is_some() {
        return Err(miette::miette!("--watch cannot be used with stdin (`-`)"));
    }
    if fix && stdin_path.is_some() {
        return Err(miette::miette!("--fix cannot be used with stdin (`-`)"));
    }
    if stdin_path.as_ref().is_some_and(|path| path.is_dir()) {
        return Err(miette::miette!(
            "--stdin-filename must name a source file, not a directory"
        ));
    }

    // Config discovery is anchored at the first input path (itself for a
    // directory, its parent for a file — `Config::discover` applies that
    // rule) or at the working directory when no paths were given, the
    // same anchor `ry dump-types` uses. Owned so watch mode can
    // re-discover after `paths` moves into `search_roots` below.
    let search_start: PathBuf = paths
        .first()
        .map(|path| {
            if path.as_os_str() == "-" {
                stdin_path
                    .as_deref()
                    .map_or(std::path::Path::new("."), source_parent)
                    .to_path_buf()
            } else {
                path.clone()
            }
        })
        .unwrap_or_else(|| PathBuf::from("."));

    // Forward `None` for scalars the CLI did not set explicitly, so the
    // config file's value wins. The overrides are retained for watch
    // mode, which re-merges them over every reloaded `ry.toml`.
    let m = check_matches;

    let overrides = config::CliOverrides {
        error,
        warn,
        ignore,
        typeshed,
        baseline,
        error_on_warning: flag_set(m, "error_on_warning").then_some(error_on_warning),
        exit_zero: flag_set(m, "exit_zero").then_some(exit_zero),
        profile: profile.map(Into::into),
        preview: flag_set(m, "preview").then_some(preview),
        output_format: flag_set(m, "output_format").then_some(output_format.to_string()),
        verbose: cli_verbose,
        quiet: cli_quiet,
    };

    // Regeneration snapshots what the run reports as it stands, so the
    // configured baseline is neither loaded nor subtracted: subtracting
    // first would empty the file on an unchanged project and resurrect
    // every accepted finding on the next plain check. This
    // mirrors at the config level the clap conflict between
    // `--write-baseline` and `--baseline` (an explicit baseline failure is
    // therefore unreachable here); a genuinely fixed finding still drops
    // out because the snapshot is rebuilt from the current diagnostics.
    let loaded = ry_workspace::AnalysisSession::load(
        &session_spec(&search_start, &overrides, write_baseline.is_none()),
        None,
    );
    // A malformed config aborts so the user notices the typo rather than
    // silently running with defaults. A configured baseline that fails
    // only warns; `--baseline` fails the run.
    let mut stub_warnings = Vec::new();
    for problem in loaded.problems {
        match problem {
            SessionProblem::Config(error) => {
                crate::eprintln_safe!("ry: {error}");
                return Ok(ExitCode::FAILURE);
            }
            SessionProblem::Stubs(warning) => stub_warnings.push(warning),
            // Never reported here: startup has no previous session to keep
            // stubs from.
            SessionProblem::StubsRetained => {}
            SessionProblem::Baseline { error, explicit } => {
                if explicit {
                    return Err(error);
                }
                crate::eprintln_safe!("ry: warning: {error}");
            }
        }
    }
    let session = loaded.session;
    let cfg = session.config();

    // Initialize after config discovery so ry.toml verbosity takes effect.
    init_tracing(cfg.verbose, cfg.quiet);

    let format = ry_checker::format::OutputFormat::parse(&cfg.output_format).ok_or_else(|| {
        miette::miette!(
            "unknown --output-format `{}`; expected one of: full, concise, json, github, gitlab, junit",
            cfg.output_format
        )
    })?;
    if watch && !format.is_human() {
        crate::eprintln_safe!("ry: --watch requires the full or concise output format");
        return Ok(ExitCode::FAILURE);
    }
    let color_choice = color;
    let color = color.enabled(format);
    // An early exit still needs a complete machine-readable report.
    let print_empty_report = || -> Result<()> {
        crate::output::write_stdout(&render_diagnostics(&[], format, &HashMap::new(), color))
    };
    let filter = ry_checker::filter_from_config(cfg);
    for warning in stub_warnings {
        crate::eprintln_safe!("ry: warning: {warning}");
    }

    // Collect the initial file set via the shared bounded discovery
    // module. CLI and LSP use the same eligibility, extension,
    // hidden-directory, symlink, exclude, and test-fixture rules.
    let mut search_roots: Vec<PathBuf> = paths
        .into_iter()
        .filter(|path| path.as_os_str() != "-")
        .collect();
    if search_roots.is_empty() && stdin_path.is_none() {
        search_roots.push(PathBuf::from("."));
    }

    // Every requested input root must exist, so a typo'd CI path cannot
    // check as clean. The run aborts before checking anything, like
    // `ry dump-types` does for missing inputs.
    let missing: Vec<&PathBuf> = search_roots.iter().filter(|root| !root.exists()).collect();
    if !missing.is_empty() {
        for root in &missing {
            crate::eprintln_safe!("ry: {}: no such file or directory", root.display());
        }
        print_empty_report()?;
        return Ok(discovery_exit_code(cfg));
    }

    let scan = rescan(
        &search_roots,
        session.config_root(),
        cfg,
        true,
        explain_files,
    );
    report_read_errors(&scan.read_errors);
    let mut all_paths = scan.paths;

    // The operand `-` is an explicit source, just like an explicitly named
    // file: it is checked even when a directory walk would exclude it.
    let overlay = match stdin_path {
        Some(path) => {
            let Some(overlay) = read_stdin_overlay(
                &path,
                &mut all_paths,
                &search_roots,
                cfg.index.max_file_bytes,
            )?
            else {
                print_empty_report()?;
                return Ok(discovery_exit_code(cfg));
            };
            if explain_files {
                crate::eprintln_safe!("ry: include {} (stdin overlay)", overlay.path.display());
            }
            Some(overlay)
        }
        None => None,
    };

    // A readable-but-empty discovery result enters the watch loop with
    // zero files instead of exiting: the loop's rescan already detects
    // membership growth, so the first created `.R` file triggers a
    // re-check. The read-error branch below still fails the run in
    // watch mode: an unreadable root is a discovery failure, not a quiet
    // empty set.
    if all_paths.is_empty() && !(watch && scan.read_errors.is_empty()) {
        print_empty_report()?;
        if scan.read_errors.is_empty() {
            let roots = search_roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            crate::eprintln_safe!("ry: no .R / .r files found in {roots}");
            return Ok(ExitCode::SUCCESS);
        }
        // Nothing was discovered because the walk could not read a root;
        // the errors above already say why. The informational "no files
        // found" note would mislabel that I/O failure as an intentional
        // empty set.
        return Ok(discovery_exit_code(cfg));
    }

    // Watch mode reloads these when a config input changes.
    let mut state = WatchState::new(
        &search_start,
        session,
        filter,
        format,
        color_choice,
        overrides,
    );

    // Snapshot the watched inputs before a pass reads them, so an edit
    // landing during the pass differs on the next poll.
    let (mut config_stamps, mut source_stamps) = if watch {
        (
            state.config_inputs(),
            state.source_inputs(&search_roots, &all_paths),
        )
    } else {
        Default::default()
    };

    let min_confidence = min_confidence.into();
    let mut result = run_check_once(
        &all_paths,
        overlay.as_ref(),
        &state.check_context(min_confidence, statistics),
    )?;
    let mut fixes = crate::fix::Summary::default();
    if fix {
        // Fix, then re-check what the edits produced, until a pass
        // applies nothing. The final pass is the one reported.
        for _ in 0..crate::fix::MAX_PASSES {
            let wrote = crate::fix::apply_fixes(
                &result.diagnostics,
                &result.srcs,
                &result.native_paths,
                unsafe_fixes,
                &mut fixes,
            );
            if !wrote {
                break;
            }
            result = run_check_once(
                &all_paths,
                None,
                &state.check_context(min_confidence, statistics),
            )?;
        }
        fixes.report(unsafe_fixes);
    }
    result.print_diagnostics(&state.check_context(min_confidence, statistics))?;
    if explain_files {
        for pkg in &result.resolved_packages {
            match pkg.version.as_deref() {
                Some(version) => crate::eprintln_safe!(
                    "ry: package {} {} ({})",
                    pkg.name,
                    version,
                    pkg.library.display()
                ),
                None => {
                    crate::eprintln_safe!("ry: package {} ({})", pkg.name, pkg.library.display())
                }
            }
        }
    }
    // Directories the initial scan could not read fail the run like
    // parse errors do, even when every discovered file checks clean.
    result.discovery_errors = scan.read_errors.len();
    if let Some(path) = write_baseline.as_deref() {
        config::write_baseline_file(path, &result.diagnostics, state.config_root())?;
        // The run's own baseline write is not an edit to react to.
        if watch {
            let identity = |p: &Path| config::canonical_path(p).unwrap_or_else(|_| p.to_path_buf());
            let written = identity(path);
            for (watched, stamp) in &mut config_stamps {
                if identity(watched) == written {
                    *stamp = mtime(watched);
                }
            }
        }
    }
    result.print_summary(state.format(), statistics);

    if !watch {
        // A file `--fix` could not read or write fails the run.
        if fixes.failed() {
            return Ok(ExitCode::FAILURE);
        }
        return Ok(result.exit_code(state.config()));
    }

    crate::eprintln_safe!(
        "ry: watching {} file(s) for changes (Ctrl+C to stop)...",
        all_paths.len()
    );

    let poll_interval = std::time::Duration::from_millis(500);
    loop {
        std::thread::sleep(poll_interval);

        // Reload before the rescan so discovery runs under the new config.
        let config_changed = state.config_inputs() != config_stamps;
        if config_changed {
            state.reload();
            // The reload can move the baseline and the stub dirs.
            config_stamps = state.config_inputs();
        }

        // Truncation was already reported on the initial scan.
        let current = rescan(
            &search_roots,
            state.config_root(),
            state.config(),
            false,
            false,
        );
        let sources = state.source_inputs(&search_roots, &current.paths);
        if !config_changed && sources == source_stamps {
            continue;
        }
        source_stamps = sources;
        all_paths = current.paths;
        // A root that stopped being readable dropped files out of the set.
        report_read_errors(&current.read_errors);
        // Clear the screen with ANSI escapes instead of spawning `clear`.
        crate::eprint_safe!("\x1b[2J\x1b[H");
        let result = run_check_once(
            &all_paths,
            None,
            &state.check_context(min_confidence, statistics),
        )?;
        result.print_diagnostics(&state.check_context(min_confidence, statistics))?;
        result.print_summary(state.format(), statistics);
    }
}

/// `(path, mtime)` pairs, sorted by path. A missing path stamps `None`, so
/// creating or deleting a watched file counts as a change.
type Stamps = Vec<(PathBuf, Option<SystemTime>)>;

fn stamps(mut paths: Vec<PathBuf>) -> Stamps {
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| {
            let stamp = mtime(&path);
            (path, stamp)
        })
        .collect()
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
}

/// Everything a check pass reads besides the R files and package metadata.
/// Watch mode reloads it when one of its files changes.
struct WatchState {
    /// Anchor for config re-discovery (first CLI path, or `.`).
    search_start: PathBuf,
    /// Config, stubs, and baseline. The config root is also the
    /// baseline-relative repo root and the resolution fallback.
    session: ry_workspace::AnalysisSession,
    filter: ry_checker::SeverityFilter,
    scoped_policy: ry_checker::ScopedRulePolicy,
    format: ry_checker::format::OutputFormat,
    color_choice: crate::ColorChoice,
    /// Re-merged over every reloaded config so flags keep winning.
    overrides: config::CliOverrides,
    /// A broken `ry.toml` or baseline keeps the last good inputs and warns
    /// once until the file loads again.
    config_broken: bool,
    baseline_broken: bool,
}

impl WatchState {
    fn new(
        search_start: &Path,
        session: ry_workspace::AnalysisSession,
        filter: ry_checker::SeverityFilter,
        format: ry_checker::format::OutputFormat,
        color_choice: crate::ColorChoice,
        overrides: config::CliOverrides,
    ) -> Self {
        let scoped_policy = scoped_policy(session.config(), &overrides);
        Self {
            search_start: search_start.to_path_buf(),
            session,
            filter,
            scoped_policy,
            format,
            color_choice,
            overrides,
            config_broken: false,
            baseline_broken: false,
        }
    }

    fn config(&self) -> &config::Config {
        self.session.config()
    }

    fn config_root(&self) -> Option<&Path> {
        self.session.config_root()
    }

    fn format(&self) -> ry_checker::format::OutputFormat {
        self.format
    }

    fn check_context(
        &self,
        min_confidence: ry_checker::Confidence,
        statistics: bool,
    ) -> CheckContext<'_> {
        CheckContext {
            statistics,
            filter: &self.filter,
            scoped_policy: &self.scoped_policy,
            format: self.format,
            resolution_config: self.session.config(),
            user_stubs: Arc::clone(self.session.stubs()),
            color: self.color_choice.enabled(self.format),
            baseline: self.session.baseline(),
            repo_root: self.session.config_root(),
            min_confidence,
        }
    }

    /// The `ry.toml` candidates, the effective baseline, and the stub files.
    /// A change reloads the config. Candidates are watched even when absent
    /// so a nearer `ry.toml` created mid-watch wins, as in a fresh run.
    fn config_inputs(&self) -> Stamps {
        let mut paths = config::config_candidates(&self.search_start);
        paths.extend(self.config().baseline.clone());
        paths.extend(stub_files(&self.config().typeshed));
        stamps(paths)
    }

    /// The R files and the package metadata they resolve against. A change
    /// re-runs the check without a reload.
    fn source_inputs(&self, search_roots: &[PathBuf], discovered: &[PathBuf]) -> Stamps {
        let mut paths = discovered.to_vec();
        paths.extend(package_meta_paths(
            search_roots,
            discovered,
            self.config_root(),
        ));
        stamps(paths)
    }

    /// Re-discover and re-merge the config, then rebuild everything derived
    /// from it. Failures keep the last good inputs. A machine-readable
    /// `output_format` counts as a failure because startup rejects it for
    /// watch mode.
    fn reload(&mut self) {
        // The baseline reloads below, with watch mode's own warn-once rules.
        let spec = session_spec(&self.search_start, &self.overrides, false);
        let loaded = ry_workspace::AnalysisSession::load(&spec, Some(&self.session));
        let mut stub_warnings = Vec::new();
        let mut stubs_retained = false;
        for problem in loaded.problems {
            match problem {
                SessionProblem::Config(error) => {
                    return self.warn_config_broken(&error.to_string());
                }
                SessionProblem::Stubs(warning) => stub_warnings.push(warning),
                SessionProblem::StubsRetained => stubs_retained = true,
                // The baseline is skipped for `reload_baseline` below.
                SessionProblem::Baseline { .. } => {}
            }
        }
        let mut session = loaded.session;
        let output_format = &session.config().output_format;
        match ry_checker::format::OutputFormat::parse(output_format) {
            Some(format) if !format.is_human() => self.warn_config_broken(&format!(
                "--watch requires the full or concise output format, not `{output_format}`"
            )),
            Some(format) => {
                if self.config_broken {
                    self.config_broken = false;
                    crate::eprintln_safe!("ry: ry.toml parses again; reloaded configuration");
                }
                // Baseline keys are relative to the config root, so the last
                // good entries carry over only while it stays put.
                if session.config_root() == self.session.config_root() {
                    session.set_baseline(self.session.baseline().cloned());
                }
                self.session = session;
                self.format = format;
                self.filter = ry_checker::filter_from_config(self.session.config());
                self.scoped_policy = scoped_policy(self.session.config(), &self.overrides);
                for warning in stub_warnings {
                    crate::eprintln_safe!("ry: warning: {warning}");
                }
                if stubs_retained {
                    crate::eprintln_safe!(
                        "ry: warning: all configured typeshed directories failed to load; keeping previous stubs"
                    );
                }
                self.reload_baseline();
            }
            None => self.warn_config_broken(&format!(
                "unknown --output-format `{output_format}`; expected one of: full, concise, json, github, gitlab, junit"
            )),
        }
    }

    /// Reload the effective baseline. A broken baseline keeps the last good
    /// entries. A deleted config-level baseline settles to no baseline, as a
    /// fresh run does. A deleted `--baseline` keeps the previous entries
    /// because startup aborts on it.
    fn reload_baseline(&mut self) {
        // Startup aborts on `--baseline` load errors, so reloads report them
        // too.
        let explicit = self.overrides.baseline.is_some();
        let path = self.config().baseline.clone();
        match path.as_deref() {
            Some(path) => match config::load_baseline(path) {
                Ok(value) => {
                    if self.baseline_broken {
                        self.baseline_broken = false;
                        crate::eprintln_safe!(
                            "ry: baseline {} loads again; reloaded",
                            path.display()
                        );
                    }
                    self.session.set_baseline(Some(value));
                }
                Err(error) => {
                    if ry_workspace::baseline_removed(path) && !explicit {
                        if self.session.baseline().is_some() {
                            self.session.set_baseline(None);
                            crate::eprintln_safe!("ry: warning: {error}");
                        }
                        self.baseline_broken = false;
                    } else if !self.baseline_broken {
                        self.baseline_broken = true;
                        if explicit && self.session.baseline().is_some() {
                            crate::eprintln_safe!(
                                "ry: warning: {error}; keeping the previous baseline"
                            );
                        } else {
                            crate::eprintln_safe!("ry: warning: {error}");
                        }
                    }
                }
            },
            None => {
                self.session.set_baseline(None);
                self.baseline_broken = false;
            }
        }
    }

    fn warn_config_broken(&mut self, error: &str) {
        if !self.config_broken {
            self.config_broken = true;
            crate::eprintln_safe!("ry: warning: {error}; keeping the last good configuration");
        }
    }
}

/// The session `ry check` runs under: the `ry.toml` nearest `search_start`
/// with the command-line flags over it. Excludes and baseline keys anchor
/// at the config's directory, else the working directory.
pub(crate) fn session_spec(
    search_start: &Path,
    overrides: &config::CliOverrides,
    load_baseline: bool,
) -> ry_workspace::SessionSpec {
    ry_workspace::SessionSpec {
        config: ry_workspace::ConfigSource::Discover(search_start.to_path_buf()),
        overrides: overrides.clone(),
        default_anchor: None,
        load_baseline,
    }
}

/// Per-path rule tables; explicit CLI rule flags keep precedence over them.
fn scoped_policy(
    cfg: &config::Config,
    overrides: &config::CliOverrides,
) -> ry_checker::ScopedRulePolicy {
    let protected = overrides
        .error
        .iter()
        .chain(&overrides.warn)
        .chain(&overrides.ignore)
        .cloned()
        .collect::<Vec<_>>();
    ry_checker::ScopedRulePolicy::new(cfg, &protected)
}

/// Resolve `path` against the working directory and fold `.` and `..`
/// lexically. `canonicalize` is not an option because watched metadata may
/// not exist yet. Folding keeps a relative input walking the same ancestors
/// as an absolute one, where `Path::new("pkg").parent()` would stop the walk
/// at the empty path. A `..` across a symlink folds to a path the kernel does
/// not resolve, which costs at most a missed refresh.
fn absolutize(path: &Path) -> PathBuf {
    let joined = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(path);
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// DESCRIPTION and NAMESPACE paths that affect how the roots and the
/// discovered files resolve, sorted and deduplicated. Absent files are
/// included so creating one triggers a re-check.
///
/// Each chain starts at a root (a file root's parent) or a discovered
/// file's parent and walks up to the first absorbing ancestor, inclusive:
/// a directory an earlier chain covered, one with an existing DESCRIPTION,
/// or the config root. A fresh check groups each file by its nearest
/// DESCRIPTION (`enclosing_package_root`), so nothing above that boundary
/// changes resolution. Stopping at the config root keeps `/`, `/tmp`, and
/// `$HOME` out of the set, at the cost of not noticing a package root
/// created above it.
fn package_meta_paths(
    search_roots: &[PathBuf],
    discovered: &[PathBuf],
    config_anchor: Option<&Path>,
) -> Vec<PathBuf> {
    let anchor = config_anchor.map(absolutize);
    let mut paths = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut chains: Vec<&Path> = search_roots
        .iter()
        .map(|root| {
            if root.is_file() {
                root.parent().unwrap_or(Path::new("."))
            } else {
                root.as_path()
            }
        })
        .collect();
    chains.extend(discovered.iter().filter_map(|file| file.parent()));
    for start in chains {
        let mut dir: PathBuf = absolutize(start);
        while seen.insert(dir.clone()) {
            paths.push(dir.join("DESCRIPTION"));
            paths.push(dir.join("NAMESPACE"));
            if dir.join("DESCRIPTION").is_file() || Some(&dir) == anchor.as_ref() {
                break;
            }
            match dir.parent() {
                Some(parent) => dir = parent.to_path_buf(),
                None => break,
            }
        }
    }
    paths.sort();
    paths
}

/// The files the stub loader reads from `dirs`: flat plus one nesting
/// level, like `discover_stub_files`. A missing dir stands in for its
/// files so creating it triggers a reload.
fn stub_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            files.push(dir.clone());
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if !path.is_dir() {
                files.push(path);
            } else if let Ok(nested) = std::fs::read_dir(&path) {
                files.extend(
                    nested
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| !path.is_dir()),
                );
            }
        }
    }
    files
}

/// Result of a single check pass: the diagnostics, file count, and
/// parse error count. Used by both one-shot and watch mode to print
/// results and compute the exit code.
pub(crate) struct CheckResult {
    diagnostics: Vec<ry_checker::Diagnostic>,
    file_count: usize,
    parse_errors: usize,
    /// Serialized R data files (`.rda`/`.rdata`) that exceeded the byte cap
    /// and were reduced to a file-stem binding, so unbound-variable (RY010)
    /// analysis for their scope is less precise than usual. Each entry is a
    /// human-readable `path (reason)` string. Surfaced in the summary line
    /// and `--statistics` rather than as a diagnostic so the JSON/diagnostic
    /// stream (consumed by the ecosystem harness) stays stable.
    degraded: Vec<String>,
    /// Directories that could not be read while discovering the input
    /// set. Like parse errors, they fail the run's exit code: a
    /// partially undiscoverable input must not look like a clean check.
    discovery_errors: usize,
    /// Installed packages resolved from R libraries during workspace context
    /// resolution, reported by `--explain-files` on stderr (#812).
    resolved_packages: Vec<ry_workspace::ResolvedPackage>,
    /// The checked text by display path, for rendering and `--fix`.
    srcs: HashMap<String, String>,
    /// The file each parsed display path was read from, for `--fix`;
    /// `None` when several native files share that display path.
    native_paths: HashMap<String, Option<PathBuf>>,
    /// Per checked file, its opacity statistics; empty without
    /// `--statistics` (#809).
    opacity: Vec<(String, ry_checker::OpacitySummary)>,
}

/// Whether parser recovery indicates that a file is probably not R source.
///
/// Two guards, so foreign files whose syntax produces many recoverable R
/// expressions are still caught while ordinary R files with a few syntax
/// errors pass: more parse errors than statements, or at least 5 errors
/// making up 15% of statements.
fn is_probably_not_r_source(file: &ry_core::SourceFile) -> bool {
    let parse_errors = file.parse_errors.len();
    let statements = file.stmts.len();

    parse_errors > statements || (parse_errors >= 5 && parse_errors * 100 >= 15 * statements.max(1))
}

impl CheckResult {
    /// Diagnostics go to stdout (matches ruff/ty): `ry check > log`
    /// captures the diagnostics, while the summary line and watch-mode
    /// chrome go to stderr.
    fn print_diagnostics(&self, ctx: &CheckContext) -> Result<()> {
        let rendered = render_diagnostics(&self.diagnostics, ctx.format, &self.srcs, ctx.color);
        if !rendered.is_empty() {
            crate::output::write_stdout(&rendered)?;
        }
        Ok(())
    }

    fn print_summary(&self, format: ry_checker::format::OutputFormat, statistics: bool) {
        // Suppress the human summary line for machine-readable formats
        // so it can't corrupt JSON/Github/Gitlab/Junit output (it goes
        // to stderr, but consumers that merge stderr would see it).
        if !format.is_human() && !statistics {
            return;
        }
        // --statistics: per-rule counts (ruff's --statistics). Printed
        // to stderr (with the summary) so it never corrupts the stdout
        // diagnostic stream. Sorted by count descending.
        if statistics {
            let mut counts: std::collections::BTreeMap<&str, (usize, ry_checker::Severity)> =
                std::collections::BTreeMap::new();
            for d in &self.diagnostics {
                counts
                    .entry(d.code)
                    .and_modify(|(c, _)| *c += 1)
                    .or_insert((1, d.severity));
            }
            let mut rows: Vec<_> = counts.into_iter().collect();
            rows.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
            crate::eprintln_safe!("ry: statistics ({} unique rule(s))", rows.len());
            for (code, (n, sev)) in rows {
                crate::eprintln_safe!("  {code:<6} {n:>4}  {sev}");
            }
            crate::eprintln_safe!(
                "ry: checked {} file(s), {} diagnostic(s)",
                self.file_count,
                self.diagnostics.len()
            );
            if !self.opacity.is_empty() {
                crate::eprint_safe!("{}", crate::opacity::render_text(&self.opacity));
            }
            self.print_degraded();
            return;
        }
        let (errors, warnings) = self.counts();
        crate::eprintln_safe!(
            "ry: checked {} file(s), {} error(s), {} warning(s)",
            self.file_count,
            errors,
            warnings
        );
        self.print_degraded();
    }

    /// Error and warning counts, shared by the summary line and the exit
    /// code so the two can never disagree.
    fn counts(&self) -> (usize, usize) {
        let errors = self
            .diagnostics
            .iter()
            .filter(|d| d.severity == ry_checker::Severity::Error)
            .count();
        let warnings = self
            .diagnostics
            .iter()
            .filter(|d| d.severity == ry_checker::Severity::Warning)
            .count();
        (errors, warnings)
    }

    /// Surface scopes whose RY010 (unbound-variable) precision dropped
    /// because a serialized data file could not be inventoried. Printed to stderr (never the stdout
    /// diagnostic stream) so it is visible in both the human summary and
    /// `--statistics` without disturbing machine-readable output.
    fn print_degraded(&self) {
        if self.degraded.is_empty() {
            return;
        }
        crate::eprintln_safe!(
            "ry: {} degraded scope(s) — serialized inventory unavailable; RY010 precision may be reduced:",
            self.degraded.len()
        );
        for note in &self.degraded {
            crate::eprintln_safe!("  - {note}");
        }
        crate::eprintln_safe!(
            "ry: inspect the listed files; raise `max-serialized-bytes` only for decoded-byte limit failures"
        );
    }

    fn exit_code(&self, cfg: &config::Config) -> ExitCode {
        let (errors, warnings) = self.counts();
        let failed = errors > 0
            || self.parse_errors > 0
            || self.discovery_errors > 0
            || (cfg.error_on_warning && warnings > 0);
        if cfg.exit_zero || !failed {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

/// The resolved inputs of one check pass: the config-derived settings
/// the file set is checked under. The file set itself stays a parameter
/// of `run_check_once` because watch iterations change it.
pub(crate) struct CheckContext<'a> {
    /// `--statistics`: also capture opacity statistics (#809).
    statistics: bool,
    filter: &'a ry_checker::SeverityFilter,
    scoped_policy: &'a ry_checker::ScopedRulePolicy,
    format: ry_checker::format::OutputFormat,
    resolution_config: &'a config::Config,
    user_stubs: Arc<std::collections::BTreeMap<String, ry_typeshed::Typeshed>>,
    color: bool,
    baseline: Option<&'a config::Baseline>,
    repo_root: Option<&'a std::path::Path>,
    min_confidence: ry_checker::Confidence,
}

/// check's parse-failure policy: report every unreadable or unparseable
/// file on stderr and keep going. Failed files drop out of the pass and
/// count as parse errors, which fail the run's exit code. Each one also
/// comes back as a file-level RY000, at the parser's position when it has
/// one, so machine-readable output names the file too (#743). Source
/// nested past ry's limit at a depth R allows comes back as an RY129
/// warning instead and is not a parse error (#887).
fn report_check_parse_failure(
    path: &std::path::Path,
    error: &pipeline::ParseError,
) -> ry_checker::Diagnostic {
    match error {
        pipeline::ParseError::Read(error) => {
            crate::eprintln_safe!("ry: {}: {}", path.display(), error)
        }
        pipeline::ParseError::Parse {
            error: error @ ry_core::ParseError::NestingLimit { .. },
            ..
        } => crate::eprintln_safe!("ry: {}: {}", path.display(), error),
        pipeline::ParseError::Parse { error, .. } => {
            crate::eprintln_safe!("ry: {}: parse error: {}", path.display(), error)
        }
    }
    ry_checker::frontend::parse_failure(&path.to_string_lossy(), error)
}

/// Core check logic: parse all files, run the project checker, apply
/// the severity filter, print diagnostics, and return a summary. Used
/// by both one-shot `ry check` and `ry check --watch` iterations.
fn run_check_once(
    paths: &[PathBuf],
    overlay: Option<&SourceOverlay>,
    ctx: &CheckContext,
) -> Result<CheckResult> {
    let mut all_diagnostics: Vec<ry_checker::Diagnostic> = Vec::new();
    let mut srcs: HashMap<String, String> = HashMap::new();
    let mut native_paths: HashMap<String, Option<PathBuf>> = HashMap::new();
    let mut parse_errors = 0usize;
    let mut file_count = 0usize;
    let mut synthetic_diagnostics = Vec::new();
    // Degraded scopes (serialized data over the byte cap), deduplicated and
    // sorted for a stable summary. Keyed on the formatted `path (reason)`.
    let mut degraded: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    // Parallel parsing through the shared thread-local parser pool.
    let failures = std::sync::Mutex::new(Vec::new());
    let all_parsed = pipeline::parse_files(paths, overlay, |path, error| {
        let diagnostic = report_check_parse_failure(path, error);
        // The rejected text renders the RY000's column like any finding's.
        let text = match error {
            pipeline::ParseError::Parse { text, .. } => Some(text.clone()),
            pipeline::ParseError::Read(_) => None,
        };
        failures.lock().expect("parse-failure list lock").push((
            path.to_path_buf(),
            diagnostic,
            text,
        ));
        pipeline::FailureAction::Skip
    })
    .expect("check's parse-failure policy never aborts");
    let failures = failures.into_inner().expect("parse-failure list lock");
    let not_analyzed = failures
        .iter()
        .filter(|(_, diagnostic, _)| diagnostic.code == ry_checker::rules::NESTING_LIMIT)
        .count();
    parse_errors += paths.len() - all_parsed.len() - not_analyzed;
    for (path, diagnostic, text) in failures {
        if let Some(text) = text {
            srcs.insert(diagnostic.path.clone(), text);
        }
        synthetic_diagnostics.push((path, diagnostic));
    }
    let mut parsed = Vec::with_capacity(all_parsed.len());
    for parsed_file in all_parsed {
        file_count += 1;
        srcs.insert(parsed_file.path.clone(), parsed_file.source.clone());
        let native_path = parsed_file.native_or_display_path();
        native_paths
            .entry(parsed_file.path.clone())
            .and_modify(|known| {
                if known.as_deref() != Some(native_path) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(native_path.to_path_buf()));
        if !ry_workspace::reports::is_report_path(native_path)
            && is_probably_not_r_source(&parsed_file)
        {
            synthetic_diagnostics.push((
                native_path.to_path_buf(),
                ry_checker::Diagnostic::new(
                    ry_checker::Severity::Info,
                    ry_core::Span::new(0, 1, 0, 0),
                    &parsed_file.path,
                    "RY097",
                    "File does not appear to be R source; diagnostics suppressed.",
                ),
            ));
        } else {
            parsed.push(parsed_file);
        }
    }

    // Same per-package grouping as `ry dump-types`; check's fallback
    // resolution root for non-package files is the config root (check has
    // no --project-root flag), else the working directory.
    let groups = pipeline::resolve_groups(
        &parsed,
        ctx.resolution_config,
        &ctx.user_stubs,
        &[ctx.repo_root],
    )?;

    // Post-processing runs through the shared pipeline
    // (`ry_checker::post_process`), so the CLI and the LSP apply one order.
    // Suppression comments and the severity filter run per file here.
    // `post_demotion` then runs on the collected result below.
    let mut resolved_packages = std::collections::BTreeMap::new();
    let mut opacity = Vec::new();
    for group in groups {
        let files: Vec<_> = group
            .indices
            .iter()
            .map(|&index| Arc::clone(&parsed[index]))
            .collect();
        let adopted = pipeline::adopted_records(&files, ctx.resolution_config);
        // Declined records originate from scoped UTF-8 native paths, so these
        // paths preserve their authored file identity.
        synthetic_diagnostics.extend(
            adopted
                .diagnostics
                .into_iter()
                .map(|diagnostic| (PathBuf::from(&diagnostic.path), diagnostic)),
        );
        for (path, reason) in &group.context.degraded_scopes {
            degraded.insert(format!("{} ({})", path.display(), reason.description()));
        }
        for pkg in group.context.resolved_packages.values() {
            resolved_packages
                .entry((pkg.name.clone(), pkg.library.clone()))
                .or_insert_with(|| pkg.clone());
        }
        let script_entrypoint =
            pipeline::script_entrypoint_for_group(&group, ctx.resolution_config);
        let input = pipeline::CheckInput::new(
            &parsed,
            &group.indices,
            &ctx.user_stubs,
            group.context,
            script_entrypoint,
        );
        let mut related_sources = HashMap::new();
        let checked = check_project(
            input,
            adopted.records,
            ctx.statistics.then_some(&mut opacity),
            &mut related_sources,
        );
        for (path, text) in related_sources {
            if !srcs.contains_key(&path) && native_paths.get(&path) != Some(&None) {
                srcs.insert(path, text);
            }
        }
        debug_assert_eq!(files.len(), checked.len());
        for (file, (path, diagnostics)) in files.iter().zip(checked) {
            let filter = ctx
                .scoped_policy
                .filter_for(file.native_or_display_path(), ctx.filter);
            let post = ry_checker::PostProcess {
                filter: &filter,
                baseline: ctx.baseline,
                min_confidence: ctx.min_confidence,
                repo_root: ctx.repo_root,
            };
            all_diagnostics.extend(post.pre_demotion(diagnostics, &path, Some(file.as_ref())));
        }
    }
    // File-level synthetic findings have no unambiguous source comment to
    // honor, so they enter the pipeline at the severity filter.
    for (native_path, diagnostic) in synthetic_diagnostics {
        let filter = ctx.scoped_policy.filter_for(&native_path, ctx.filter);
        let mut diagnostics = vec![diagnostic];
        ry_checker::apply_filter_to_diagnostics(&mut diagnostics, &filter);
        all_diagnostics.extend(diagnostics);
    }

    let post = ry_checker::PostProcess {
        filter: ctx.filter,
        baseline: ctx.baseline,
        min_confidence: ctx.min_confidence,
        repo_root: ctx.repo_root,
    };
    post.post_demotion(&mut all_diagnostics);

    sort_and_deduplicate_diagnostics(&mut all_diagnostics);
    // A display path several native files share names no one source, so
    // neither JSON nor `--fix` may locate an edit in it.
    for diagnostic in &mut all_diagnostics {
        if native_paths.get(&diagnostic.path) == Some(&None) {
            diagnostic.fix = None;
        }
    }

    Ok(CheckResult {
        diagnostics: all_diagnostics,
        file_count,
        parse_errors,
        degraded: degraded.into_iter().collect(),
        discovery_errors: 0,
        resolved_packages: resolved_packages.into_values().collect(),
        srcs,
        native_paths,
        opacity: opacity
            .into_iter()
            .map(|(path, file)| (path, file.summary()))
            .collect(),
    })
}

/// Deterministic diagnostic order (confidence, path, position, code,
/// severity, message), then drop exact duplicates.
pub(crate) fn sort_and_deduplicate_diagnostics(diagnostics: &mut Vec<ry_checker::Diagnostic>) {
    diagnostics.sort_by(|a, b| {
        b.confidence.cmp(&a.confidence).then(
            a.path
                .cmp(&b.path)
                .then(a.span.line.cmp(&b.span.line))
                .then(a.span.col.cmp(&b.span.col))
                .then(a.span.start.cmp(&b.span.start))
                .then(a.span.end.cmp(&b.span.end))
                .then(a.code.cmp(b.code))
                .then(a.severity.as_str().cmp(b.severity.as_str()))
                .then(a.message.cmp(&b.message)),
        )
    });
    diagnostics.dedup_by(|a, b| {
        a.path == b.path
            && a.span == b.span
            && a.code == b.code
            && a.severity == b.severity
            && a.confidence == b.confidence
            && a.message == b.message
    });
}

fn init_tracing(verbose: u8, quiet: u8) {
    let filter = if quiet >= 2 {
        "off"
    } else if quiet == 1 {
        "ry=error"
    } else {
        match verbose {
            0 => "ry=warn",
            1 => "ry=info",
            _ => "ry=trace",
        }
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

/// Returns true if the named argument was explicitly provided on the
/// command line (rather than coming from a clap default value). Used to
/// distinguish "the user passed `--error-on-warning`" from "the field's
/// default of false", which is what lets the `ry.toml` value take
/// effect when the CLI flag is omitted.
fn flag_set(matches: Option<&ArgMatches>, id: &str) -> bool {
    matches.and_then(|m| m.value_source(id)) == Some(ValueSource::CommandLine)
}

fn render_diagnostics(
    diagnostics: &[ry_checker::Diagnostic],
    format: ry_checker::format::OutputFormat,
    srcs: &HashMap<String, String>,
    color: bool,
) -> String {
    if format.is_human() {
        let mut tagged = diagnostics.to_vec();
        for diagnostic in &mut tagged {
            if diagnostic.confidence != ry_checker::Confidence::Medium {
                diagnostic.message = format!(
                    "[{}] {}",
                    diagnostic.confidence.as_str(),
                    diagnostic.message
                );
            }
        }
        return ry_checker::format::render_with_color(&tagged, format, srcs, color);
    }
    ry_checker::format::render_with_color(diagnostics, format, srcs, color)
}

/// Surface a discovery cap hit to the user. A cap hit is never
/// silent: the CLI prints one warning per root when any limit is reached.
pub(crate) fn report_truncation(report: &ry_workspace::TruncationReport, root: &std::path::Path) {
    if !report.any_hit() {
        return;
    }
    if report.max_files_hit {
        crate::eprintln_safe!(
            "ry: warning: file count cap (index.max-files) reached at {}; additional R files were not discovered",
            root.display()
        );
    }
    for (path, size) in &report.oversized_files {
        crate::eprintln_safe!(
            "ry: warning: {} ({} bytes) exceeds the per-file size cap (index.max-file-bytes) and was not discovered",
            path.display(),
            size
        );
    }
    for dir in &report.depth_pruned_dirs {
        crate::eprintln_safe!(
            "ry: warning: directory depth cap (index.max-depth) reached at {}; files below {} were not discovered",
            root.display(),
            dir.display()
        );
    }
}

/// One discovery pass over the search roots: the discovered file set
/// plus the directories the walk could not read.
struct Scan {
    paths: Vec<PathBuf>,
    read_errors: Vec<(PathBuf, String)>,
}

/// Discover the R files under `search_roots` via the shared bounded
/// discovery module and return them sorted and deduplicated, alongside
/// the directories the walk could not read. The two are kept apart so
/// an unreadable root is never mistaken for an intentionally empty or
/// excluded one. `report` surfaces discovery-cap warnings (the
/// initial scan does; quiet watch polls repeat the same roots and stay
/// silent).
fn rescan(
    search_roots: &[PathBuf],
    config_root: Option<&std::path::Path>,
    cfg: &config::Config,
    report: bool,
    explain: bool,
) -> Scan {
    let mut scan = Scan {
        paths: Vec::new(),
        read_errors: Vec::new(),
    };
    for root in search_roots {
        let result =
            ry_workspace::discover_r_files(root, config_root, cfg, cfg.check_test_fixtures);
        if explain {
            for file in &result.files {
                crate::eprintln_safe!("ry: include {}", file.display());
            }
            for (path, reason) in &result.skipped.entries {
                crate::eprintln_safe!("ry: skip {} ({reason})", path.display());
            }
            if result.skipped.omitted > 0 {
                crate::eprintln_safe!(
                    "ry: {} more skipped paths omitted from explanation",
                    result.skipped.omitted
                );
            }
        }
        scan.paths.extend(result.files);
        scan.read_errors.extend(result.read_errors);
        if report {
            report_truncation(&result.truncated, root);
        }
    }
    sort_and_deduplicate_paths(&mut scan.paths);
    scan.read_errors.sort();
    scan.read_errors.dedup();
    scan
}

/// Exit code for a run that could not walk a requested input: failure,
/// unless `--exit-zero` defuses it — the same policy as parse failures.
fn discovery_exit_code(cfg: &config::Config) -> ExitCode {
    if cfg.exit_zero {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Read the `-` operand, bounded like a discovered file, and splice it into
/// `paths` in place of the disk file it names. `Ok(None)` means stdin was
/// unusable; the reason has been printed.
fn read_stdin_overlay(
    logical: &std::path::Path,
    paths: &mut Vec<PathBuf>,
    roots: &[PathBuf],
    limit: u64,
) -> Result<Option<SourceOverlay>> {
    let identity = source_identity(logical)?;
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .lock()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes);
    if let Err(error) = read {
        crate::eprintln_safe!("ry: stdin for {}: {error}", logical.display());
        return Ok(None);
    }
    if bytes.len() as u64 > limit {
        crate::eprintln_safe!(
            "ry: stdin for {} exceeds index.max-file-bytes ({limit} bytes)",
            logical.display()
        );
        return Ok(None);
    }
    let mut spelling = None;
    let mut kept = Vec::with_capacity(paths.len() + 1);
    for path in paths.drain(..) {
        // Directory walks never yield symlinks, so only an explicit operand
        // can name the overlay's file under another file name.
        let candidate = path.file_name() == identity.file_name() || roots.contains(&path);
        if candidate && source_identity(&path)? == identity {
            spelling.get_or_insert(path);
        } else {
            kept.push(path);
        }
    }
    let path = match spelling {
        Some(path) => path,
        None => overlay_path_for_roots(logical, &identity, roots)?,
    };
    kept.push(path.clone());
    sort_and_deduplicate_paths(&mut kept);
    *paths = kept;
    Ok(Some(SourceOverlay { path, bytes }))
}

/// The directory containing `path`, `.` for a bare filename.
fn source_parent(path: &std::path::Path) -> &std::path::Path {
    path.parent()
        .filter(|parent| !parent.is_empty())
        .unwrap_or_else(|| std::path::Path::new("."))
}

/// Resolve the filesystem identity of an existing file or the would-be
/// identity of an unsaved final filename. Canonicalizing the parent first
/// gives `link/../new.R` the OS meaning of `link/..` when `link` is a
/// symlink; lexical `..` folding would alias an unrelated file. The parent
/// must exist, just as it must before an ordinary file can be saved.
fn source_identity(path: &std::path::Path) -> Result<PathBuf> {
    use miette::IntoDiagnostic;

    match config::canonical_path(path) {
        Ok(identity) => Ok(identity),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let name = path
                .file_name()
                .ok_or_else(|| miette::miette!("--stdin-filename must end in a source filename"))?;
            let parent = config::canonical_path(source_parent(path)).map_err(|error| {
                miette::miette!(
                    "cannot resolve parent of --stdin-filename {}: {error}",
                    path.display()
                )
            })?;
            Ok(parent.join(name))
        }
        Err(error) => Err(error).into_diagnostic(),
    }
}

/// Spell an unsaved overlay below the directory root that contains it, so
/// package grouping keys it like its discovered neighbours.
fn overlay_path_for_roots(
    logical: &std::path::Path,
    identity: &std::path::Path,
    roots: &[PathBuf],
) -> Result<PathBuf> {
    for root in roots {
        if root.is_dir()
            && let Ok(relative) = identity.strip_prefix(source_identity(root)?)
        {
            return Ok(root.join(relative));
        }
    }
    Ok(logical.to_path_buf())
}

/// Report directories the discovery walk could not read, in the same
/// one-line shape a read failure gets during parsing (`ry: <path>:
/// <error>`), on stderr so machine-readable stdout stays clean.
fn report_read_errors(read_errors: &[(PathBuf, String)]) {
    for (path, error) in read_errors {
        crate::eprintln_safe!("ry: {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ry_core::Span;

    /// Watch mode keeps a configured baseline whose directory became
    /// unreadable; only a confirmed deletion drops it.
    #[cfg(unix)]
    #[test]
    fn watch_keeps_a_baseline_behind_an_unreadable_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let locked = root.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(
            locked.join("base.json"),
            r#"{"version":1,"entries":[{"path":"a.R","code":"RY003","message":"m","count":1}]}"#,
        )
        .unwrap();
        std::fs::write(root.join("ry.toml"), "baseline = \"locked/base.json\"\n").unwrap();
        let overrides = config::CliOverrides::default();
        let session =
            ry_workspace::AnalysisSession::load(&session_spec(root, &overrides, true), None)
                .session;
        assert!(session.baseline().is_some());
        let mut state = WatchState::new(
            root,
            session,
            ry_checker::SeverityFilter::default(),
            ry_checker::format::OutputFormat::Full,
            crate::ColorChoice::Never,
            overrides,
        );
        // Restores the mode even on panic, so the temp dir can be removed.
        struct Unlock<'a>(&'a Path);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let unlock = Unlock(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged runner reads through the mode bits; nothing to test.
        let unreadable = std::fs::read_dir(&locked).is_err();
        state.reload_baseline();
        let kept = state.session.baseline().is_some();
        drop(unlock);
        if unreadable {
            assert!(kept, "an unreadable directory is not a deleted baseline");
        }
        std::fs::remove_file(locked.join("base.json")).unwrap();
        state.reload_baseline();
        assert!(state.session.baseline().is_none());
    }

    /// Baseline keys are relative to the config root, so a reload that
    /// moves it never keeps the old entries, even when the new baseline is
    /// unreadable.
    #[cfg(unix)]
    #[test]
    fn watch_drops_the_baseline_when_the_config_root_moves() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let sub = root.join("sub");
        let locked = sub.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        let baseline =
            r#"{"version":1,"entries":[{"path":"a.R","code":"RY003","message":"m","count":1}]}"#;
        std::fs::write(root.join("base.json"), baseline).unwrap();
        std::fs::write(locked.join("base.json"), baseline).unwrap();
        std::fs::write(root.join("ry.toml"), "baseline = \"base.json\"\n").unwrap();
        let overrides = config::CliOverrides::default();
        let session =
            ry_workspace::AnalysisSession::load(&session_spec(&sub, &overrides, true), None)
                .session;
        assert_eq!(session.config_root(), Some(root));
        assert!(session.baseline().is_some());
        let mut state = WatchState::new(
            &sub,
            session,
            ry_checker::SeverityFilter::default(),
            ry_checker::format::OutputFormat::Full,
            crate::ColorChoice::Never,
            overrides,
        );
        std::fs::write(sub.join("ry.toml"), "baseline = \"locked/base.json\"\n").unwrap();
        // Restores the mode even on panic, so the temp dir can be removed.
        struct Unlock<'a>(&'a Path);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
            }
        }
        let _unlock = Unlock(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged runner reads through the mode bits; nothing to test.
        if std::fs::read_dir(&locked).is_ok() {
            return;
        }
        state.reload();
        assert_eq!(state.config_root(), Some(sub.as_path()));
        assert!(state.session.baseline().is_none());
    }

    /// `ry check` and the language server build the same session for one
    /// project: config, config root, baseline, stubs, and excludes. The
    /// editor's `baseline` setting matches `--baseline`.
    #[test]
    fn cli_and_lsp_build_the_same_session() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "ry.toml",
            "exclude = [\"vendor/*\"]\nbaseline = \"ry-baseline.json\"\n\
             typeshed = [\"stubs\"]\nignore = [\"RY001\"]\n\
             [[rule-overrides]]\npaths = [\"tests/**\"]\nignore = [\"RY002\"]\n",
        );
        let baseline = |path: &str| {
            format!(
                r#"{{"version":1,"entries":[{{"path":"{path}","code":"RY003","message":"m","count":1}}]}}"#
            )
        };
        write("ry-baseline.json", &baseline("R/a.R"));
        write("explicit.json", &baseline("R/b.R"));
        write(
            "stubs/localdep.json",
            r#"{"schema_version":"1","package":"localdep","version":"test","functions":{}}"#,
        );
        write("R/a.R", "x <- 1\n");
        write("vendor/v.R", "x <- 1\n");

        let cli = |overrides: config::CliOverrides| {
            let loaded =
                ry_workspace::AnalysisSession::load(&session_spec(root, &overrides, true), None);
            assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
            loaded.session
        };
        let explicit = config::CliOverrides {
            baseline: Some(root.join("explicit.json")),
            ..Default::default()
        };
        for (cli, lsp, selected) in [
            (
                cli(Default::default()),
                ry_lsp::folder_session(root, serde_json::json!({})),
                "R/a.R",
            ),
            (
                cli(explicit),
                ry_lsp::folder_session(root, serde_json::json!({"baseline": "explicit.json"})),
                "R/b.R",
            ),
        ] {
            assert_eq!(cli.config_root(), Some(root));
            assert_eq!(cli.config_root(), lsp.config_root());
            assert_eq!(cli.config(), lsp.config());
            assert_eq!(
                cli.baseline().map(|baseline| &baseline.entries),
                lsp.baseline().map(|baseline| &baseline.entries)
            );
            assert_eq!(cli.baseline().unwrap().entries[0].path, selected);
            assert_eq!(
                cli.stubs().keys().collect::<Vec<_>>(),
                lsp.stubs().keys().collect::<Vec<_>>()
            );
            assert!(cli.stubs().contains_key("localdep"));
            assert_eq!(cli.anchor(), lsp.anchor());
            for (path, excluded) in [("vendor/v.R", true), ("R/a.R", false)] {
                let path = root.join(path);
                let path = path.to_str().unwrap();
                assert_eq!(cli.is_excluded(path), excluded, "{path}");
                assert_eq!(lsp.is_excluded(path), excluded, "{path}");
            }
        }
    }

    fn diag(path: &str, line: usize, col: usize, code: &'static str) -> ry_checker::Diagnostic {
        ry_checker::Diagnostic::new(
            ry_checker::Severity::Warning,
            Span::new(line * 10 + col, line * 10 + col + 1, line, col),
            path,
            code,
            "same message",
        )
    }

    /// `run_check_once` with the tail every test shares: JSON output,
    /// default config and severity filter, no stubs, no color, no
    /// baseline, lowest confidence. Tests supply the paths and the repo
    /// root; anything else they vary themselves.
    fn check_files(paths: &[PathBuf], repo_root: Option<&std::path::Path>) -> CheckResult {
        let filter = ry_checker::SeverityFilter::default();
        let resolution_config = config::Config::default();
        run_check_once(
            paths,
            None,
            &CheckContext {
                statistics: false,
                filter: &filter,
                scoped_policy: &ry_checker::ScopedRulePolicy::default(),
                format: ry_checker::format::OutputFormat::Json,
                resolution_config: &resolution_config,
                user_stubs: Arc::new(std::collections::BTreeMap::new()),
                color: false,
                baseline: None,
                repo_root,
                min_confidence: ry_checker::Confidence::Low,
            },
        )
        .unwrap()
    }

    #[test]
    fn diagnostics_are_sorted_and_exact_duplicates_removed() {
        let mut diagnostics = vec![
            diag("b.R", 1, 0, "RY010"),
            diag("a.R", 2, 0, "RY010"),
            diag("a.R", 2, 0, "RY010"),
            diag("a.R", 1, 0, "RY010"),
        ];

        sort_and_deduplicate_diagnostics(&mut diagnostics);

        let positions: Vec<_> = diagnostics
            .iter()
            .map(|d| (d.path.as_str(), d.span.line, d.span.col, d.code))
            .collect();
        assert_eq!(
            positions,
            vec![
                ("a.R", 1, 0, "RY010"),
                ("a.R", 2, 0, "RY010"),
                ("b.R", 1, 0, "RY010"),
            ]
        );
    }

    /// Pin the post-processing order `ry check` applies through
    /// the shared pipeline: inline suppression BEFORE baseline
    /// subtraction (a suppressed occurrence must not consume the count
    /// its unsuppressed twin needs) and the min-confidence threshold
    /// AFTER it (below-threshold occurrences still consume budget).
    #[test]
    fn suppression_subtracts_before_the_baseline_and_the_threshold_after() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("diagnostic.R");
        std::fs::write(
            &file,
            "if (c(TRUE, FALSE)) print(1)  # ry: ignore[RY002]\nif (c(TRUE, FALSE)) print(1)\n",
        )
        .unwrap();
        let baseline = config::Baseline {
            version: 1,
            entries: vec![config::BaselineEntry {
                path: "diagnostic.R".to_string(),
                code: "RY002".to_string(),
                message: "`if` condition has length 2; R requires a length-1 condition".to_string(),
                count: 1,
            }],
        };
        let filter = ry_checker::SeverityFilter::default();
        let resolution_config = config::Config::default();
        let ctx = CheckContext {
            statistics: false,
            filter: &filter,
            scoped_policy: &ry_checker::ScopedRulePolicy::default(),
            format: ry_checker::format::OutputFormat::Json,
            resolution_config: &resolution_config,
            user_stubs: Arc::new(std::collections::BTreeMap::new()),
            color: false,
            baseline: Some(&baseline),
            repo_root: Some(root),
            min_confidence: ry_checker::Confidence::Low,
        };

        // Two identical findings, the first suppressed: the suppression
        // drops it before the baseline subtracts, so the count absorbs
        // the unsuppressed twin and the run is quiet. Subtracting first
        // would consume the count on the suppressed occurrence and
        // leave the twin reported.
        let result = run_check_once(std::slice::from_ref(&file), None, &ctx).unwrap();
        assert_eq!(result.diagnostics.len(), 0);

        // The same shape without the suppression comment shows the twin
        // (proving the quiet run above is the baseline at work, not the
        // suppression alone).
        std::fs::write(
            &file,
            "if (c(TRUE, FALSE)) print(1)\nif (c(TRUE, FALSE)) print(1)\n",
        )
        .unwrap();
        let result = run_check_once(std::slice::from_ref(&file), None, &ctx).unwrap();
        assert_eq!(result.diagnostics.len(), 1);

        // Threshold plus baseline, as an outcome pin: with a high
        // min-confidence the medium-confidence RY002 findings are below
        // threshold, so the run is quiet. Real checker output gives
        // every finding on one (path, code, message) key the same
        // code-derived confidence, so this quiet is identical under
        // threshold-first — the leg pins the outcome, not the order;
        // the order pins live in the hand-built `post_process` unit
        // tests.
        let ctx = CheckContext {
            min_confidence: ry_checker::Confidence::High,
            ..ctx
        };
        let result = run_check_once(&[file], None, &ctx).unwrap();
        assert_eq!(result.diagnostics.len(), 0);
    }

    #[test]
    fn multi_package_scan_keeps_library_bindings_isolated() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        for (root, package) in [(&first, "first"), (&second, "second")] {
            std::fs::create_dir_all(root.join("R")).unwrap();
            std::fs::write(
                root.join("DESCRIPTION"),
                format!("Package: {package}\nVersion: 0.0.0.9000\n"),
            )
            .unwrap();
        }
        std::fs::write(first.join("R/first.R"), "only_in_first <- 1L\n").unwrap();
        std::fs::write(second.join("R/second.R"), "value <- only_in_first\n").unwrap();

        let mut paths =
            ry_workspace::discover_r_files(temp.path(), None, &config::Config::default(), false)
                .files;
        paths.sort();
        let result = check_files(&paths, Some(temp.path()));
        assert!(result.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "RY010"
                && diagnostic.path.contains("second")
                && diagnostic.message.contains("only_in_first")
        }));
    }

    /// The watch metadata-dependency set must cover every ancestor of
    /// every discovered R file (the nested-package chains below the
    /// watched root), must deduplicate shared ancestors, and must stay
    /// bounded: a directory with no discovered file below it — here a
    /// sibling `empty_pkg` that only *could* become a package — never
    /// enters the set, because nothing discovery returns resolves
    /// through it. The expected paths exist on disk only partially, so
    /// the test also pins that absence does not drop a candidate:
    /// creating any of them mid-watch must register.
    ///
    /// The watched site sits under a CONSTRUCTED fixed-height ladder
    /// whose top carries an existing DESCRIPTION: the root chain still
    /// climbs past the watched root (the behavior under test) but stops
    /// at a boundary the test itself built, so the expected set stays
    /// exact no matter how deep the checkout or sandbox hosting the
    /// tempdir is — walking the REAL ancestors to the filesystem top
    /// would grow (and occasionally break) the expectations with the
    /// host's layout instead of the fixture's.
    #[test]
    fn package_meta_paths_cover_discovered_ancestors_and_stay_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let tower = temp.path().join("tower");
        let root = tower.join("a/b/site");
        for dir in ["pkg/R", "other/deep/src", "empty_pkg"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            tower.join("DESCRIPTION"),
            "Package: ladder\nVersion: 0.0.0.9000\n",
        )
        .unwrap();
        let use_r = root.join("pkg/R/use.R");
        let deep_r = root.join("other/deep/src/deep.R");
        std::fs::write(&use_r, "page <- tags\n").unwrap();
        std::fs::write(&deep_r, "deep <- 1L\n").unwrap();

        let meta = package_meta_paths(std::slice::from_ref(&root), &[use_r, deep_r], None);

        // Every ancestor of a discovered file up to the watched root is
        // a resolution input (a nearer DESCRIPTION created in any of
        // them changes the file's package grouping without a source
        // edit), and the root chain itself keeps running upward — into
        // the constructed ladder, stopping only at its boundary.
        let mut expected_dirs = vec![root.to_path_buf()];
        for dir in ["pkg/R", "pkg", "other/deep/src", "other/deep", "other"] {
            expected_dirs.push(root.join(dir));
        }
        expected_dirs.push(tower.join("a/b"));
        expected_dirs.push(tower.join("a"));
        expected_dirs.push(tower.to_path_buf());
        for dir in &expected_dirs {
            for name in ["DESCRIPTION", "NAMESPACE"] {
                assert!(
                    meta.contains(&dir.join(name)),
                    "missing {name} for {}",
                    dir.display()
                );
            }
        }
        // Boundedness: nothing below `empty_pkg` and no duplicates —
        // each unique directory contributes exactly its two candidates.
        assert!(
            !meta
                .iter()
                .any(|path| path.starts_with(root.join("empty_pkg"))),
            "a directory with no discovered R file below it must not be watched: {meta:?}"
        );
        let mut sorted = meta.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), meta.len(), "duplicate paths: {meta:?}");
        assert_eq!(meta.len(), 2 * expected_dirs.len(), "set: {meta:?}");
        // Order stability for whole-snapshot equality: the derivation
        // returns a sorted set regardless of the order `discovered`
        // arrives in (the poll loop's comparison is Vec equality).
        assert!(
            meta.windows(2).all(|pair| pair[0] < pair[1]),
            "meta paths must come out sorted: {meta:?}"
        );
    }

    /// An explicit-file root must keep the same ancestor coverage as
    /// watching its directory: a fresh one-shot resolves the file
    /// against its nearest DESCRIPTION ancestor, so the file's parent
    /// and every package boundary above it stay watchable even though
    /// the root itself is not a directory.
    #[test]
    fn package_meta_paths_cover_explicit_file_root_ancestors() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("pkg/R")).unwrap();
        let use_r = root.join("pkg/R/use.R");
        std::fs::write(&use_r, "page <- tags\n").unwrap();

        let meta = package_meta_paths(
            std::slice::from_ref(&use_r),
            std::slice::from_ref(&use_r),
            None,
        );

        for dir in [root.join("pkg/R"), root.join("pkg"), root.to_path_buf()] {
            for name in ["DESCRIPTION", "NAMESPACE"] {
                assert!(
                    meta.contains(&dir.join(name)),
                    "missing {name} for {}",
                    dir.display()
                );
            }
        }
        // One level above the watched root, still depth-independent:
        // with no absorbing boundary anywhere the chain must not stop
        // AT the root. (How far up it runs with no absorber — to the
        // filesystem top — is not pinned by count; the bounded test
        // covers the climb with a constructed ladder instead.)
        assert!(
            meta.contains(&root.parent().unwrap().join("DESCRIPTION")),
            "an absorber-less chain must climb past the watched root: {meta:?}"
        );
    }

    /// A root chain must stop at the first ancestor that absorbs it. An
    /// existing DESCRIPTION far above the watched root is a package
    /// boundary: a fresh one-shot's grouping walk
    /// (`enclosing_package_root`) stops at the first existing DESCRIPTION,
    /// so nothing above it can change how the watched files resolve, and
    /// the watch set must not keep candidates above it either.
    #[test]
    fn root_chain_stops_at_first_existing_description_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir_all(base.join("ladder/inner")).unwrap();
        std::fs::write(
            base.join("ladder/DESCRIPTION"),
            "Package: absorber\nVersion: 0.0.0.9000\n",
        )
        .unwrap();
        let root = base.join("ladder/inner");
        let use_r = root.join("use.R");
        std::fs::write(&use_r, "x <- 1L\n").unwrap();

        let meta = package_meta_paths(std::slice::from_ref(&root), &[use_r], None);

        // The root and the absorbing boundary are watched (inclusive).
        for dir in [&root, &base.join("ladder")] {
            for name in ["DESCRIPTION", "NAMESPACE"] {
                assert!(
                    meta.contains(&dir.join(name)),
                    "missing {name} for {}: {meta:?}",
                    dir.display()
                );
            }
        }
        // Nothing above the absorbing ancestor: the boundary's own
        // DESCRIPTION fixed the grouping for everything below it.
        for name in ["DESCRIPTION", "NAMESPACE"] {
            assert!(
                !meta.contains(&base.join(name)),
                "candidate above the absorbing DESCRIPTION must not be watched: {meta:?}"
            );
        }
    }

    /// The config root (the directory holding the active `ry.toml`)
    /// absorbs a root chain: it is the anchor config discovery already
    /// watches and the fallback resolution root, so the chain stops
    /// there instead of climbing to the filesystem top.
    #[test]
    fn root_chain_stops_at_the_config_anchor() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path();
        std::fs::create_dir_all(base.join("proj/R")).unwrap();
        std::fs::write(base.join("ry.toml"), "").unwrap();
        let use_r = base.join("proj/R/use.R");
        std::fs::write(&use_r, "x <- 1L\n").unwrap();

        let meta = package_meta_paths(&[base.join("proj")], &[use_r], Some(base));

        // proj, proj/R, and the anchor itself — nothing more.
        let mut expected = Vec::new();
        for dir in [base.join("proj/R"), base.join("proj"), base.to_path_buf()] {
            expected.push(dir.join("DESCRIPTION"));
            expected.push(dir.join("NAMESPACE"));
        }
        expected.sort();
        assert_eq!(meta, expected, "the config anchor must bound the chain");
    }

    /// Relative inputs must walk the same ancestor chains as absolute
    /// ones: `Path::new("pkg").parent()` is `Some("")`, whose
    /// `join("DESCRIPTION")` is the bare relative candidate — a second,
    /// logically identical watch entry next to `pkg/DESCRIPTION` that
    /// also terminates the walk at the working directory instead of
    /// rising past it. The walk resolves inputs against the process
    /// working directory, so every candidate is absolute and each file
    /// is watched exactly once.
    #[test]
    fn relative_roots_walk_absolute_ancestors() {
        let meta = package_meta_paths(
            &[PathBuf::from("pkg/R")],
            &[PathBuf::from("pkg/R/use.R")],
            None,
        );
        let cwd = std::env::current_dir().unwrap();
        assert!(
            meta.iter().all(|p| p.is_absolute()),
            "relative inputs must not leak relative candidates: {meta:?}"
        );
        assert!(
            meta.contains(&cwd.join("pkg/R/DESCRIPTION")),
            "the input's own chain must survive absolutization: {meta:?}"
        );
        assert!(
            meta.contains(&cwd.join("pkg/DESCRIPTION")),
            "the parent chain must survive absolutization: {meta:?}"
        );
        assert!(
            !meta.contains(&PathBuf::from("DESCRIPTION")),
            "the empty path component must not contribute a bare candidate: {meta:?}"
        );
    }

    #[test]
    fn collection_skips_rcheck_artifacts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir_all(root.join("example.Rcheck/R")).unwrap();
        let source = root.join("source.R");
        std::fs::write(&source, "source_missing\n").unwrap();
        std::fs::write(root.join("example.Rcheck/R/copied.R"), "copied_missing\n").unwrap();

        let paths =
            ry_workspace::discover_r_files(root, None, &config::Config::default(), false).files;

        assert_eq!(paths, vec![source.clone()]);

        let result = check_files(&paths, Some(root));
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY010")
        );
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.path == source.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn package_scan_models_testthat_helpers_dependencies_and_interactive_depends() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join("DESCRIPTION"),
            "Package: example\nDepends: survival\nSuggests: mirai\n",
        )
        .unwrap();
        for directory in ["R", "tests/testthat", "data-raw"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(
            root.join("R/package.R"),
            "internal <- function() 1L\ncount.example <- function(x, ...) x\n",
        )
        .unwrap();
        std::fs::write(
            root.join("tests/testthat/helpers-values.R"),
            "library(purrr)\nlibrary(dplyr)\nhelper_value <- 1L\n",
        )
        .unwrap();
        std::fs::write(
            root.join("tests/testthat/test-package.R"),
            "internal()\nhelper_value\nmap\ndaemons\ndata <- unknown_source()\ndata %>% count(column)\n",
        )
        .unwrap();
        std::fs::write(root.join("data-raw/build.R"), "Surv\n").unwrap();

        let mut paths =
            ry_workspace::discover_r_files(root, None, &config::Config::default(), false).files;
        paths.sort();
        let result = check_files(&paths, Some(root));
        let unresolved: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY010")
            .collect();
        let names: Vec<_> = unresolved.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(names.len(), 1, "unexpected unbound names: {unresolved:?}");
        assert!(names.iter().any(|m| m.contains("Surv")));
        assert!(
            names.iter().all(|m| !m.contains("daemons")),
            "Suggests must be attached in test contexts: {unresolved:?}"
        );
    }

    #[test]
    fn package_scan_models_tinytest_package_namespace_and_dependencies() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join("DESCRIPTION"),
            "Package: example\nDepends: survival\nSuggests: mirai\n",
        )
        .unwrap();
        for directory in ["R", "inst/tinytest"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(root.join("R/package.R"), "internal <- function() 1L\n").unwrap();
        std::fs::write(
            root.join("inst/tinytest/test-package.R"),
            "expect_equal(internal(), 1L)\nSurv\ndaemons\n",
        )
        .unwrap();

        let mut paths =
            ry_workspace::discover_r_files(root, None, &config::Config::default(), false).files;
        paths.sort();
        let result = check_files(&paths, Some(root));
        let unresolved: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY010")
            .collect();
        let names: Vec<_> = unresolved.iter().map(|d| d.message.as_str()).collect();
        assert!(names.is_empty(), "unexpected unbound names: {unresolved:?}");
        assert!(
            names.iter().all(|m| !m.contains("daemons")),
            "Suggests must be attached in test contexts: {unresolved:?}"
        );
    }

    #[test]
    fn majority_invalid_file_yields_only_ry097() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("ratfor.r");
        std::fs::write(&file, "if )\nfor )\nwhile )\nfunction )\n").unwrap();
        let result = check_files(&[file], Some(temp.path()));
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RY097");
        assert_eq!(result.diagnostics[0].severity, ry_checker::Severity::Info);
    }

    #[test]
    fn markdown_table_file_yields_only_ry097() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("table.R");
        std::fs::write(
            &file,
            "| Function | Description |\n|----------|-------------|\n| `foo` | Does a thing |\n| `bar` | Does another thing |\n| `baz` | Does one more thing |\n",
        )
        .unwrap();

        let result = check_files(&[file], Some(temp.path()));
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RY097");
    }

    #[test]
    fn ratfor_style_file_yields_only_ry097() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("inddup.r");
        std::fs::write(
            &file,
            "subroutine inddup(x,y,n,rw,frac,dup)\nimplicit double precision(a-h,o-z)\nlogical dup(n)\ndimension x(n), y(n), rw(4)\ndup(1) = .false.\ndo i = 2,n {\n  dup(i) = .false.\n  do j = 1,i-1 {\n    if(dx < xtol & dy < ytol) {\n      dup(i) = .true.\n    }\n  }\n}\ndo k = 1,n {\n  dup(k) = .false.\n}\ndo k = 1,n {\n  dup(k) = .false.\n}\ndo k = 1,n {\n  dup(k) = .false.\n}\ndo k = 1,n {\n  dup(k) = .false.\n}\nreturn\nend\n",
        )
        .unwrap();

        let result = check_files(&[file], Some(temp.path()));
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RY097");
    }

    #[test]
    fn latin1_source_comment_does_not_skip_checking() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("latin1.R");
        std::fs::write(&file, b"# Caf\xe9\nmissing_name\n").unwrap();

        let result = check_files(&[file], Some(temp.path()));

        assert_eq!(result.file_count, 1);
        assert_eq!(result.parse_errors, 0);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY010")
        );
        // R's parser tolerates invalid bytes inside comments, so the
        // file must not gain an encoding RY000 either.
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "RY000"),
            "{:?}",
            result.diagnostics
        );
    }

    #[test]
    fn latin1_bytes_in_a_string_are_flagged_as_an_encoding_ry000() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("latin1_string.R");
        std::fs::write(&file, b"label <- \"caf\xe9 au lait\"\n").unwrap();

        let result = check_files(&[file], Some(temp.path()));

        // Like recovered-tree files, an encoding-flagged file reports
        // only its RY000.
        let encoding: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY000")
            .collect();
        assert_eq!(encoding.len(), 1, "{:?}", result.diagnostics);
        assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
        assert!(
            encoding[0].message.contains("not valid UTF-8"),
            "{:?}",
            result.diagnostics
        );
    }

    /// A leading UTF-8 BOM is valid UTF-8, but R's parser rejects the
    /// file with "unexpected input" at 1:1: `ry check` must flag
    /// it like the non-UTF-8 case instead of checking clean.
    #[test]
    fn leading_bom_is_flagged_as_an_encoding_ry000() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("bom.R");
        std::fs::write(&file, b"\xef\xbb\xbfx <- 1\nmissing_name\n").unwrap();

        let result = check_files(&[file], Some(temp.path()));

        // Like recovered-tree and non-UTF-8 files, a BOM-flagged file
        // reports only its RY000: the unbound name below it is noise on
        // a file R refuses at 1:1.
        let encoding: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "RY000")
            .collect();
        assert_eq!(encoding.len(), 1, "{:?}", result.diagnostics);
        assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
        assert!(
            encoding[0].message.contains("byte order mark"),
            "{:?}",
            result.diagnostics
        );
    }

    /// The adjacent idiom that must stay quiet: the same U+FEFF character
    /// anywhere but the file's first bytes is an ordinary character R's
    /// parser accepts.
    #[test]
    fn bom_character_elsewhere_in_the_file_stays_clean() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("bom_midfile.R");
        std::fs::write(&file, "s <- \"\u{feff}\"\nx <- 1 # \u{feff} comment\n").unwrap();

        let result = check_files(&[file], Some(temp.path()));

        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "RY000"),
            "{:?}",
            result.diagnostics
        );
    }

    #[test]
    fn fifty_statement_r_file_with_three_syntax_errors_does_not_collapse() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("mostly-valid.R");
        let mut source: String = (1..=50).map(|i| format!("x{i} <- {i}\n")).collect();
        source.push_str("if )\nif )\nif )\n");
        std::fs::write(&file, source).unwrap();

        let result = check_files(&[file], Some(temp.path()));
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY000")
        );
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "RY097")
        );
    }

    #[test]
    fn four_statement_r_file_with_one_error_does_not_collapse_via_ratio_rule() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("small.R");
        std::fs::write(&file, "a <- 1\nb <- 2\nc <- 3\nd <- 4\nif )\n").unwrap();

        let result = check_files(&[file], Some(temp.path()));
        assert!(
            result
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "RY000")
        );
        assert!(
            result
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.code != "RY097")
        );
    }

    #[test]
    fn config_output_formats_match_checker_output_format_variants() {
        use ry_checker::format::OutputFormat;

        let canonical_name = |format: OutputFormat| match format {
            OutputFormat::Full => "full",
            OutputFormat::Concise => "concise",
            OutputFormat::Json => "json",
            OutputFormat::Github => "github",
            OutputFormat::Gitlab => "gitlab",
            OutputFormat::Junit => "junit",
        };
        let all_variants = [
            OutputFormat::Full,
            OutputFormat::Concise,
            OutputFormat::Json,
            OutputFormat::Github,
            OutputFormat::Gitlab,
            OutputFormat::Junit,
        ];
        for variant in all_variants {
            let name = canonical_name(variant);
            assert!(
                config::OUTPUT_FORMATS.contains(&name),
                "ry_config::OUTPUT_FORMATS is missing `{name}`"
            );
            assert_eq!(OutputFormat::parse(name), Some(variant));
        }
        for name in config::OUTPUT_FORMATS {
            assert!(
                OutputFormat::parse(name).is_some(),
                "ry_config::OUTPUT_FORMATS contains unknown format `{name}`"
            );
        }
        assert_eq!(config::OUTPUT_FORMATS.len(), all_variants.len());
    }
}
