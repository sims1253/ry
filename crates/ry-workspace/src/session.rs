//! The analysis session `ry check` and the language server assemble before
//! they check anything: the effective `ry.toml`, user stubs, the baseline,
//! and the exclude patterns. Both frontends build it here, so a setting one
//! of them honors the other honors too.
//!
//! Severity filters are compiled by each frontend from [`AnalysisSession::config`]
//! because they live in `ry-checker`, which depends on this crate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ry_config::{Baseline, BaselineError, CliOverrides, Config, ConfigError, Excludes};

/// Package stubs from the configured typeshed directories, by package name.
pub type UserStubs = BTreeMap<String, ry_typeshed::Typeshed>;

/// Where the session's `ry.toml` comes from.
#[derive(Debug, Clone)]
pub enum ConfigSource {
    /// Built-in defaults; no file is read.
    Defaults,
    /// The nearest `ry.toml` at or above this path (see [`Config::discover`]).
    Discover(PathBuf),
    /// Exactly this file.
    File(PathBuf),
}

/// What a frontend asks [`AnalysisSession::load`] for.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    /// Which `ry.toml` to read.
    pub config: ConfigSource,
    /// Flags layered over the loaded config. A `baseline` here is explicit:
    /// it wins over the config's, and deleting its file is a failure, never
    /// a quiet removal.
    pub overrides: CliOverrides,
    /// Where excludes and baseline keys anchor when no `ry.toml` is in
    /// effect. `None` leaves that to the working directory.
    pub default_anchor: Option<PathBuf>,
    /// `false` skips the baseline, as when a run regenerates it.
    pub load_baseline: bool,
}

/// One input that failed to load. The session took the fallback documented
/// on [`AnalysisSession::load`]; the frontend decides how to report it.
#[derive(Debug)]
pub enum SessionProblem {
    /// The config failed to load; the session kept `previous`'s config, or
    /// the defaults on a fresh load.
    Config(ConfigError),
    /// A skipped stub or an unreadable typeshed directory.
    Stubs(String),
    /// Every configured typeshed directory failed, so the previous stubs
    /// were kept.
    StubsRetained,
    Baseline {
        error: BaselineError,
        /// The baseline came from [`SessionSpec::overrides`].
        explicit: bool,
    },
}

/// The config, stubs, baseline, and excludes one check runs under.
///
/// `Default` is the empty session: default config, no stubs, no baseline.
/// It is a placeholder for state built before the first
/// [`AnalysisSession::load`], not a substitute for it.
#[derive(Clone, Debug, Default)]
pub struct AnalysisSession {
    /// Directory of the `ry.toml` in effect; `None` for defaults.
    config_root: Option<PathBuf>,
    /// The config as read, before overrides, so a failed reload can
    /// re-apply new overrides to the last good file.
    base_config: Config,
    config: Config,
    stubs: Arc<UserStubs>,
    baseline: Option<Baseline>,
    /// Compiled on first use: compiling warns about invalid patterns, and
    /// the CLI leaves that to its discovery walk.
    excludes: std::sync::OnceLock<Excludes>,
    default_anchor: Option<PathBuf>,
}

/// A loaded session and the inputs that fell back while loading it. The
/// session is always usable; `problems` is empty when every input loaded.
#[derive(Debug)]
pub struct SessionLoad {
    pub session: AnalysisSession,
    pub problems: Vec<SessionProblem>,
}

impl AnalysisSession {
    /// Read the config, stubs, and baseline `spec` names. Loading never
    /// fails; each failed input is reported in `problems` and falls back:
    ///
    /// - A broken config keeps `previous`'s, else the defaults.
    /// - Stub warnings are reported. When every configured directory
    ///   fails, `previous`'s stubs are kept.
    /// - A configured baseline whose file is gone settles to none, as in a
    ///   fresh run. Any other baseline failure keeps `previous`'s entries
    ///   while the config root is unchanged, because the keys are relative
    ///   to it.
    pub fn load(spec: &SessionSpec, previous: Option<&Self>) -> SessionLoad {
        let mut problems = Vec::new();
        let (config_root, base_config) = match read_config(&spec.config) {
            Ok(found) => found,
            Err(error) => {
                problems.push(SessionProblem::Config(error));
                previous.map_or_else(Default::default, |old| {
                    (old.config_root.clone(), old.base_config.clone())
                })
            }
        };
        let config = base_config.clone().merge_cli(spec.overrides.clone());

        let loaded = crate::load_stub_dirs(&config.typeshed);
        problems.extend(loaded.warnings.into_iter().map(SessionProblem::Stubs));
        let stubs = match previous {
            Some(old) if loaded.all_failed => {
                problems.push(SessionProblem::StubsRetained);
                Arc::clone(&old.stubs)
            }
            _ => Arc::new(loaded.stubs),
        };

        let baseline = match config.baseline.as_deref().filter(|_| spec.load_baseline) {
            None => None,
            Some(path) => match ry_config::load_baseline(path) {
                Ok(baseline) => Some(baseline),
                Err(error) => {
                    let explicit = spec.overrides.baseline.is_some();
                    let removed = !explicit && baseline_removed(path);
                    problems.push(SessionProblem::Baseline { error, explicit });
                    previous
                        .filter(|old| !removed && old.config_root == config_root)
                        .and_then(|old| old.baseline.clone())
                }
            },
        };

        let session = AnalysisSession {
            excludes: std::sync::OnceLock::new(),
            config_root,
            base_config,
            config,
            stubs,
            baseline,
            default_anchor: spec.default_anchor.clone(),
        };
        SessionLoad { session, problems }
    }

