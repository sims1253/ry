//! `ry.toml` project configuration.
//!
//! Discovered by walking up from the current directory (or the path
//! passed to `ry check`) until a `ry.toml` is found. Settings merge
//! with built-in defaults and CLI flags.
//!
//! Precedence (highest to lowest):
//! 1. CLI flags (`--error`, `--ignore`, etc.) override / extend the
//!    config file values.
//! 2. `ry.toml` config file.
//! 3. Built-in defaults.
//!
//! For list fields (`error`, `warn`, `ignore`, `typeshed`) CLI values are
//! APPENDED to the config file's lists rather than replacing them, matching
//! ty's `--error` / `--warn` / `--ignore` semantics. Scalar fields are
//! overridden only when the CLI explicitly sets them (detected via
//! clap's `ValueSource`), so a config `error-on-warning = true` still
//! takes effect when the user runs `ry check` with no flags. The `-v` and
//! `-q` counts add to the config's `verbose` and `quiet`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Default output format when neither the config file nor the CLI
/// specifies one.
pub const DEFAULT_OUTPUT_FORMAT: &str = "full";

/// Supported values for `output-format` in `ry.toml` and `--output-format`.
pub const OUTPUT_FORMATS: &[&str] = &["full", "concise", "json", "github", "gitlab", "junit"];

/// The on-disk filename ry looks for.
pub const CONFIG_FILENAME: &str = "ry.toml";

/// Default cap on decoded serialized R data (`.rda`/`.RData` inventories and
/// `load()` targets). Must sit above real package `R/sysdata.rda` sizes so
/// binding enumeration runs without per-project configuration (gt ships an
/// ~8 MB decoded sysdata); reading stops at the cap plus one overflow-detection
/// byte, and files past it degrade to a file-stem binding with a user-visible
/// note instead of unbounded decoding. Explicit `max-serialized-bytes` values,
/// including small ones, always win.
const DEFAULT_MAX_SERIALIZED_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SERIALIZED_BYTES: u64 = 256 * 1024 * 1024;

/// Defaults for bounded directory discovery.
const DEFAULT_INDEX_MAX_FILES: u64 = 20_000;
const DEFAULT_INDEX_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_INDEX_MAX_DEPTH: u64 = 64;

/// Bounded directory discovery limits. Applies to both CLI directory
/// discovery and LSP background indexing so the two modes discover
/// exactly the same file set.
///
/// Each key accepts a positive integer; zero is a configuration error
/// rather than an undocumented "unlimited" sentinel ([`Config::load_file`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(
    rename_all = "kebab-case",
    transform = crate::schema::add_snake_case_aliases
)]
pub struct IndexConfig {
    /// Maximum number of R source files discovered per root. Default: 20,000.
    #[serde(alias = "max-files")]
    #[schemars(range(min = 1))]
    pub max_files: u64,
    /// Maximum size in bytes of a single R file to include. Default: 2 MiB.
    #[serde(alias = "max-file-bytes")]
    #[schemars(range(min = 1))]
    pub max_file_bytes: u64,
    /// Maximum directory depth to descend from each root. Default: 64.
    #[serde(alias = "max-depth")]
    #[schemars(range(min = 1))]
    pub max_depth: u64,
}

impl Default for IndexConfig {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_INDEX_MAX_FILES,
            max_file_bytes: DEFAULT_INDEX_MAX_FILE_BYTES,
            max_depth: DEFAULT_INDEX_MAX_DEPTH,
        }
    }
}

/// Named environment profile supplying bindings to matching source paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentConfig {
    /// Name of this environment profile.
    pub name: String,
    /// Symbol names supplied to files matching `paths`.
    #[serde(default)]
    pub bindings: Vec<String>,
    /// Config-root-relative glob patterns selecting files in this environment.
    #[serde(default)]
    pub paths: Vec<String>,
    /// `paths` compiled against the config root. Only [`Config::load_file`]
    /// fills it, so a `Config` from `Default` or plain deserialization has
    /// an empty scope that matches nothing.
    #[serde(skip)]
    pub scope: ScopedPaths,
}

