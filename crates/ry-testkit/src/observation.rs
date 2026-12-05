//! Compare `ry dump-facts` scope-exit types with a runtime observed profile (#843).
//!
//! The observed-profile schema is documented in `docs/facts.md`. Both inputs
//! deserialize into typed models. Enumerated values ry or a producer adds
//! later parse as `Other` and make the comparison `incomparable`, never a
//! conflict. Scopes join on (root-relative path, scope kind, byte offset of
//! the scope span), and only `param` and `local` bindings are compared.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Component, Path, Prefix, PrefixComponent};

use crate::observed::normalize_path;

/// The observed-profile schema version this comparator reads.
pub const OBSERVED_SCHEMA_VERSION: u32 = 1;
/// The comparison report schema version this comparator writes.
pub const REPORT_SCHEMA_VERSION: u32 = 1;
/// `dump-facts` schema versions whose scope and binding layout is understood.
const FACTS_SCHEMA_VERSIONS: [u32; 3] = [1, 2, 3];

// ---------------------------------------------------------------------------
// `ry dump-facts` input (the subset the comparison reads)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Facts {
    pub schema_version: u32,
    pub files: Vec<FactsFile>,
}

#[derive(Debug, Deserialize)]
pub struct FactsFile {
    pub path: String,
    pub source_hash: String,
    pub scopes: Vec<FactsScope>,
}

#[derive(Debug, Deserialize)]
pub struct FactsScope {
    pub kind: ScopeKind,
    pub name: Option<String>,
    pub span: Option<ByteSpan>,
    pub bindings: Vec<FactsBinding>,
}