    /// Directory of the `ry.toml` in effect; `None` for defaults.
    pub fn config_root(&self) -> Option<&Path> {
        self.config_root.as_deref()
    }

    /// The loaded config with the frontend's overrides applied.
    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn stubs(&self) -> &Arc<UserStubs> {
        &self.stubs
    }

    pub fn baseline(&self) -> Option<&Baseline> {
        self.baseline.as_ref()
    }

    /// Replace the baseline, for a frontend that reloads it on its own
    /// schedule.
    pub fn set_baseline(&mut self, baseline: Option<Baseline>) {
        self.baseline = baseline;
    }

    pub fn excludes(&self) -> &Excludes {
        self.excludes
            .get_or_init(|| Excludes::from_config(&self.config))
    }

    /// The directory config-relative excludes and baseline keys anchor at:
    /// the config's own directory, else the spec's default anchor.
    pub fn anchor(&self) -> Option<&Path> {
        self.config_root().or(self.default_anchor.as_deref())
    }

    /// Whether the config's `exclude` patterns match `path`.
    pub fn is_excluded(&self, path: &str) -> bool {
        let excludes = self.excludes();
        !excludes.is_empty() && excludes.matches(&ry_config::diagnostic_path(path, self.anchor()))
    }
}

/// Whether a baseline that failed to load is gone, not merely unreadable.
/// `load_baseline` wraps the I/O error in a message, so this probes the
/// path directly. An unreadable parent directory is not a removal.
pub fn baseline_removed(path: &Path) -> bool {
    matches!(path.try_exists(), Ok(false))
}

fn read_config(source: &ConfigSource) -> Result<(Option<PathBuf>, Config), ConfigError> {
    let root_of = |path: &Path| path.parent().map(PathBuf::from);
    match source {
        ConfigSource::Defaults => Ok((None, Config::default())),
        ConfigSource::Discover(start) => Ok(match Config::discover(start)? {
            Some((path, config)) => (root_of(&path), config),
            None => (None, Config::default()),
        }),
        ConfigSource::File(path) => Ok((root_of(path), Config::load_file(path)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(root: &Path) -> SessionSpec {
        SessionSpec {
            config: ConfigSource::Discover(root.to_path_buf()),
            overrides: CliOverrides::default(),
            default_anchor: None,
            load_baseline: true,
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    const BASELINE: &str =
        r#"{"version":1,"entries":[{"path":"a.R","code":"RY001","message":"m","count":1}]}"#;

    #[test]
    fn loads_config_baseline_and_excludes_anchored_at_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            &root.join("ry.toml"),
            "exclude = [\"vendor/*\"]\nbaseline = \"base.json\"\n",
        );
        write(&root.join("base.json"), BASELINE);
        let loaded = AnalysisSession::load(&spec(&root.join("sub")), None);
        assert!(loaded.problems.is_empty());
        let session = loaded.session;
        assert_eq!(session.config_root(), Some(root));
        assert_eq!(session.baseline().unwrap().entries.len(), 1);
        let vendored = root.join("vendor/x.R");
        assert!(session.is_excluded(vendored.to_str().unwrap()));
        assert!(!session.is_excluded(root.join("R/x.R").to_str().unwrap()));
    }

    #[test]
    fn a_deleted_configured_baseline_settles_to_none_but_an_explicit_one_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("ry.toml"), "baseline = \"base.json\"\n");
        write(&root.join("base.json"), BASELINE);
        write(&root.join("explicit.json"), BASELINE);
        let configured = spec(root);
        let explicit = SessionSpec {
            overrides: CliOverrides {
                baseline: Some(root.join("explicit.json")),
                ..Default::default()
            },
            ..spec(root)
        };
        let old_configured = AnalysisSession::load(&configured, None).session;
        let old_explicit = AnalysisSession::load(&explicit, None).session;
        std::fs::remove_file(root.join("base.json")).unwrap();
        std::fs::remove_file(root.join("explicit.json")).unwrap();

        let reloaded = AnalysisSession::load(&configured, Some(&old_configured));
        assert!(reloaded.session.baseline().is_none());
        let reloaded = AnalysisSession::load(&explicit, Some(&old_explicit));
        assert!(matches!(
            reloaded.problems[..],
            [SessionProblem::Baseline { explicit: true, .. }]
        ));
        assert!(reloaded.session.baseline().is_some());
    }

    #[test]
    fn a_broken_config_keeps_the_previous_one_under_new_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("ry.toml"), "ignore = [\"RY001\"]\n");
        let old = AnalysisSession::load(&spec(root), None).session;
        write(&root.join("ry.toml"), "ignore = [\n");
        let with_flag = SessionSpec {
            overrides: CliOverrides {
                warn: vec!["RY002".into()],
                ..Default::default()
            },
            ..spec(root)
        };
        let loaded = AnalysisSession::load(&with_flag, Some(&old));
        assert!(matches!(loaded.problems[..], [SessionProblem::Config(_)]));
        assert_eq!(loaded.session.config().ignore, ["RY001"]);
        assert_eq!(loaded.session.config().warn, ["RY002"]);
        assert_eq!(loaded.session.config_root(), Some(root));

        let fresh = AnalysisSession::load(&spec(root), None);
        assert_eq!(fresh.session.config(), &Config::default());
    }
}