/// Static readers for existing annotation conventions. Each reader is
/// disabled unless a project explicitly adopts it for named source paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AnnotationsConfig {
    /// Settings for adopting audited `typehint` 0.1.0 comments.
    pub typehint: TypehintConfig,
}

/// The audited `typehint` 0.1.0 comment convention. Path patterns use the
/// same config-root-relative spelling as `exclude`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = crate::schema::require_complete_typehint_adoption)]
pub struct TypehintConfig {
    /// Adopt audited `typehint` comments for files matching `paths`. Default: false.
    pub adopt: bool,
    /// Audited `typehint` version (`"0.1.0"`). Required when `adopt = true`.
    pub version: Option<String>,
    /// Config-root-relative glob patterns selecting files where `typehint` comments are adopted. Required and non-empty when `adopt = true`.
    pub paths: Vec<String>,
    /// `paths` compiled against the config root. Only [`Config::load_file`]
    /// fills it, so a `Config` from `Default` or plain deserialization has
    /// an empty scope that matches nothing.
    #[serde(skip)]
    scope: ScopedPaths,
}

/// One ordered per-file rule policy. Later matching tables replace earlier
/// choices for codes they mention; unmatched rules retain the global policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(transform = crate::schema::require_rule_override_paths)]
pub struct RuleOverrideConfig {
    /// Config-root-relative glob patterns selecting files covered by this override table. Must be non-empty.
    #[schemars(length(min = 1))]
    pub paths: Vec<String>,
    /// Rules to treat as errors in matching files. Default: empty.
    pub error: Vec<String>,
    /// Rules to treat as warnings in matching files. Default: empty.
    pub warn: Vec<String>,
    /// Rules to suppress in matching files. Default: empty.
    pub ignore: Vec<String>,
    /// `paths` compiled against the config root. Only [`Config::load_file`]
    /// fills it, so a `Config` from `Default` or plain deserialization has
    /// an empty scope that matches nothing.
    #[serde(skip)]
    pub scope: ScopedPaths,
}

/// A strict, reusable config-root-relative glob scope. Both the config root
/// and source use physical filesystem identity: existing paths resolve their
/// symlinks, while an unsaved path retains its unresolved normal suffix after
/// the deepest existing ancestor. A `..` after a missing ancestor is
/// ambiguous and does not match on Unix. Windows non-verbatim paths use
/// native normalization, which removes parent components before lookup.
/// `\` separates components only on Windows; on Unix it is a filename byte.
/// The default scope matches nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopedPaths {
    root: Option<PathBuf>,
    patterns: Vec<glob::Pattern>,
}