/// A span reduced to its UTF-8 byte range; line/column fields are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteSpan {
    pub bytes: [u64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    Top,
    Function,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct FactsBinding {
    pub name: String,
    pub kind: BindingKind,
    #[serde(rename = "type")]
    pub ty: FactType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingKind {
    Param,
    Local,
    Unclassified,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct FactType {
    pub mode: Mode,
    pub length: Length,
    pub class: Class,
    pub members: Members,
}

/// ry's mode vocabulary, shared by both inputs. `opaque` and `union` only
/// appear in facts; `other` in a profile is a runtime type ry does not model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Logical,
    Integer,
    Double,
    Complex,
    Character,
    Raw,
    List,
    Null,
    Function,
    Environment,
    Language,
    Opaque,
    Union,
    /// A runtime type outside ry's vocabulary, such as S4 or an external pointer.
    Other,
    #[serde(other)]
    Unrecognized,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Length {
    Known {
        value: u64,
    },
    Unknown,
    Nonempty,
    AtLeast {
        value: u64,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
pub struct Class {
    pub kind: ClassKind,
    #[serde(default)]
    pub names: Vec<String>,
    #[serde(default)]
    pub may_be_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassKind {
    Known,
    Unknown,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Members {
    NotApplicable,
    Unknown,
    Known {
        types: Vec<FactType>,
    },
    #[serde(other)]
    Other,
}

// ---------------------------------------------------------------------------
// Observed profile input
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct Profile {
    pub schema_version: u32,
    pub producer: Producer,
    pub runtime_version: String,
    pub files: Vec<ProfileFile>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Producer {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Deserialize)]
pub struct ProfileFile {
    pub path: String,
    pub source_hash: String,
    pub scopes: Vec<ProfileScope>,
}

#[derive(Debug, Deserialize)]
pub struct ProfileScope {
    pub kind: ScopeKind,
    pub span: ByteSpan,
    pub calls: u64,
    pub bindings: Vec<ProfileBinding>,
}

#[derive(Debug, Deserialize)]
pub struct ProfileBinding {
    pub name: String,
    pub observed: Vec<Observation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub exit: Exit,
    pub mode: Mode,
    pub length: u64,
    /// `oldClass()`: explicit class attribute only, empty for none.
    pub class: Vec<String>,
    #[serde(default)]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub has_na: Option<bool>,
    #[serde(default)]
    pub active_binding: bool,
    #[serde(default)]
    pub unforced_promise: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Normal,
    Error,
    #[serde(other)]
    Other,
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// Ordered from worst to mildest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    /// A normal-exit observation of an ordinary binding contradicts the fact.
    Unsound,
    /// Only error exits contradict the fact; scope-exit facts do not model them.
    UnmodelledPath,
    /// Only observations the producer flagged as perturbed contradict the fact.
    Artefact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Agree,
    Conflict { conflict: ConflictKind },
    Opportunity,
    Incomparable,
    Unobserved,
}

#[derive(Debug, Serialize)]
pub struct BindingReport {
    pub path: String,
    pub scope_kind: ScopeKind,
    pub scope_name: Option<String>,
    /// Byte offset of the scope span; `null` when the facts scope has none.
    pub scope_start: Option<u64>,
    pub name: String,
    pub binding_kind: BindingKind,
    #[serde(flatten)]
    pub verdict: Verdict,
    /// Why the verdict is not `agree`, when there is one reason to give.
    pub reason: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub agree: usize,
    pub unsound: usize,
    pub unmodelled_path: usize,
    pub artefact: usize,
    pub opportunity: usize,
    pub incomparable: usize,
    pub unobserved: usize,
}

#[derive(Debug, Serialize)]
pub struct UnmatchedScope {
    pub path: String,
    pub kind: ScopeKind,
    pub start: u64,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema_version: u32,
    pub producer: Producer,
    pub runtime_version: String,
    pub summary: Summary,
    /// Profile files with no facts file at the same path.
    pub unmatched_files: Vec<String>,
    /// Profile scopes with no facts scope at the same key.
    pub unmatched_scopes: Vec<UnmatchedScope>,
    pub bindings: Vec<BindingReport>,
}

impl Report {
    pub fn has_unsound(&self) -> bool {
        self.summary.unsound > 0
    }

    /// A short human-readable summary listing every conflict.
    pub fn text_summary(&self) -> String {
        let s = &self.summary;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{} bindings: {} agree, {} conflict (unsound {}, unmodelled_path {}, artefact {}), \
             {} opportunity, {} incomparable, {} unobserved",
            self.bindings.len(),
            s.agree,
            s.unsound + s.unmodelled_path + s.artefact,
            s.unsound,
            s.unmodelled_path,
            s.artefact,
            s.opportunity,
            s.incomparable,
            s.unobserved,
        );
        let _ = writeln!(
            out,
            "unmatched profile entries: {} files, {} scopes",
            self.unmatched_files.len(),
            self.unmatched_scopes.len()
        );
        for binding in &self.bindings {
            if let Verdict::Conflict { conflict } = binding.verdict {
                let label = match conflict {
                    ConflictKind::Unsound => "unsound",
                    ConflictKind::UnmodelledPath => "unmodelled_path",
                    ConflictKind::Artefact => "artefact",
                };
                let _ = writeln!(
                    out,
                    "{label}: {}@{} {}: {}",
                    binding.path,
                    binding
                        .scope_start
                        .map_or_else(|| "?".to_string(), |start| start.to_string()),
                    binding.name,
                    binding.reason.as_deref().unwrap_or("")
                );
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------

type ScopeKey = (ScopeKind, u64);

/// Compare `facts` with `profile`. Relative paths on either side are taken as
/// relative to `root`; absolute paths below `root` are made relative to it.
pub fn compare(facts: &Facts, profile: Profile, root: &Path) -> Result<Report, String> {
    if !FACTS_SCHEMA_VERSIONS.contains(&facts.schema_version) {
        return Err(format!(
            "unsupported dump-facts schema_version {}",
            facts.schema_version
        ));
    }
    if profile.schema_version != OBSERVED_SCHEMA_VERSION {
        return Err(format!(
            "unsupported observed-profile schema_version {} (expected {OBSERVED_SCHEMA_VERSION})",
            profile.schema_version
        ));
    }

    let mut observed: BTreeMap<String, &ProfileFile> = BTreeMap::new();
    for file in &profile.files {
        let path = join_path(&file.path, root);
        if observed.insert(path.clone(), file).is_some() {
            return Err(format!("observed profile lists {path} twice"));
        }
        // A repeated record would hide the observations of all but one copy.
        let mut keys = BTreeSet::new();
        for scope in &file.scopes {
            let key = (scope.kind, scope.span.bytes[0]);
            if scope.kind != ScopeKind::Other && !keys.insert(key) {
                return Err(format!(
                    "observed profile lists {path} scope {:?}@{} twice",
                    key.0, key.1
                ));
            }
            // Unrecognized scopes never join, so their bindings are not judged.
            let mut names = BTreeSet::new();
            if scope.kind == ScopeKind::Other {
                continue;
            }
            if let Some(binding) = scope.bindings.iter().find(|b| !names.insert(&b.name)) {
                return Err(format!(
                    "observed profile lists binding {} in {path} scope @{} twice",
                    binding.name, key.1
                ));
            }
        }
    }

    let mut bindings = Vec::new();
    let mut matched_scopes: BTreeMap<String, Vec<ScopeKey>> = BTreeMap::new();
    for file in &facts.files {
        let path = join_path(&file.path, root);
        let profile_file = observed.get(&path).copied();
        let stale = profile_file.is_some_and(|p| p.source_hash != file.source_hash);
        let mut scopes: BTreeMap<ScopeKey, &ProfileScope> = BTreeMap::new();
        if let Some(profile_file) = profile_file.filter(|_| !stale) {
            for scope in profile_file
                .scopes
                .iter()
                .filter(|s| s.kind != ScopeKind::Other)
            {
                scopes.insert((scope.kind, scope.span.bytes[0]), scope);
            }
        }
        for scope in &file.scopes {
            // Scopes synthesized during analysis have no span and cannot join.
            let start = scope.span.map(|span| span.bytes[0]);
            let key = start.map(|start| (scope.kind, start));
            let profile_scope = key.and_then(|key| scopes.get(&key).copied());
            if let (Some(key), Some(_)) = (key, profile_scope) {
                matched_scopes.entry(path.clone()).or_default().push(key);
            }
            for binding in &scope.bindings {
                if !matches!(binding.kind, BindingKind::Param | BindingKind::Local) {
                    continue;
                }
                // `dump-facts` keeps a name's raw spelling; a profile uses the R
                // symbol. A backtick-quoted spelling joins only its decoded
                // symbol, and is ambiguous when the profile also has a symbol
                // with literal backticks.
                let find = |name: &str| {
                    profile_scope.and_then(|s| s.bindings.iter().find(|b| b.name == name))
                };
                let decoded = symbol_name(&binding.name);
                let literal = (decoded != binding.name)
                    .then(|| find(&binding.name))
                    .flatten();
                let (verdict, reason) = if stale {
                    (
                        Verdict::Incomparable,
                        Some("source_hash differs between facts and profile".to_string()),
                    )
                } else if scope.kind == ScopeKind::Other {
                    (
                        Verdict::Incomparable,
                        Some("unrecognized scope kind".to_string()),
                    )
                } else if start.is_none() {
                    (
                        Verdict::Incomparable,
                        Some("facts scope has no span".to_string()),
                    )
                } else if decoded.contains('\\') {
                    (
                        Verdict::Incomparable,
                        Some("escaped names are not decoded".to_string()),
                    )
                } else {
                    match (find(decoded), literal) {
                        (Some(_), Some(_)) => (
                            Verdict::Incomparable,
                            Some("name matches more than one observed binding".to_string()),
                        ),
                        (Some(observed), None) if !observed.observed.is_empty() => {
                            judge(&binding.ty, &observed.observed)
                        }
                        _ => (Verdict::Unobserved, None),
                    }
                };
                bindings.push(BindingReport {
                    path: path.clone(),
                    scope_kind: scope.kind,
                    scope_name: scope.name.clone(),
                    scope_start: start,
                    name: binding.name.clone(),
                    binding_kind: binding.kind,
                    verdict,
                    reason,
                });
            }
        }
    }

    let mut unmatched_files = Vec::new();
    let mut unmatched_scopes = Vec::new();
    let facts_paths: BTreeSet<String> = facts
        .files
        .iter()
        .map(|f| join_path(&f.path, root))
        .collect();
    for (path, file) in &observed {
        if !facts_paths.contains(path) {
            unmatched_files.push(path.clone());
            continue;
        }
        let matched = matched_scopes.get(path);
        for scope in &file.scopes {
            let key = (scope.kind, scope.span.bytes[0]);
            if !matched.is_some_and(|keys| keys.contains(&key)) {
                unmatched_scopes.push(UnmatchedScope {
                    path: path.clone(),
                    kind: scope.kind,
                    start: key.1,
                });
            }
        }
    }

    let mut summary = Summary::default();
    for binding in &bindings {
        *match binding.verdict {
            Verdict::Agree => &mut summary.agree,
            Verdict::Conflict {
                conflict: ConflictKind::Unsound,
            } => &mut summary.unsound,
            Verdict::Conflict {
                conflict: ConflictKind::UnmodelledPath,
            } => &mut summary.unmodelled_path,
            Verdict::Conflict {
                conflict: ConflictKind::Artefact,
            } => &mut summary.artefact,
            Verdict::Opportunity => &mut summary.opportunity,
            Verdict::Incomparable => &mut summary.incomparable,
            Verdict::Unobserved => &mut summary.unobserved,
        } += 1;
    }

    Ok(Report {
        schema_version: REPORT_SCHEMA_VERSION,
        producer: profile.producer,
        runtime_version: profile.runtime_version,
        summary,
        unmatched_files,
        unmatched_scopes,
        bindings,
    })
}

/// How one observation relates to a fact.
enum Fit {
    /// The observation is a member of the fact; `precise` is false when the
    /// fact left the mode or length open and the observation pinned it down.
    Member {
        precise: bool,
    },
    Misfit(String),
    Incomparable(String),
}

fn judge(ty: &FactType, observations: &[Observation]) -> (Verdict, Option<String>) {
    let mut any_member = false;
    let mut imprecise = false;
    let mut incomparable = None;
    // Worst conflict first: unsound < unmodelled_path < artefact.
    let mut conflict: Option<(ConflictKind, String)> = None;
    for observation in observations {
        if observation.exit == Exit::Other {
            incomparable.get_or_insert_with(|| "unrecognized exit kind".to_string());
            continue;
        }
        match fit(ty, observation) {
            Fit::Member { precise } => {
                any_member = true;
                imprecise |= !precise;
            }
            Fit::Incomparable(reason) => {
                incomparable.get_or_insert(reason);
            }
            Fit::Misfit(reason) => {
                let kind = if observation.active_binding || observation.unforced_promise {
                    ConflictKind::Artefact
                } else if observation.exit == Exit::Error {
                    ConflictKind::UnmodelledPath
                } else {
                    ConflictKind::Unsound
                };
                if conflict.as_ref().is_none_or(|(worst, _)| kind < *worst) {
                    conflict = Some((kind, reason));
                }
            }
        }
    }
    match conflict {
        Some((conflict, reason)) => (Verdict::Conflict { conflict }, Some(reason)),
        // An observation that could not be judged must not vanish into `agree`.
        None if !any_member || incomparable.is_some() => (Verdict::Incomparable, incomparable),
        None if imprecise => (
            Verdict::Opportunity,
            Some("observations are more precise than the fact".to_string()),
        ),
        None => (Verdict::Agree, None),
    }
}

fn fit(ty: &FactType, observation: &Observation) -> Fit {
    if observation.mode == Mode::Unrecognized {
        return Fit::Incomparable("unrecognized observed mode".to_string());
    }
    if matches!(observation.mode, Mode::Opaque | Mode::Union) {
        return Fit::Incomparable("observed mode must be concrete".to_string());
    }
    if let Some(reason) = unrecognized(ty) {
        return Fit::Incomparable(reason.to_string());
    }
    // Mode first, so a wrong mode is the reason given even when length differs too.
    if !matches!(ty.mode, Mode::Opaque | Mode::Union) && ty.mode != observation.mode {
        return Fit::Misfit(format!(
            "fact mode {} but observed {}",
            mode_name(ty.mode),
            describe(observation)
        ));
    }
    let length = match fit_length(&ty.length, observation.length) {
        Fit::Member { precise } => precise,
        other => return other,
    };
    let class = match fit_class(&ty.class, &observation.class) {
        Fit::Member { precise } => precise,
        other => return other,
    };
    let mode = match (ty.mode, &ty.members) {
        (Mode::Opaque, _) | (Mode::Union, Members::Unknown) => false,
        // The matching alternative carries its own length and class, so it
        // alone decides precision unless the union also contains an opaque
        // member (which leaves room to tighten even when a concrete member matches).
        (Mode::Union, Members::Known { types }) => {
            let mut best = None;
            for member in types {
                if let Fit::Member { precise } = fit(member, observation) {
                    best = Some(best.unwrap_or(false) | precise);
                }
            }
            let has_opaque = types.iter().any(contains_opaque);
            return match best {
                Some(precise) => Fit::Member {
                    precise: precise && !has_opaque,
                },
                None => Fit::Misfit(format!(
                    "observed {} fits no union member",
                    describe(observation)
                )),
            };
        }
        _ => true,
    };
    Fit::Member {
        precise: mode && length && class,
    }
}

fn contains_opaque(ty: &FactType) -> bool {
    match (ty.mode, &ty.members) {
        (Mode::Opaque, _) | (Mode::Union, Members::Unknown) => true,
        (Mode::Union, Members::Known { types }) => types.iter().any(contains_opaque),
        _ => false,
    }
}

/// An enumerated value this comparator does not know, anywhere in `ty`.
/// Checked before any field so that it is never reported as a conflict.
fn unrecognized(ty: &FactType) -> Option<&'static str> {
    // `other` is profile vocabulary; facts never claim it.
    if matches!(ty.mode, Mode::Unrecognized | Mode::Other) {
        return Some("unrecognized fact mode");
    }
    if matches!(ty.length, Length::Other) {
        return Some("unrecognized length kind");
    }
    if ty.class.kind == ClassKind::Other {
        return Some("unrecognized class kind");
    }
    match (&ty.members, ty.mode) {
        (Members::Other, _) => Some("unrecognized members kind"),
        (Members::Known { types }, Mode::Union) => types.iter().find_map(unrecognized),
        (Members::NotApplicable, Mode::Union) => Some("union without recognized members"),
        _ => None,
    }
}

/// The join key for a file: root-relative below `root`, normalized absolute outside it.
fn join_path(path: &str, root: &Path) -> String {
    let raw = Path::new(path);
    if !raw.is_absolute() {
        return normalize_path(raw, root);
    }
    let (prefix, has_root, parts) = normalize_components(raw);
    let (root_prefix, root_has_root, root_parts) = normalize_components(root);
    if prefix == root_prefix && has_root == root_has_root && parts.starts_with(&root_parts) {
        return parts[root_parts.len()..].join("/");
    }
    match (prefix.map(format_prefix), has_root) {
        (Some(prefix), true) => format!("{prefix}/{}", parts.join("/")),
        (Some(prefix), false) => format!("{prefix}{}", parts.join("/")),
        (None, true) => format!("/{}", parts.join("/")),
        (None, false) => parts.join("/"),
    }
}

fn format_prefix(prefix: PrefixComponent<'_>) -> String {
    match prefix.kind() {
        Prefix::Disk(drive) => format!("{}:", drive.to_ascii_uppercase() as char),
        Prefix::VerbatimDisk(drive) => format!("//?/{}:", drive.to_ascii_uppercase() as char),
        _ => prefix.as_os_str().to_string_lossy().replace('\\', "/"),
    }
}

fn normalize_components(path: &Path) -> (Option<PrefixComponent<'_>>, bool, Vec<String>) {
    let mut prefix = None;
    let mut has_root = false;
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => prefix = Some(p),
            Component::RootDir => has_root = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.last().is_some_and(|part| part != "..") {
                    parts.pop();
                } else if !has_root {
                    parts.push("..".to_string());
                }
            }
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
        }
    }
    (prefix, has_root, parts)
}

/// The R symbol a backtick-delimited spelling names.
fn symbol_name(name: &str) -> &str {
    name.strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .unwrap_or(name)
}

fn fit_length(length: &Length, observed: u64) -> Fit {
    let (ok, precise, claim) = match *length {
        Length::Known { value } => (observed == value, true, format!("length {value}")),
        Length::Nonempty => (observed >= 1, true, "nonempty length".to_string()),
        Length::AtLeast { value } => (observed >= value, true, format!("length >= {value}")),
        Length::Unknown => (true, false, String::new()),
        Length::Other => return Fit::Incomparable("unrecognized length kind".to_string()),
    };
    if ok {
        Fit::Member { precise }
    } else {
        Fit::Misfit(format!("fact {claim} but observed length {observed}"))
    }
}

/// A known non-empty class must match `oldClass()` (as a prefix when it may be
/// truncated). A known empty class is not proof of no class attribute
/// (docs/facts.md), so an observed class is an opportunity, not a conflict.
fn fit_class(class: &Class, observed: &[String]) -> Fit {
    match class.kind {
        ClassKind::Unknown => Fit::Member { precise: true },
        ClassKind::Other => Fit::Incomparable("unrecognized class kind".to_string()),
        ClassKind::Known if class.names.is_empty() => Fit::Member {
            precise: observed.is_empty(),
        },
        ClassKind::Known => {
            let ok = if class.may_be_truncated {
                observed.starts_with(&class.names)
            } else {
                observed == class.names
            };
            if ok {
                Fit::Member { precise: true }
            } else {
                Fit::Misfit(format!(
                    "fact class {:?} but observed class {observed:?}",
                    class.names
                ))
            }
        }
    }
}

fn mode_name(mode: Mode) -> String {
    serde_json::to_value(mode)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unrecognized".to_string())
}

fn describe(observation: &Observation) -> String {
    format!(
        "{}[{}] ({} exit)",
        mode_name(observation.mode),
        observation.length,
        match observation.exit {
            Exit::Normal => "normal",
            Exit::Error => "error",
            Exit::Other => "unrecognized",
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn ty(mode: &str, length: Value) -> Value {
        json!({
            "kind": "r_type",
            "mode": mode,
            "length": length,
            "class": {"kind": "known", "names": [], "capacity": 4, "may_be_truncated": false},
            "columns": {"kind": "unknown"},
            "members": {"kind": "not_applicable"},
            "function": {"kind": "not_applicable"}
        })
    }

    fn scalar(mode: &str) -> Value {
        ty(mode, json!({"kind": "known", "value": 1}))
    }

    fn obs(mode: &str, length: u64) -> Value {
        json!({"exit": "normal", "mode": mode, "length": length, "class": []})
    }

    fn verdict(fact: Value, observed: Vec<Value>) -> (Verdict, Option<String>) {
        let fact: FactType = serde_json::from_value(fact).unwrap();
        let observed: Vec<Observation> = serde_json::from_value(json!(observed)).unwrap();
        judge(&fact, &observed)
    }

    const UNSOUND: Verdict = Verdict::Conflict {
        conflict: ConflictKind::Unsound,
    };

    #[test]
    fn concrete_mode_and_length() {
        assert_eq!(
            verdict(scalar("integer"), vec![obs("integer", 1)]).0,
            Verdict::Agree
        );
        assert_eq!(
            verdict(scalar("integer"), vec![obs("double", 1)]).0,
            UNSOUND
        );
        assert_eq!(
            verdict(scalar("integer"), vec![obs("integer", 2)]).0,
            UNSOUND
        );
    }

    #[test]
    fn opaque_and_unknown_length_are_opportunities() {
        let opaque = ty("opaque", json!({"kind": "unknown"}));
        assert_eq!(
            verdict(opaque, vec![obs("double", 1)]).0,
            Verdict::Opportunity
        );
        let open = ty("double", json!({"kind": "unknown"}));
        assert_eq!(
            verdict(open, vec![obs("double", 3)]).0,
            Verdict::Opportunity
        );
    }

    #[test]
    fn nonempty_and_at_least_lengths() {
        let nonempty = || ty("double", json!({"kind": "nonempty"}));
        assert_eq!(
            verdict(nonempty(), vec![obs("double", 1), obs("double", 4)]).0,
            Verdict::Agree
        );
        assert_eq!(verdict(nonempty(), vec![obs("double", 0)]).0, UNSOUND);
        let at_least = || ty("double", json!({"kind": "at_least", "value": 2}));
        assert_eq!(
            verdict(at_least(), vec![obs("double", 2)]).0,
            Verdict::Agree
        );
        assert_eq!(verdict(at_least(), vec![obs("double", 1)]).0, UNSOUND);
    }

    #[test]
    fn union_agrees_on_membership() {
        let mut union = scalar("union");
        union["members"] =
            json!({"kind": "known", "types": [scalar("character"), scalar("integer")]});
        assert_eq!(
            verdict(union.clone(), vec![obs("integer", 1), obs("character", 1)]).0,
            Verdict::Agree
        );
        assert_eq!(verdict(union, vec![obs("double", 1)]).0, UNSOUND);
        let mut open = scalar("union");
        open["members"] = json!({"kind": "unknown"});
        assert_eq!(
            verdict(open, vec![obs("double", 1)]).0,
            Verdict::Opportunity
        );
    }

    #[test]
    fn unknown_enum_values_are_incomparable() {
        assert_eq!(
            verdict(scalar("bignum"), vec![obs("integer", 1)]).0,
            Verdict::Incomparable
        );
        assert_eq!(
            verdict(
                ty("integer", json!({"kind": "at_most", "value": 3})),
                vec![obs("integer", 1)]
            )
            .0,
            Verdict::Incomparable
        );
        // R's `typeof(NULL)` spelling is not in the vocabulary.
        assert_eq!(
            verdict(
                ty("null", json!({"kind": "known", "value": 0})),
                vec![obs("NULL", 0)]
            )
            .0,
            Verdict::Incomparable
        );
        assert_eq!(
            verdict(
                ty("null", json!({"kind": "known", "value": 0})),
                vec![obs("null", 0)]
            )
            .0,
            Verdict::Agree
        );
        let mut exit = obs("integer", 1);
        exit["exit"] = json!("timeout");
        assert_eq!(
            verdict(scalar("integer"), vec![exit]).0,
            Verdict::Incomparable
        );
    }

    #[test]
    fn unknown_mode_wins_over_a_length_mismatch() {
        assert_eq!(
            verdict(scalar("bignum"), vec![obs("integer", 2)]).0,
            Verdict::Incomparable
        );
        let mut union = scalar("union");
        union["members"] = json!({"kind": "known", "types": [scalar("bignum")]});
        assert_eq!(
            verdict(union, vec![obs("integer", 2)]).0,
            Verdict::Incomparable
        );
    }

    #[test]
    fn union_precision_comes_from_the_matching_member() {
        let mut factor = scalar("integer");
        factor["class"]["names"] = json!(["factor"]);
        let mut union = ty("union", json!({"kind": "unknown"}));
        union["members"] = json!({"kind": "known", "types": [
            factor,
            ty("null", json!({"kind": "known", "value": 0}))
        ]});
        let mut observed = obs("integer", 1);
        observed["class"] = json!(["factor"]);
        assert_eq!(
            verdict(union, vec![observed, obs("null", 0)]).0,
            Verdict::Agree
        );
    }

    #[test]
    fn union_with_concrete_and_opaque_member_is_opportunity() {
        let mut union = ty("union", json!({"kind": "unknown"}));
        union["members"] = json!({"kind": "known", "types": [
            scalar("integer"),
            ty("opaque", json!({"kind": "unknown"}))
        ]});
        assert_eq!(
            verdict(union, vec![obs("integer", 1)]).0,
            Verdict::Opportunity
        );

        let mut sized_opaque = ty("union", json!({"kind": "unknown"}));
        sized_opaque["members"] = json!({"kind": "known", "types": [
            scalar("integer"),
            ty("opaque", json!({"kind": "known", "value": 2}))
        ]});
        assert_eq!(
            verdict(sized_opaque, vec![obs("integer", 1)]).0,
            Verdict::Opportunity
        );
    }

    #[test]
    fn unrecognized_members_or_fact_side_other_mode_are_incomparable() {
        let mut odd = scalar("integer");
        odd["members"] = json!({"kind": "tuple"});
        assert_eq!(
            verdict(odd, vec![obs("integer", 2)]).0,
            Verdict::Incomparable
        );
        assert_eq!(
            verdict(scalar("other"), vec![obs("integer", 2)]).0,
            Verdict::Incomparable
        );
    }

    #[test]
    fn an_unjudgeable_observation_is_never_agree() {
        let mut timeout = obs("integer", 1);
        timeout["exit"] = json!("timeout");
        assert_eq!(
            verdict(scalar("integer"), vec![obs("integer", 1), timeout.clone()]).0,
            Verdict::Incomparable
        );
        // A real conflict still wins.
        assert_eq!(
            verdict(scalar("integer"), vec![obs("double", 1), timeout]).0,
            UNSOUND
        );
    }

    #[test]
    fn mode_is_the_reason_when_mode_and_length_differ() {
        let (_, reason) = verdict(scalar("integer"), vec![obs("double", 2)]);
        assert!(reason.unwrap().starts_with("fact mode integer"));
    }

    #[test]
    fn class_comparison() {
        let mut classed = scalar("integer");
        classed["class"]["names"] = json!(["factor"]);
        let mut factor = obs("integer", 1);
        factor["class"] = json!(["factor"]);
        assert_eq!(
            verdict(classed.clone(), vec![factor.clone()]).0,
            Verdict::Agree
        );
        assert_eq!(verdict(classed, vec![obs("integer", 1)]).0, UNSOUND);
        // A known empty class does not prove the absence of a class attribute.
        assert_eq!(
            verdict(scalar("integer"), vec![factor]).0,
            Verdict::Opportunity
        );
    }

    #[test]
    fn conflicts_are_classified_by_their_worst_observation() {
        let mut error = obs("integer", 1);
        error["exit"] = json!("error");
        let mut active = obs("integer", 1);
        active["active_binding"] = json!(true);
        let unmodelled = Verdict::Conflict {
            conflict: ConflictKind::UnmodelledPath,
        };
        let artefact = Verdict::Conflict {
            conflict: ConflictKind::Artefact,
        };
        let fact = || scalar("character");
        assert_eq!(verdict(fact(), vec![error.clone()]).0, unmodelled);
        assert_eq!(verdict(fact(), vec![active.clone()]).0, artefact);
        assert_eq!(
            verdict(fact(), vec![active.clone(), error.clone()]).0,
            unmodelled
        );
        assert_eq!(
            verdict(fact(), vec![active, error, obs("integer", 1)]).0,
            UNSOUND
        );
    }

    fn facts_with(path: &str, hash: &str) -> Facts {
        serde_json::from_value(json!({
            "schema_version": 1,
            "files": [{
                "path": path,
                "source_hash": hash,
                "scopes": [{
                    "kind": "function", "name": "f",
                    "span": {"bytes": [5, 20], "start": [1, 6], "end": [1, 21]},
                    "bindings": [
                        {"name": "x", "kind": "local", "type": scalar("integer")},
                        {"name": "f", "kind": "unclassified", "type": scalar("function")},
                        {"name": "y", "kind": "param", "type": scalar("integer")}
                    ]
                }]
            }]
        }))
        .unwrap()
    }

    fn profile_with(path: &str, hash: &str, start: u64) -> Profile {
        serde_json::from_value(json!({
            "schema_version": 1,
            "producer": {"name": "test", "version": "0"},
            "runtime_version": "R 4.5.0",
            "files": [
                {
                    "path": path,
                    "source_hash": hash,
                    "scopes": [{
                        "kind": "function", "span": {"bytes": [start, 20]}, "calls": 1,
                        "bindings": [
                            {"name": "x", "observed": [obs("integer", 1)]},
                            {"name": "f", "observed": [obs("double", 1)]}
                        ]
                    }]
                },
                {"path": "elsewhere.R", "source_hash": "sha256:0", "scopes": []}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn joins_on_root_relative_path_and_byte_offset() {
        let facts = facts_with("/project/R/a.R", "sha256:1");
        let report = compare(
            &facts,
            profile_with("R/a.R", "sha256:1", 5),
            Path::new("/project"),
        )
        .unwrap();
        let verdicts: Vec<_> = report
            .bindings
            .iter()
            .map(|b| (b.name.as_str(), b.verdict))
            .collect();
        // `f` is unclassified and is never compared.
        assert_eq!(
            verdicts,
            [("x", Verdict::Agree), ("y", Verdict::Unobserved)]
        );
        assert_eq!(report.unmatched_files, ["elsewhere.R"]);
        assert!(report.unmatched_scopes.is_empty());

        let shifted = compare(
            &facts,
            profile_with("R/a.R", "sha256:1", 4),
            Path::new("/project"),
        )
        .unwrap();
        assert_eq!(shifted.summary.unobserved, 2);
        assert_eq!(shifted.unmatched_scopes.len(), 1);
    }

    #[test]
    fn backtick_names_and_unknown_scope_kinds() {
        let mut facts = facts_with("a.R", "sha256:1");
        facts.files[0].scopes[0].bindings[0].name = "`x`".to_string();
        let report = compare(&facts, profile_with("a.R", "sha256:1", 5), Path::new("/")).unwrap();
        assert_eq!(report.bindings[0].verdict, Verdict::Agree);

        // `"`x`" <- 1L` binds a symbol with literal backticks next to `x`.
        let mut both = profile_with("a.R", "sha256:1", 5);
        both.files[0].scopes[0].bindings[1].name = "`x`".to_string();
        let report = compare(&facts, both, Path::new("/")).unwrap();
        assert_eq!(report.bindings[0].verdict, Verdict::Incomparable);
        // Only the literal-backtick symbol was observed: not this binding.
        let mut literal = profile_with("a.R", "sha256:1", 5);
        literal.files[0].scopes[0].bindings[0].name = "`x`".to_string();
        let report = compare(&facts, literal, Path::new("/")).unwrap();
        assert_eq!(report.bindings[0].verdict, Verdict::Unobserved);

        facts.files[0].scopes[0].kind = ScopeKind::Other;
        let mut profile = profile_with("a.R", "sha256:1", 5);
        profile.files[0].scopes[0].kind = ScopeKind::Other;
        let report = compare(&facts, profile, Path::new("/")).unwrap();
        assert_eq!(report.summary.incomparable, 2);
        assert_eq!(report.unmatched_scopes.len(), 1);
    }

    #[test]
    fn absolute_paths_outside_the_root_keep_their_identity() {
        let (root, outside, outside_unnorm, escaped, expected) = if cfg!(windows) {
            (
                Path::new("C:/project"),
                "C:/outside/a.R",
                "C:/outside/./sub/../a.R",
                "c:/project/../outside/a.R",
                "C:/outside/a.R",
            )
        } else {
            (
                Path::new("/project"),
                "/outside/a.R",
                "/outside/./sub/../a.R",
                "/project/../outside/a.R",
                "/outside/a.R",
            )
        };
        let report = compare(
            &facts_with(outside, "sha256:1"),
            profile_with("outside/a.R", "sha256:1", 5),
            root,
        )
        .unwrap();
        assert_eq!(report.summary.unobserved, 2);
        assert_eq!(report.unmatched_files.len(), 2);

        // Absolute paths outside root still normalize `.` and `..` so both sides join.
        let normalized = compare(
            &facts_with(outside_unnorm, "sha256:1"),
            profile_with(escaped, "sha256:1", 5),
            root,
        )
        .unwrap();
        assert_eq!(normalized.summary.agree, 1);
        assert_eq!(normalized.bindings[0].path, expected);
        assert_eq!(normalized.unmatched_files, ["elsewhere.R"]);
    }

    #[test]
    fn duplicate_profile_records_are_rejected() {
        let facts = facts_with("a.R", "sha256:1");
        let mut scopes = profile_with("a.R", "sha256:1", 5);
        let copy = serde_json::from_value(json!({
            "kind": "function", "span": {"bytes": [5, 20]}, "calls": 1, "bindings": []
        }))
        .unwrap();
        scopes.files[0].scopes.push(copy);
        assert!(compare(&facts, scopes, Path::new("/")).is_err());

        let mut names = profile_with("a.R", "sha256:1", 5);
        names.files[0].scopes[0].bindings[1].name = "x".to_string();
        assert!(compare(&facts, names, Path::new("/")).is_err());
    }

    #[test]
    fn spanless_scopes_and_escaped_names_are_incomparable() {
        let mut facts = facts_with("a.R", "sha256:1");
        facts.files[0].scopes[0].bindings[0].name = "`\\x78`".to_string();
        let report = compare(&facts, profile_with("a.R", "sha256:1", 5), Path::new("/")).unwrap();
        assert_eq!(report.bindings[0].verdict, Verdict::Incomparable);

        facts.files[0].scopes[0].span = None;
        let report = compare(&facts, profile_with("a.R", "sha256:1", 5), Path::new("/")).unwrap();
        assert_eq!(report.summary.incomparable, 2);
        assert_eq!(report.bindings[0].scope_start, None);
        assert_eq!(report.unmatched_scopes.len(), 1);
    }

    #[test]
    fn stale_source_hash_is_incomparable() {
        let report = compare(
            &facts_with("a.R", "sha256:1"),
            profile_with("a.R", "sha256:2", 5),
            Path::new("/project"),
        )
        .unwrap();
        assert_eq!(report.summary.incomparable, 2);
        assert_eq!(report.unmatched_scopes.len(), 1);
    }

    #[test]
    fn rejects_unknown_schema_versions() {
        let mut profile = profile_with("a.R", "sha256:1", 5);
        profile.schema_version = 2;
        assert!(compare(&facts_with("a.R", "sha256:1"), profile, Path::new("/")).is_err());
        let mut facts = facts_with("a.R", "sha256:1");
        facts.schema_version = 9;
        assert!(compare(&facts, profile_with("a.R", "sha256:1", 5), Path::new("/")).is_err());
    }

    #[test]
    fn report_serializes_verdict_and_conflict_kind() {
        let report = compare(
            &facts_with("a.R", "sha256:1"),
            profile_with("a.R", "sha256:1", 5),
            Path::new("/"),
        )
        .unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["bindings"][0]["verdict"], "agree");
        assert_eq!(json["summary"]["unobserved"], 1);
        assert!(report.text_summary().starts_with("2 bindings: 1 agree"));
        assert!(!report.has_unsound());
    }
}