impl ScopedPaths {
    /// Compile `patterns` against `root`. The error names the failing pattern.
    pub fn new<'a>(
        root: &Path,
        patterns: &'a [String],
    ) -> Result<Self, (&'a String, glob::PatternError)> {
        let patterns = patterns
            .iter()
            .map(|pattern| {
                let native = if cfg!(windows) {
                    pattern.replace('\\', "/")
                } else {
                    pattern.clone()
                };
                glob::Pattern::new(&native).map_err(|error| (pattern, error))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let root = scoped_path_identity(root);
        Ok(Self { root, patterns })
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn matches(&self, source: &Path) -> bool {
        let Some(root) = &self.root else {
            return false;
        };
        let Some(source) = scoped_path_identity(source) else {
            return false;
        };
        let Ok(relative) = source.strip_prefix(root) else {
            return false;
        };
        // A lossy replacement character can collide with a real Unicode
        // filename, so an unrepresentable native path cannot match a scope.
        let Some(relative) = relative.to_str() else {
            return false;
        };
        let relative = relative.replace(std::path::MAIN_SEPARATOR, "/");
        self.patterns.iter().any(|pattern| {
            pattern.matches_with(
                &relative,
                glob::MatchOptions {
                    require_literal_separator: true,
                    ..Default::default()
                },
            )
        })
    }
}

/// Whether a native path can safely identify a source named by `display`.
/// A replacement character in an otherwise valid Unicode filename may be
/// genuine, so inspect only those path components for another native entry
/// with the same lossy spelling. An unsaved file is allowed when no existing
/// entry could be confused with it.
pub fn unambiguous_native_display_path(native: &Path, display: &str) -> bool {
    if native.to_str() != Some(display) {
        return false;
    }
    let Ok(absolute) = std::path::absolute(native) else {
        return false;
    };
    for prefix in absolute.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let Some(name) = prefix.file_name() else {
            continue;
        };
        let Some(name_text) = name.to_str() else {
            return false;
        };
        if !name_text.contains('\u{fffd}') {
            continue;
        }
        let Some(parent) = prefix.parent() else {
            return false;
        };
        let entries = match std::fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return false,
        };
        let mut exact = false;
        let mut matching = 0;
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            let entry_name = entry.file_name();
            if entry_name.to_string_lossy() == name_text {
                matching += 1;
                exact |= entry_name == name;
                if matching > 1 {
                    return false;
                }
            }
        }
        if matching != 0 && !exact {
            return false;
        }
    }
    true
}

// APFS rejects non-UTF-8 filenames (EILSEQ), so the fixture cannot exist on macOS.
#[cfg(all(test, unix, not(target_os = "macos")))]
mod native_display_tests {
    use super::unambiguous_native_display_path;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn genuine_unicode_replacement_is_allowed_until_native_collision() {
        let root = tempfile::tempdir().unwrap();
        let unicode = root.path().join("bad\u{fffd}.R");
        std::fs::write(&unicode, "x <- 1L").unwrap();
        let display = unicode.to_str().unwrap();
        assert!(unambiguous_native_display_path(&unicode, display));

        let raw = root
            .path()
            .join(std::ffi::OsString::from_vec(b"bad\xff.R".to_vec()));
        std::fs::write(&raw, "x <- 2L").unwrap();
        assert!(!unambiguous_native_display_path(&unicode, display));
        assert!(!unambiguous_native_display_path(
            &raw,
            &raw.to_string_lossy()
        ));

        std::fs::remove_file(&unicode).unwrap();
        assert!(!unambiguous_native_display_path(&unicode, display));
    }
}

/// `std::fs::canonicalize` without Windows' verbatim `\\?\` prefix when
/// the plain path names the same file, so the prefix stays out of messages.
/// Path length does not matter: std adds the prefix back when it opens a
/// long path, and a deep source must keep prefix-matching its short root.
pub fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(path)?;
    Ok(plain_disk_path(&resolved).unwrap_or(resolved))
}

/// `\\?\C:\a\b` as `C:\a\b` when Win32 reads every name back unchanged.
/// Only Windows parses the prefix, so elsewhere this is `None`.
fn plain_disk_path(path: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    const DEVICES: [&str; 22] = [
        "AUX", "CON", "NUL", "PRN", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_)) => {}
        _ => return None,
    }
    // Win32 trims trailing dots and spaces, reads `:` as a stream separator,
    // and reads `con`, `nul.txt`, `com1 .R`, ... as devices.
    let plain = components.all(|component| match component {
        Component::RootDir => true,
        Component::Normal(name) => name.to_str().is_some_and(|name| {
            let stem = name
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end_matches(' ');
            !name.ends_with(['.', ' '])
                && !name.contains(|c: char| c < ' ' || r#"<>:"/\|?*"#.contains(c))
                && !DEVICES
                    .iter()
                    .any(|device| stem.eq_ignore_ascii_case(device))
        }),
        _ => false,
    });
    if !plain {
        return None;
    }
    path.to_str()?.strip_prefix(r"\\?\").map(PathBuf::from)
}

/// Resolve the longest existing prefix with filesystem semantics. This
/// preserves the meaning of `symlink/..` and of final symlink files while
/// still matching unsaved files and virtual descendants under an existing
/// folder. Parent components that remain after platform normalization cannot
/// be resolved after a missing prefix and are declined.
pub fn scoped_path_identity(path: &Path) -> Option<PathBuf> {
    let absolute = std::path::absolute(path).ok()?;
    let mut suffix = Vec::new();
    for ancestor in absolute.ancestors() {
        match canonical_path(ancestor) {
            Ok(mut resolved) => {
                for component in suffix.into_iter().rev() {
                    match component {
                        std::path::Component::Normal(name) => resolved.push(name),
                        std::path::Component::CurDir => {}
                        _ => return None,
                    }
                }
                return Some(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A dangling symlink exists but its physical target does not.
                // It is not an ordinary unsaved component to append.
                if ancestor
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.file_type().is_symlink())
                {
                    return None;
                }
            }
            Err(_) => return None,
        }
        suffix.push(ancestor.components().next_back()?);
    }
    None
}

/// The typehint release whose `check_types()` semantics ry has audited.
pub const AUDITED_TYPEHINT_VERSION: &str = "0.1.0";

impl TypehintConfig {
    fn adoption_is_complete(&self) -> bool {
        self.adopt
            && self.version.as_deref() == Some(AUDITED_TYPEHINT_VERSION)
            && !self.paths.is_empty()
    }

    /// The audited, explicitly adopted source scope. Configs that were not
    /// loaded from a file have no root and adopt nothing.
    pub fn adopted_scope(&self) -> Option<ScopedPaths> {
        self.adoption_is_complete().then(|| self.scope.clone())
    }
}

/// Explicit report-input activation. Reports are never inferred from a file
/// extension alone because executable chunk options need a stated policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ReportsConfig {
    /// Enable static analysis of ordinary fenced R chunks in R Markdown and Quarto files. Default: false.
    pub enabled: bool,
}

/// How far an installed package may drift from the release its embedded
/// stub was audited against before ry stops trusting the stub's types
/// (#811). A drifted stub keeps its names and formals; its return and
/// parameter types become unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TypeshedDrift {
    /// Degrade on a different major version. The default.
    #[default]
    Major,
    /// Degrade on a different major or minor version.
    Minor,
    /// Never degrade.
    Off,
}

/// Minimum provenance tier required to trust an embedded stub's type claims
/// (#994). Entries or individual claims below this threshold degrade using
/// the same `Typeshed::degraded` path as version drift (keeping names and
/// formals while making their return and/or parameter types unknown).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TypeshedTrust {
    /// Trust all embedded stubs regardless of provenance. The default.
    #[default]
    Off,
    /// Require at least `authored` provenance (explicit floor matching all stubs).
    Authored,
    /// Require at least `formals-audited` provenance.
    FormalsAudited,
    /// Require `audited` provenance (verified against pinned R examples).
    Audited,
}

impl TypeshedTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Authored => "authored",
            Self::FormalsAudited => "formals-audited",
            Self::Audited => "audited",
        }
    }
}

/// Analysis mode for non-package R scripts (files outside any `DESCRIPTION`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ScriptMode {
    /// Pool non-package scripts together so functions and top-level bindings
    /// are visible across the group regardless of `source()` order. Default.
    #[default]
    Pooled,
    /// Analyze each non-package script as an isolated entrypoint under a
    /// fresh-session assumption, following proven top-level literal `source()`
    /// calls in execution order.
    Entrypoint,
}

impl ScriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pooled => "pooled",
            Self::Entrypoint => "entrypoint",
        }
    }
}

/// Curated rule selection preset for `profile` in `ry.toml` and `--profile`.
///
/// Leaving `profile` unset keeps ry's built-in default (stable rules, plus
/// preview rules when `preview = true`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RuleProfile {
    /// Only stable error-severity rules (definite runtime and syntax errors).
    ErrorsOnly,
    /// All stable rules (ry's curated default balance).
    Recommended,
    /// All rules, including opt-in and preview lints.
    Strict,
}

impl RuleProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ErrorsOnly => "errors-only",
            Self::Recommended => "recommended",
            Self::Strict => "strict",
        }
    }
}

/// Parsed contents of a `ry.toml` project config file. Missing fields take
/// their value from [`Config::default`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
#[schemars(
    rename_all = "kebab-case",
    title = "ry configuration",
    description = "Configuration schema for ry.toml.",
    transform = crate::schema::add_snake_case_aliases
)]
pub struct Config {
    /// Treat warnings as errors. Default: false.
    #[serde(alias = "error-on-warning")]
    pub error_on_warning: bool,
    /// Always exit 0 regardless of diagnostics. Default: false.
    #[serde(alias = "exit-zero")]
    pub exit_zero: bool,
    /// Rules to treat as errors. Default: empty.
    pub error: Vec<String>,
    /// Rules to treat as warnings. Default: empty.
    pub warn: Vec<String>,
    /// Rules to suppress. Default: empty.
    pub ignore: Vec<String>,
    /// Ordered config-root-relative rule severity overrides.
    #[serde(alias = "rule-overrides")]
    pub rule_overrides: Vec<RuleOverrideConfig>,
    /// Curated rule selection preset (`errors-only`, `recommended`, or
    /// `strict`). Omitting the key retains ry's default-enabled set.
    pub profile: Option<RuleProfile>,
    /// Replace the default-enabled rule set. An empty list disables every rule;
    /// omitting the key retains the default-enabled set.
    pub select: Option<Vec<String>>,
    /// Add rules to the default or selected rule set.
    #[serde(alias = "extend-select")]
    pub extend_select: Vec<String>,
    /// Add preview rules to the default rule set. Default: false.
    pub preview: bool,
    /// Exclude patterns (gitignore-style). Default: empty.
    pub exclude: Vec<String>,
    /// Source globs to include despite `.Rbuildignore`, relative to `ry.toml`.
    #[serde(alias = "include-build-ignored")]
    pub include_build_ignored: Vec<String>,
    /// Check R fixture data nested under a package's `tests/` tree.
    /// Default: false.
    #[serde(alias = "check-test-fixtures")]
    pub check_test_fixtures: bool,
    /// Analysis mode for non-package scripts (`pooled` or `entrypoint`).
    /// Default: `pooled`.
    #[serde(alias = "script-mode")]
    pub script_mode: ScriptMode,
    /// Starting modeled working directory for resolving relative literal
    /// `source()` paths in `script-mode = "entrypoint"`. Relative entries are
    /// anchored at the directory containing this `ry.toml`. Defaults to the
    /// `ry.toml` directory (or workspace root when no config file is loaded).
    #[serde(alias = "script-working-dir")]
    pub script_working_dir: Option<PathBuf>,
    /// Diagnostic output format. Default: `"full"`.
    #[serde(alias = "output-format")]
    #[schemars(schema_with = "crate::schema::output_format_schema")]
    pub output_format: String,
    /// Verbosity count (cumulative with -v). Default: 0.
    pub verbose: u8,
    /// Quiet count (cumulative with -q). Default: 0.
    pub quiet: u8,
    /// Packages treated as loaded for NSE gating, as if the script
    /// began with `library(<pkg>)` for each entry. Lets users declare
    /// their dependencies in `ry.toml` so dplyr-style NSE verbs resolve
    /// without an inline `library(dplyr)` in every file. Default: empty.
    pub packages: Vec<String>,
    /// Names supplied dynamically by the host application or by an
    /// unresolvable `load()`. These become opaque project bindings without
    /// suppressing diagnostics for other names.
    pub globals: Vec<String>,
    /// Decoded-byte cap per serialized R data file (1..=268435456, i.e. up to 256 MiB). Default: 16777216 (16 MiB).
    #[serde(alias = "max-serialized-bytes")]
    #[schemars(range(min = 1, max = MAX_SERIALIZED_BYTES))]
    pub max_serialized_bytes: u64,
    /// Named environment profiles supplying bindings to matching source paths.
    pub environments: Vec<EnvironmentConfig>,
    /// Explicit adoption of source annotation conventions.
    pub annotations: AnnotationsConfig,
    /// Opt-in static analysis of ordinary R chunks in R Markdown and Quarto.
    pub reports: ReportsConfig,
    /// Runtime typeshed directories. Relative entries are anchored at the
    /// directory containing this configuration file.
    pub typeshed: Vec<PathBuf>,
    /// When an installed package's version makes its embedded stub's types
    /// untrusted. Default: `major`.
    #[serde(alias = "typeshed-drift")]
    pub typeshed_drift: TypeshedDrift,
    /// Minimum provenance tier required to trust embedded stub type claims
    /// (#994). Default: `off`.
    #[serde(alias = "typeshed-trust")]
    pub typeshed_trust: TypeshedTrust,
    /// Baseline file. Relative paths are anchored at the config directory.
    pub baseline: Option<PathBuf>,
    /// Bounded directory discovery limits.
    #[schemars(transform = crate::schema::index_default_kebab_case)]
    pub index: IndexConfig,
    /// Absolute directory containing the loaded `ry.toml`; `None` for
    /// built-in defaults. Relative config paths are anchored here.
    #[serde(skip)]
    pub root: Option<PathBuf>,
}

impl Default for Config {
    /// Built-in defaults, as if no config file were present.
    fn default() -> Self {
        Self {
            error_on_warning: false,
            exit_zero: false,
            error: Vec::new(),
            warn: Vec::new(),
            ignore: Vec::new(),
            rule_overrides: Vec::new(),
            profile: None,
            select: None,
            extend_select: Vec::new(),
            preview: false,
            exclude: Vec::new(),
            include_build_ignored: Vec::new(),
            check_test_fixtures: false,
            script_mode: ScriptMode::default(),
            script_working_dir: None,
            output_format: DEFAULT_OUTPUT_FORMAT.to_string(),
            verbose: 0,
            quiet: 0,
            packages: Vec::new(),
            globals: Vec::new(),
            max_serialized_bytes: DEFAULT_MAX_SERIALIZED_BYTES,
            environments: Vec::new(),
            annotations: AnnotationsConfig::default(),
            reports: ReportsConfig::default(),
            typeshed: Vec::new(),
            typeshed_drift: TypeshedDrift::default(),
            typeshed_trust: TypeshedTrust::default(),
            baseline: None,
            index: IndexConfig::default(),
            root: None,
        }
    }
}

impl Config {
    /// Try to load a `ry.toml` from the given directory.
    /// Read and parse a specific `ry.toml` file.
    pub fn load_file(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let mut cfg: Self = toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        let parent = path.parent().filter(|parent| !parent.is_empty());
        let root = std::path::absolute(parent.unwrap_or(Path::new("."))).map_err(|source| {
            ConfigError::Read {
                path: path.to_path_buf(),
                source,
            }
        })?;
        let scope = |key: String, patterns: &[String]| {
            ScopedPaths::new(&root, patterns).map_err(|(pattern, source)| {
                ConfigError::InvalidPattern {
                    path: path.to_path_buf(),
                    key,
                    pattern: pattern.clone(),
                    source,
                }
            })
        };
        for profile in &mut cfg.environments {
            profile.scope = scope(
                format!("environments `{}` paths", profile.name),
                &profile.paths,
            )?;
        }
        for (index, table) in cfg.rule_overrides.iter_mut().enumerate() {
            if table.paths.is_empty() {
                return Err(ConfigError::EmptyRuleOverridePaths {
                    path: path.to_path_buf(),
                    index: index + 1,
                });
            }
            table.scope = scope(format!("rule-overrides #{} paths", index + 1), &table.paths)?;
        }
        scope("include-build-ignored".into(), &cfg.include_build_ignored)?;
        cfg.annotations.typehint.scope = scope(
            "annotations.typehint paths".into(),
            &cfg.annotations.typehint.paths,
        )?;
        if cfg.annotations.typehint.adopt && !cfg.annotations.typehint.adoption_is_complete() {
            return Err(ConfigError::InvalidTypehintAdoption {
                path: path.to_path_buf(),
            });
        }
        for dir in &mut cfg.typeshed {
            if dir.is_relative() {
                *dir = root.join(&*dir);
            }
        }
        if let Some(baseline) = &mut cfg.baseline
            && baseline.is_relative()
        {
            *baseline = root.join(&*baseline);
        }
        if let Some(working_dir) = &mut cfg.script_working_dir
            && working_dir.is_relative()
        {
            *working_dir = root.join(&*working_dir);
        }
        cfg.validate_limits(path)?;
        cfg.root = Some(root);
        Ok(cfg)
    }

    /// Reject resource limits outside their documented ranges.
    fn validate_limits(&self, path: &Path) -> Result<(), ConfigError> {
        if !(1..=MAX_SERIALIZED_BYTES).contains(&self.max_serialized_bytes) {
            return Err(ConfigError::InvalidSerializedLimit {
                path: path.to_path_buf(),
            });
        }
        for (field, value) in [
            ("index.max-files", self.index.max_files),
            ("index.max-file-bytes", self.index.max_file_bytes),
            ("index.max-depth", self.index.max_depth),
        ] {
            if value == 0 {
                return Err(ConfigError::InvalidIndex {
                    path: path.to_path_buf(),
                    field,
                });
            }
        }
        Ok(())
    }

    /// Walk up from `start` looking for a `ry.toml`. Stops at the first
    /// ancestor directory that contains one; see [`config_candidates`]
    /// for the probe order.
    ///
    /// Returns `Ok(None)` if the filesystem root is reached without
    /// finding a `ry.toml`. Read and parse errors propagate as `Err`.
    pub fn discover(start: &Path) -> Result<Option<(PathBuf, Self)>, ConfigError> {
        for path in config_candidates(start) {
            if path.exists() {
                return Self::load_file(&path).map(|cfg| Some((path, cfg)));
            }
        }
        Ok(None)
    }
}

/// Every `ry.toml` path [`Config::discover`] probes from `start`, nearest
/// first. A file `start` begins at its parent. A relative `start` joins
/// the working directory without `canonicalize` or folding `..`, so the
/// walk does not resolve symlinks and steps over dotted components as
/// `Path::parent` yields them.
pub fn config_candidates(start: &Path) -> Vec<PathBuf> {
    let abs = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(start)
    };
    let first = if abs.is_file() {
        abs.parent().unwrap_or(Path::new("."))
    } else {
        abs.as_path()
    };
    first
        .ancestors()
        .map(|dir| dir.join(CONFIG_FILENAME))
        .collect()
}

/// CLI flag values merged into a loaded `ry.toml` by [`Config::merge_cli`].
#[derive(Debug, Default, Clone)]
pub struct CliOverrides {
    /// Rules to treat as errors (`--error`).
    pub error: Vec<String>,
    /// Rules to treat as warnings (`--warn`).
    pub warn: Vec<String>,
    /// Rules to disable (`--ignore`).
    pub ignore: Vec<String>,
    /// Extra typeshed directories (`--typeshed`).
    pub typeshed: Vec<PathBuf>,
    /// Baseline file (`--baseline`); wins over a config `baseline`.
    pub baseline: Option<PathBuf>,
    /// `--error-on-warning`, when the flag was passed explicitly.
    pub error_on_warning: Option<bool>,
    /// `--exit-zero`, when the flag was passed explicitly.
    pub exit_zero: Option<bool>,
    /// `--profile`, when the flag was passed explicitly.
    pub profile: Option<RuleProfile>,
    /// `--preview`, when the flag was passed explicitly.
    pub preview: Option<bool>,
    /// `--output-format`, when the flag was passed explicitly.
    pub output_format: Option<String>,
    /// `-v` count; added to the config's `verbose`.
    pub verbose: u8,
    /// `-q` count; added to the config's `quiet`.
    pub quiet: u8,
}

impl Config {
    /// Merge CLI overrides into this config, following the precedence in
    /// the module docs.
    pub fn merge_cli(mut self, cli: CliOverrides) -> Self {
        self.error.extend(cli.error);
        self.warn.extend(cli.warn);
        self.ignore.extend(cli.ignore);
        self.typeshed.extend(cli.typeshed);
        if let Some(baseline) = cli.baseline {
            self.baseline = Some(baseline);
        }
        if let Some(error_on_warning) = cli.error_on_warning {
            self.error_on_warning = error_on_warning;
        }
        if let Some(exit_zero) = cli.exit_zero {
            self.exit_zero = exit_zero;
        }
        if let Some(profile) = cli.profile {
            self.profile = Some(profile);
        }
        if let Some(preview) = cli.preview {
            self.preview = preview;
        }
        if let Some(output_format) = cli.output_format {
            self.output_format = output_format;
        }
        self.verbose = self.verbose.saturating_add(cli.verbose);
        self.quiet = self.quiet.saturating_add(cli.quiet);
        self
    }
}

/// Compiled `exclude` globs, matched against paths relative to the
/// config root with `/` separators on every platform.
#[derive(Debug, Clone, Default)]
pub struct Excludes {
    patterns: Vec<glob::Pattern>,
}

impl Excludes {
    /// Compile `cfg.exclude`. An invalid pattern is skipped with a warning
    /// rather than failing the run.
    pub fn from_config(cfg: &Config) -> Self {
        let mut patterns = Vec::with_capacity(cfg.exclude.len());
        for raw in &cfg.exclude {
            match glob::Pattern::new(raw) {
                Ok(p) => patterns.push(p),
                Err(e) => {
                    tracing::warn!(pattern = %raw, error = %e, "skipping invalid exclude pattern");
                }
            }
        }
        Self { patterns }
    }

    pub fn matches(&self, relative_path: &str) -> bool {
        self.patterns.iter().any(|p| p.matches(relative_path))
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

/// Errors that can occur while reading or parsing a `ry.toml`.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read from disk.
    #[error("config file {path} could not be read: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The file was read but its contents were not valid TOML or did
    /// not match the `Config` schema (including unknown fields, which
    /// are rejected to catch typos early).
    #[error("config file {path} could not be parsed: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    /// A bounded discovery limit was set to zero, which is a
    /// configuration error.
    #[error(
        "config file {path} has invalid value for {field}: bounded discovery limits must be positive integers, zero is not permitted"
    )]
    InvalidIndex { path: PathBuf, field: &'static str },
    #[error(
        "config file {path} has invalid max-serialized-bytes: expected 1..=268435456 (256 MiB)"
    )]
    InvalidSerializedLimit { path: PathBuf },
    #[error("config file {path} has invalid {key} pattern `{pattern}`: {source}")]
    InvalidPattern {
        path: PathBuf,
        key: String,
        pattern: String,
        source: glob::PatternError,
    },
    #[error(
        "config file {path} must set typehint version = '0.1.0' and nonempty paths when adopt = true"
    )]
    InvalidTypehintAdoption { path: PathBuf },
    #[error("config file {path} has rule-overrides table #{index} without paths")]
    EmptyRuleOverridePaths { path: PathBuf, index: usize },
}
