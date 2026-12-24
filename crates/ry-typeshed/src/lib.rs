//! Built-in database of base R function signatures, embedded at compile time.
//!
//! Signatures are intentionally underspecified: many use abstract slots
//! like "arg0" (type mirrors the first positional argument) or "unknown".
//! The checker resolves these slots when applying a signature.

use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer, StrDeserializer};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use thiserror::Error;

mod standard_packages;
pub use standard_packages::{STANDARD_PACKAGES, StandardSymbolFlags};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalMode {
    Normal,
    QuotedSymbol,
    QuotedExpression,
    CapturesPromise,
    DataMask,
    TidySelect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaEffect {
    Preserve,
    AddNamedArgs,
    GroupBy,
    Transmute,
    Rename,
    Relocate,
    Select,
    Aggregate,
    ExpressionValue,
    Join,
    Pivot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeEffect {
    UnknownBindings,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PredicateSpec {
    pub subject_param: String,
    pub target: JsonRType,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssertionProvenanceKind {
    StandaloneTypesCheck,
    CheckmateAssert,
    VctrsAssert,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProvenanceTier {
    /// Hand-written claim with no automated R audit (implicit default).
    #[default]
    Authored,
    /// Names and formals audited against an installed R package; type claims
    /// remain hand-authored.
    FormalsAudited,
    /// Claim verified against a pinned R-executed example in r-typeshed.
    Audited,
}

impl ProvenanceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Authored => "authored",
            Self::FormalsAudited => "formals-audited",
            Self::Audited => "audited",
        }
    }
}

/// Claim-specific provenance tiers on one stub entry (#994).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimProvenance {
    /// How this entry's return type claim was established.
    #[serde(rename = "return", default, skip_serializing_if = "Option::is_none")]
    pub return_type: Option<ProvenanceTier>,
    /// How this entry's parameter type claims were established.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<ProvenanceTier>,
}

/// Optional provenance metadata on a [`FunctionSig`]: either a single tier
/// covering every claim (`"audited"`) or claim-specific tiers
/// (`{"return": "audited", "params": "authored"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum FunctionProvenance {
    Tier(ProvenanceTier),
    Claims(ClaimProvenance),
}

impl<'de> Deserialize<'de> for FunctionProvenance {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct FunctionProvenanceVisitor;

        impl<'de> Visitor<'de> for FunctionProvenanceVisitor {
            type Value = FunctionProvenance;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a provenance tier string or claim provenance object")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                ProvenanceTier::deserialize(StrDeserializer::new(value))
                    .map(FunctionProvenance::Tier)
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                ClaimProvenance::deserialize(MapAccessDeserializer::new(map))
                    .map(FunctionProvenance::Claims)
            }
        }

        deserializer.deserialize_any(FunctionProvenanceVisitor)
    }
}

/// Per-tier entry counts for one stub (#994), reported by `ry explain typeshed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProvenanceCounts {
    pub audited: usize,
    pub formals_audited: usize,
    pub authored: usize,
}

impl ProvenanceCounts {
    pub fn record(&mut self, tier: ProvenanceTier) {
        match tier {
            ProvenanceTier::Audited => self.audited += 1,
            ProvenanceTier::FormalsAudited => self.formals_audited += 1,
            ProvenanceTier::Authored => self.authored += 1,
        }
    }

    pub fn below(&self, min_tier: ProvenanceTier) -> usize {
        match min_tier {
            ProvenanceTier::Authored => 0,
            ProvenanceTier::FormalsAudited => self.authored,
            ProvenanceTier::Audited => self.authored + self.formals_audited,
        }
    }
}

/// Return- and parameter-claim provenance counts for one stub (#994).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProvenanceSummary {
    pub return_claims: ProvenanceCounts,
    pub param_claims: ProvenanceCounts,
    /// Whether every entry in the stub has identical return and parameter
    /// provenance tiers (so matching return/param counts refer to the exact
    /// same entry set).
    pub all_entries_uniform: bool,
}

impl Default for ProvenanceSummary {
    fn default() -> Self {
        Self {
            return_claims: ProvenanceCounts::default(),
            param_claims: ProvenanceCounts::default(),
            all_entries_uniform: true,
        }
    }
}

impl ProvenanceSummary {
    pub(crate) fn record_entry(
        &mut self,
        return_tier: ProvenanceTier,
        params_tier: ProvenanceTier,
    ) {
        self.return_claims.record(return_tier);
        self.param_claims.record(params_tier);
        if return_tier != params_tier {
            self.all_entries_uniform = false;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssertionProvenance {
    pub kind: AssertionProvenanceKind,
    #[serde(default)]
    pub fingerprint_params: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssertionSpec {
    pub subject_param: String,
    pub target: JsonRType,
    #[serde(default)]
    pub allow_null_param: Option<String>,
    #[serde(default)]
    pub allow_na_param: Option<String>,
    /// Parameter that switches an assertion from throwing to collecting
    /// failures (e.g., checkmate's `add = AssertCollection`). When supplied
    /// and not literal `NULL`, the call may return without proving `target`.
    #[serde(default)]
    pub collect_param: Option<String>,
    /// Parameter constraining length/size (`len` in checkmate, `size` in vctrs).
    #[serde(default)]
    pub length_param: Option<String>,
    /// Parameter allowing missing elements (`any.missing` / `all.missing`).
    #[serde(default)]
    pub allow_missing_param: Option<String>,
    /// Prototype parameter supplying the expected type (`ptype` in `vctrs::vec_assert`).
    #[serde(default)]
    pub ptype_param: Option<String>,
    /// Choices parameter supplying allowed string values (`choices` in `checkmate::assert_choice`).
    #[serde(default)]
    pub choices_param: Option<String>,
    pub provenance: AssertionProvenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionalScopeEffect {
    pub effect: ScopeEffect,
    pub current_scope_when: CurrentScopeWhen,
    pub default_current_scope: DefaultCurrentScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentScopeWhen {
    pub param: String,
    pub equals: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultCurrentScope {
    TopLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReturnLengthSpec {
    /// A vector size supplied as a numeric value, rather than a vector length.
    ParamValue {
        param: String,
        default_length: usize,
    },
    /// An exact zero fact only: all nonzero outcomes remain unknown.
    ZeroIfAnyParamZero {
        params: Vec<String>,
    },
    /// Zero only when every listed argument is empty; otherwise unknown.
    ZeroIfAllParamsZero {
        params: Vec<String>,
    },
    /// Empty exactly when the argument is empty (`unique`).
    SameEmptiness {
        param: String,
    },
    RecycledValues(Box<RecycledValuesLengthSpec>),
}

/// Result-mode rule keyed on argument facts, extending the
/// `return_length` `param_value` precedent to the mode dimension.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReturnModeSpec {
    /// The function seeds its result from `test`'s storage and only
    /// overwrites selected positions (`base::ifelse`): the result mode is
    /// `logical` whenever `test` may be empty (nothing is overwritten) or
    /// is all-`NA` (no position is overwritten), and otherwise the mode
    /// join of `values`.
    TestTemplate { test: String, values: Vec<String> },
    /// The result mode follows the data arguments' mode (`sum`, `abs`,
    /// `max`): the data join on R's coercion ladder, and `modes` maps the
    /// joined mode to the result mode (or a set of possible modes, as
    /// `sum()` on integer data can overflow to double). A joined mode
    /// missing from `modes` leaves the result unknown (R errors or the
    /// mode depends on values). `empty` replaces an `integer` result when
    /// the data may supply no element, as `max(integer(0))` is double.
    /// `drop_controls` names optional control arguments (such as `na.rm`
    /// or `finite`) that are never data and, when not literal `FALSE`, may
    /// drop every element.
    InputMode {
        params: Vec<String>,
        modes: std::collections::BTreeMap<AtomicMode, InputModeOutcome>,
        #[serde(default)]
        empty: Option<AtomicMode>,
        #[serde(default)]
        drop_controls: Vec<String>,
    },
}

/// Target storage mode(s) for one joined input mode in
/// [`ReturnModeSpec::InputMode`]: either a single mode (`"integer"`) or a
/// non-empty set of possible modes (`["integer", "double"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum InputModeOutcome {
    Single(AtomicMode),
    Multiple(Vec<AtomicMode>),
}

impl<'de> Deserialize<'de> for InputModeOutcome {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct InputModeOutcomeVisitor;

        impl<'de> Visitor<'de> for InputModeOutcomeVisitor {
            type Value = InputModeOutcome;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an atomic mode string or array of atomic mode strings")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                AtomicMode::deserialize(StrDeserializer::new(value)).map(InputModeOutcome::Single)
            }

            fn visit_seq<A>(self, seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                Vec::<AtomicMode>::deserialize(SeqAccessDeserializer::new(seq))
                    .map(InputModeOutcome::Multiple)
            }
        }

        // Dispatch by JSON shape rather than `#[serde(untagged)]` so an
        // invalid atomic mode name surfaces `unknown variant` instead of an
        // opaque untagged-enum error.
        deserializer.deserialize_any(InputModeOutcomeVisitor)
    }
}

impl InputModeOutcome {
    pub fn modes(&self) -> &[AtomicMode] {
        match self {
            Self::Single(mode) => std::slice::from_ref(mode),
            Self::Multiple(modes) => modes,
        }
    }
}

/// An atomic vector mode, declared in the order of R's coercion ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AtomicMode {
    Logical,
    Integer,
    Double,
    Complex,
    Character,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecycledValuesLengthSpec {
    pub value_params: Vec<String>,
    #[serde(default)]
    pub control_params: Vec<String>,
    #[serde(default)]
    pub all_values_zero: Option<String>,
    #[serde(default)]
    pub any_value_zero: Option<String>,
    #[serde(default)]
    pub collapse: Option<CollapseLengthControl>,
    #[serde(default)]
    pub recycle0: Option<RecycleZeroLengthControl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CollapseLengthControl {
    pub param: String,
    pub when: String,
    pub length: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecycleZeroLengthControl {
    pub param: String,
    pub when: String,
    pub any_value_zero: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackArg {
    ElementOfArg0,
    ElementsOfArg0,
    ElementOfArg1,
    Unknown,
    AccumulatorAndElement,
    ElementsAfterCallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HigherOrderResultKind {
    ListOfCallbackReturn,
    VectorOf,
    SameAsArg0,
    CallbackReturn,
    FirstArg,
    Simplify,
    FunValueTemplate,
    CallbackIdentity,
}

/// Checker interpretation of the free-form `mode` strings in an R type.
///
/// The JSON representation stays a string for compatibility, but both the
/// validator and checker convert it through this enum so their vocabularies
/// cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonMode {
    Arg0,
    Arg2,
    Character,
    Complex,
    Double,
    Function,
    Integer,
    List,
    Logical,
    Null,
    Opaque,
    Raw,
    Union,
    YesOrNo,
}

impl JsonMode {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "arg0" => Self::Arg0,
            "arg2" => Self::Arg2,
            "character" => Self::Character,
            "complex" => Self::Complex,
            "double" => Self::Double,
            "function" => Self::Function,
            "integer" => Self::Integer,
            "list" => Self::List,
            "logical" => Self::Logical,
            "null" => Self::Null,
            "opaque" => Self::Opaque,
            "raw" => Self::Raw,
            "union" => Self::Union,
            "yes_or_no" => Self::YesOrNo,
            _ => return None,
        })
    }

    pub fn is_higher_order_result(self) -> bool {
        matches!(
            self,
            Self::Logical | Self::Integer | Self::Double | Self::Character | Self::Opaque
        )
    }
}

/// Checker interpretation of the free-form `length` strings in an R type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonLength {
    Known(usize),
    Arg0,
    Arg1,
    Arg2,
    LongestArg,
    /// Longest of the arguments' lengths, except that any zero-length
    /// argument yields a zero-length result (`file.path`, which returns a
    /// path for every element only when every argument has positive
    /// length, unlike `paste`).
    LongestArgOrZero,
    NArgs,
    Test,
    Unknown,
}

impl JsonLength {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "arg0" => Self::Arg0,
            "arg1" => Self::Arg1,
            "arg2" => Self::Arg2,
            "longest_arg" => Self::LongestArg,
            "longest_arg_or_zero" => Self::LongestArgOrZero,
            "n_args" => Self::NArgs,
            "test" => Self::Test,
            "unknown" => Self::Unknown,
            value => {
                if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                Self::Known(value.parse().ok()?)
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HigherOrderResult {
    pub kind: HigherOrderResultKind,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub length_arg: Option<usize>,
    #[serde(default)]
    pub source_arg: Option<usize>,
    #[serde(default)]
    pub template_position: Option<usize>,
    #[serde(default)]
    pub unknown_length: bool,
    #[serde(default)]
    pub include_callback_schema: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HigherOrderSpec {
    #[serde(default)]
    pub callback_return_mode: Option<String>,
    pub callback_param: String,
    pub callback_position: usize,
    pub callback_args: Vec<CallbackArg>,
    pub result: HigherOrderResult,
}

pub const SOURCE: &str = include_str!("../vendor/SOURCE");

mod drift;
pub use drift::{DegradedMark, DriftLevel, audited_version, drift_level};
// Stubs stay uncompressed in vendor/ and inflate lazily at runtime.
const BASE_JSON: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/base.json.deflate"));

/// One embedded non-base package: its name, its deflated vendored JSON,
/// a process-wide parse cache for the parsed [`Typeshed`], and its
/// build-time-computed conservative prefilter flags.
///
/// `OnceLock::new` is `const`, so the spec table below stays a plain
/// const-initialized static while each package parses lazily on first
/// request instead of all-at-once.
struct PackageSpec {
    name: &'static str,
    blob: &'static [u8],
    cache: OnceLock<Typeshed>,
    flags: StubFlags,
}

/// Substring-level facts about a package's stub, computed at build time in
/// `build.rs` so checker scans can skip packages whose JSON provably lacks
/// the relevant fields without inflating or parsing them.
#[derive(Clone, Copy)]
struct StubFlags {
    injects: bool,
    captures_promise: bool,
    s3_methods: bool,
    partial: bool,
    network_call: bool,
    format_template: bool,
    eval: bool,
    schema_semantics: bool,
    assertion: bool,
    attaches: bool,
    datasets: bool,
}

impl PackageSpec {
    const fn new(name: &'static str, blob: &'static [u8], flags: StubFlags) -> Self {
        Self {
            name,
            blob,
            cache: OnceLock::new(),
            flags,
        }
    }

    /// Parse this package on first use and cache it for the life of the
    /// process. The embedded JSON always parses; a failure here is a
    /// build-time data bug, not a runtime condition, so panicking during
    /// first access is acceptable. Concurrent first callers block in
    /// `get_or_init` until one parse wins and is shared by all.
    fn load(&self) -> &Typeshed {
        self.cache.get_or_init(|| {
            let json = inflate_embedded(self.blob, self.name);
            let mut stub = parse_typeshed(&json, Path::new(self.name))
                .expect("embedded package typeshed must parse");
            stub.freeze_immutable();
            stub
        })
    }
}

// build.rs sorts the table by package name, which fixes signature resolution
// order and enables binary search. Each cache has one static address.
include!(concat!(env!("OUT_DIR"), "/packages.rs"));

#[inline]
fn find_package_spec(name: &str) -> Option<&'static PackageSpec> {
    PACKAGE_SPECS
        .binary_search_by_key(&name, |spec| spec.name)
        .ok()
        .map(|index| &PACKAGE_SPECS[index])
}

pub fn known_packages() -> impl Iterator<Item = &'static str> {
    PACKAGE_SPECS.iter().map(|spec| spec.name)
}

pub fn packages_with_injects() -> &'static [&'static str] {
    PACKAGES_WITH_INJECTS
}

pub fn packages_with_captures_promise() -> &'static [&'static str] {
    PACKAGES_WITH_CAPTURES_PROMISE
}

pub fn packages_with_s3_methods() -> &'static [&'static str] {
    PACKAGES_WITH_S3_METHODS
}

pub fn packages_with_eval() -> &'static [&'static str] {
    PACKAGES_WITH_EVAL
}

pub fn packages_with_schema_semantics() -> &'static [&'static str] {
    PACKAGES_WITH_SCHEMA_SEMANTICS
}

pub fn packages_with_assertion() -> &'static [&'static str] {
    PACKAGES_WITH_ASSERTION
}

/// Embedded non-base packages whose stub declares a non-empty `eval` map for
/// `function`, in sorted package-name order. Computed at build time so S3
/// generic metadata inheritance never inflates unrelated stubs.
#[inline]
pub fn embedded_eval_packages_for(function: &str) -> &'static [&'static str] {
    EMBEDDED_EVAL_FUNCTIONS
        .binary_search_by_key(&function, |&(name, _)| name)
        .ok()
        .map_or(&[], |index| EMBEDDED_EVAL_FUNCTIONS[index].1)
}

/// Embedded packages (including `"base"`) whose stub declares at least one
/// `EvalMode::CapturesPromise` parameter for `function`, computed at build
/// time so callers never inflate unrelated stubs just to check whether a bare
/// call may capture promises.
#[inline]
pub fn embedded_captures_promise_packages_for(function: &str) -> &'static [&'static str] {
    EMBEDDED_CAPTURES_PROMISE_FUNCTIONS
        .binary_search_by_key(&function, |&(name, _)| name)
        .ok()
        .map_or(&[], |index| EMBEDDED_CAPTURES_PROMISE_FUNCTIONS[index].1)
}

#[derive(Debug, Error)]
pub enum TypeshedError {
    #[error("failed to read typeshed `{path}`: {source}", path = path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("typeshed parse error in `{path}`: {source}", path = path.display())]
    JsonAtPath {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported typeshed schema version `{schema_version}` in `{path}`", path = path.display())]
    UnsupportedSchema {
        path: PathBuf,
        schema_version: String,
    },
    #[error("duplicate S3 method `{generic}.{class}` in `{path}", path = path.display())]
    DuplicateMethod {
        path: PathBuf,
        generic: String,
        class: String,
    },
}

/// How a stub-declared S3 class vector constrains runtime `class(x)` (#818).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JsonClassOpenness {
    Exact,
    Prefix,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JsonRType {
    pub mode: String,
    pub length: String,
    /// Whether the value can be `NA`. `None` (field absent) means the stub
    /// does not declare it either way — which is not a non-NA guarantee.
    /// `Some(false)` is the explicit "never NA" claim (e.g. `length`,
    /// `nrow`); `Some(true)` marks NA-capable values (e.g. `Position`,
    /// whose `nomatch` default is `NA_integer_`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub na: Option<bool>,
    /// S3 class vector, e.g. `["data.frame"]` for `mtcars`. Default
    /// empty for backward compatibility with existing JSON.
    #[serde(default)]
    pub class: Vec<String>,
    /// Optional class-vector openness (`"exact"`, `"prefix"`, or `"contains"`, #818).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class_openness: Option<JsonClassOpenness>,
    /// Optional closed string-literal value set (`"enum": ["left", "right"]`, #818).
    #[serde(default, rename = "enum", skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
    /// Named column schema for record-like values (data frames and
    /// lists with a known shape). Empty for non-record values. The
    /// checker reads this from the dataset entry directly; the
    /// `Typeshed` struct itself does not need a parallel field.
    #[serde(default)]
    pub columns: std::collections::BTreeMap<String, JsonRType>,
    /// Documentation metadata retained from the source corpus.
    #[serde(default)]
    pub note: Option<String>,
    /// Concrete member modes when `mode` is `union`.
    #[serde(default)]
    pub members: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParamSpec {
    pub name: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_: Option<JsonRType>,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<bool>,
}

impl<'de> Deserialize<'de> for ParamSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ObjectParamSpec {
            name: String,
            #[serde(rename = "type")]
            type_: Option<JsonRType>,
            #[serde(default)]
            required: bool,
            #[serde(default)]
            default: Option<bool>,
        }

        struct ParamSpecVisitor;

        impl<'de> Visitor<'de> for ParamSpecVisitor {
            type Value = ParamSpec;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a parameter name string or parameter spec object")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ParamSpec {
                    name: value.to_owned(),
                    type_: None,
                    required: false,
                    default: None,
                })
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ParamSpec {
                    name: value,
                    type_: None,
                    required: false,
                    default: None,
                })
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let spec = ObjectParamSpec::deserialize(MapAccessDeserializer::new(map))?;
                Ok(ParamSpec {
                    name: spec.name,
                    type_: spec.type_,
                    required: spec.required,
                    default: spec.default,
                })
            }
        }

        // `deny_unknown_fields` on `ObjectParamSpec` is load-bearing for stale
        // metadata: the retired `demand_only` flag must fail with the unknown
        // field name rather than collapsing into an anonymous untagged-enum
        // error, while dispatching directly via `Visitor` avoids buffering into
        // `serde_json::Value`.
        deserializer.deserialize_any(ParamSpecVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum ReturnSlot {
    #[serde(rename = "arg0")]
    Arg0,
    #[serde(rename = "concat_of_args")]
    ConcatOfArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ReturnSpec {
    /// A validated return slot whose type depends on call arguments.
    Slot(ReturnSlot),
    /// A concrete type spec.
    Concrete(JsonRType),
}

impl<'de> Deserialize<'de> for ReturnSpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ReturnSpecVisitor;

        impl<'de> Visitor<'de> for ReturnSpecVisitor {
            type Value = ReturnSpec;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a return slot string or concrete type object")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                ReturnSlot::deserialize(StrDeserializer::new(value)).map(ReturnSpec::Slot)
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                JsonRType::deserialize(MapAccessDeserializer::new(map)).map(ReturnSpec::Concrete)
            }
        }

        deserializer.deserialize_any(ReturnSpecVisitor)
    }
}

/// Dynamic dots splice lists; quoting contexts also unquote expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InjectionMode {
    Splice,
    Full,
}

/// A reviewed call shape that starts evaluating its sole supplied argument.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForceSpec {
    SoleArgument { param: String, allow_named: bool },
}

/// Minimal declarative format-template kind for `{expr}` interpolation
/// checking (RY125, #1022). R-specific execution rules (control arguments,
/// 2nd-arg positional behavior, and sequential `{...}` rebinding) stay in Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatTemplateKind {
    /// First positional string (or `c(...)` bullet vector) and non-control
    /// named args are interpolated (`cli_abort`, `cli_warn`, `cli_alert`, ...).
    CliMessage,
    /// All positional string arguments are interpolated (`cli_text`).
    CliVariadicText,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionSig {
    pub params: Vec<ParamSpec>,
    /// Serialized as `return`: the JSON field name is a Rust keyword.
    #[serde(rename = "return")]
    pub return_: ReturnSpec,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub eval: std::collections::BTreeMap<String, EvalMode>,
    #[serde(default)]
    pub force: Option<ForceSpec>,
    /// Formals whose expressions support tidy-evaluation injection.
    #[serde(default)]
    pub injection: std::collections::BTreeMap<String, InjectionMode>,
    /// Whether calls to this function do not return to their caller.
    #[serde(default)]
    pub no_return: bool,
    /// Whether calls to this function unconditionally perform a network
    /// transfer (RY124, #1022). Connection constructors whose opening depends
    /// on `open` argument matching (`url`, `socketConnection`, `curl`) stay
    /// in Rust.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network_call: bool,
    /// Declarative format-template family for `{expr}` interpolation checks
    /// (RY125, #1022).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_template: Option<FormatTemplateKind>,
    /// Parameter supplying the data frame used by `data_mask` arguments.
    /// Absent means the traditional first-argument data mask.
    #[serde(default)]
    pub data_mask_source: Option<String>,
    #[serde(default)]
    pub schema_effect: Option<SchemaEffect>,
    #[serde(default)]
    pub scope_effect: Option<ScopeEffect>,
    #[serde(default)]
    pub conditional_scope_effect: Option<ConditionalScopeEffect>,
    #[serde(default)]
    pub predicate: Option<PredicateSpec>,
    #[serde(default)]
    pub assertion: Option<AssertionSpec>,
    #[serde(default)]
    pub return_length: Option<ReturnLengthSpec>,
    #[serde(default)]
    pub return_mode: Option<ReturnModeSpec>,
    #[serde(default)]
    pub higher_order: Option<HigherOrderSpec>,
    #[serde(default)]
    pub injects: Vec<InjectSpec>,
    /// Explicit formal-list completeness flag for RY090 checking (#1018).
    /// When `Some(false)`, abbreviated formals stay quiet for RY090 even if a
    /// parameter carries a declared type or default. When `None`, RY090 uses
    /// the legacy completeness heuristic.
    #[serde(default)]
    pub complete_params: Option<bool>,
    /// Zero-based literal argument used as a path relative to the current
    /// source file. Consumers may fold the call only when that argument is a
    /// string literal and the target exists.
    #[serde(default)]
    pub source_relative_path_arg: Option<usize>,
    /// Optional provenance describing how this entry's type claims were
    /// established (#994). Absent inherits the file-level provenance (or
    /// `authored`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<FunctionProvenance>,
    /// Set on the signatures of a stub degraded for version drift (#811) or
    /// trust threshold (#994): the checker skips the marked claims while
    /// modelling everything else about the call as before. Read through
    /// [`FunctionSig::is_degraded`], [`FunctionSig::is_return_degraded`], or
    /// [`FunctionSig::are_params_degraded`], which record the read.
    #[serde(skip)]
    pub degraded: DegradedMark,
}

impl FunctionSig {
    /// Whether this signature participates in checker schema-verb resolution:
    /// declares a `DataMask` or `TidySelect` argument evaluation mode, or a
    /// `Join`/`Pivot` `schema_effect`.
    #[inline]
    pub fn has_schema_semantics(&self) -> bool {
        self.eval
            .values()
            .any(|mode| matches!(mode, EvalMode::DataMask | EvalMode::TidySelect))
            || matches!(
                self.schema_effect,
                Some(SchemaEffect::Join | SchemaEffect::Pivot)
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InjectSpec {
    pub into: Vec<String>,
    #[serde(default)]
    pub strings_from: Vec<String>,
    #[serde(default)]
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Globals {
    #[serde(default)]
    pub ambient: Vec<String>,
    #[serde(default)]
    pub ambient_functions: Vec<String>,
    #[serde(default)]
    pub s3_generics: Vec<String>,
    #[serde(default)]
    pub s3_split_denylist: Vec<String>,
}

impl FunctionSig {
    /// Effective provenance tier for this entry's return type claims.
    pub fn return_provenance(&self, stub_default: ProvenanceTier) -> ProvenanceTier {
        match &self.provenance {
            Some(FunctionProvenance::Tier(tier)) => *tier,
            Some(FunctionProvenance::Claims(claims)) => claims.return_type.unwrap_or(stub_default),
            None => stub_default,
        }
    }

    /// Effective provenance tier for this entry's parameter type claims.
    pub fn params_provenance(&self, stub_default: ProvenanceTier) -> ProvenanceTier {
        match &self.provenance {
            Some(FunctionProvenance::Tier(tier)) => *tier,
            Some(FunctionProvenance::Claims(claims)) => claims.params.unwrap_or(stub_default),
            None => stub_default,
        }
    }

    /// Whether any claim on this signature is degraded (#811, #994). A `true`
    /// answer also sets the stub's shared use flag.
    pub fn is_degraded(&self) -> bool {
        self.degraded.consult()
    }

    /// Whether this signature's return type claims are degraded (#811, #994).
    pub fn is_return_degraded(&self) -> bool {
        self.degraded.consult_return()
    }

    /// Whether this signature's parameter type claims are degraded (#811, #994).
    pub fn are_params_degraded(&self) -> bool {
        self.degraded.consult_params()
    }

    pub fn param_names(&self) -> impl Iterator<Item = &str> {
        self.params.iter().map(|param| param.name.as_str())
    }
}

/// Per-package namespace inventory for one of R's seven standard packages
/// bundled inside `base.json` (#1066, coordinated with `r-typeshed#183`).
///
/// `::` resolves only `exports` and `lazydata`; `:::` resolves `exports` and
/// `internals` (not `lazydata`, which in R lives in `.__NAMESPACE__.$lazydata`
/// rather than `asNamespace(pkg)`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageNamespaceInventory {
    #[serde(default)]
    pub exports: BTreeSet<String>,
    #[serde(default)]
    pub lazydata: BTreeSet<String>,
    #[serde(default)]
    pub internals: BTreeSet<String>,
}

/// Lazily initialized, clone-sharing FxHash indexes over a [`Typeshed`]'s
/// `globals` lists (`ambient`, `ambient_functions`, `s3_generics`,
/// `s3_split_denylist`), schema-effect function names, and `standard_packages`
/// overrides.
#[derive(Debug)]
struct GlobalsIndex {
    ambient: standard_packages::FxHashSet<String>,
    ambient_functions: standard_packages::FxHashSet<String>,
    s3_generics: standard_packages::FxHashSet<String>,
    s3_split_denylist: standard_packages::FxHashSet<String>,
    schema_semantics_fns: standard_packages::FxHashSet<String>,
}

#[derive(Debug, Default)]
struct TypeshedIndexCache {
    /// Set only on process-cached embedded stubs behind `&'static` or shared
    /// static `Arc` handles that cannot be mutated. Clones reset this to
    /// `false` and clear cached indexes so callers can mutate public fields on
    /// owned or cloned `Typeshed` values without reading stale answers.
    frozen: bool,
    standard: OnceLock<Arc<standard_packages::FxHashMap<String, StandardSymbolFlags>>>,
    globals: OnceLock<Arc<GlobalsIndex>>,
}

impl Clone for TypeshedIndexCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Typeshed {
    /// File-format version. Absent in legacy stubs.
    #[serde(default)]
    pub schema_version: Option<String>,
    /// Package namespace supplied by standalone r-typeshed files.
    #[serde(default)]
    pub package: Option<String>,
    pub version: String,
    /// Whether this stub intentionally lists only a subset of the package's
    /// exports. Consumers treat partial stubs as open namespaces so
    /// unstubbed exports do not trigger unbound-variable diagnostics, while
    /// still applying the declared signatures and metadata.
    #[serde(default)]
    pub partial: bool,
    /// Optional default provenance tier for entries in this file (#994).
    /// Omitted means `authored`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceTier>,
    /// Whether this stub's combined `functions` (+ `aliases`) and `datasets`
    /// have been audited as a complete export + lazydata inventory (#1063),
    /// enabling missing-export diagnostics (`RY118`) for `box::use()`.
    #[serde(default)]
    pub exports_complete: bool,
    pub functions: std::collections::BTreeMap<String, FunctionSig>,
    /// Optional checker-wide name and S3 metadata. This normally comes
    /// from the base stub and is replaced with it by runtime overrides.
    #[serde(default)]
    pub globals: Globals,
    /// Built-in datasets (`mtcars`, `iris`, ...) typed as list-typed
    /// values. These resolve in the checker when an identifier is not
    /// bound by user code or function scope.
    #[serde(default)]
    pub datasets: std::collections::BTreeMap<String, JsonRType>,
    /// Built-in S3 methods keyed by `(generic, class)`. The checker
    /// consults this during S3 dispatch; a `default` entry is a valid
    /// fallback for any class without a more specific method.
    #[serde(default)]
    pub s3_methods: std::collections::BTreeMap<(String, String), FunctionSig>,
    /// Packages that attaching this one also attaches, as a meta-package
    /// such as tidyverse attaches its core packages.
    #[serde(default)]
    pub attaches: Vec<String>,
    /// Optional per-package export/lazydata/internal ownership across R's
    /// seven standard packages bundled in `base.json` (#1066). When absent on
    /// the base stub, [`Typeshed::standard_package_has_export`] and siblings
    /// fall back to the built-in R 4.6.1 ownership tables.
    #[serde(default)]
    pub standard_packages: BTreeMap<String, PackageNamespaceInventory>,
    /// Set on an embedded stub degraded for version drift (#811). Such a
    /// stub stands in for the embedded one in the user-stub map, but it is
    /// not a user stub: see [`has_user_stub`].
    #[serde(skip)]
    pub degraded: bool,
    #[serde(skip)]
    indexes: TypeshedIndexCache,
}

impl Typeshed {
    fn freeze_immutable(&mut self) {
        self.indexes.frozen = true;
    }

    fn uses_builtin_standard_tables(&self) -> bool {
        matches!(self.package.as_deref(), None | Some("base"))
    }

    fn globals_index(&self) -> &GlobalsIndex {
        self.indexes.globals.get_or_init(|| {
            let to_set = |items: &[String]| {
                let mut set = standard_packages::FxHashSet::with_capacity_and_hasher(
                    items.len(),
                    std::hash::BuildHasherDefault::default(),
                );
                for item in items {
                    set.insert(item.clone());
                }
                set
            };
            let mut schema_semantics_fns = standard_packages::FxHashSet::default();
            for (name, sig) in &self.functions {
                if sig.has_schema_semantics() {
                    schema_semantics_fns.insert(name.clone());
                }
            }
            Arc::new(GlobalsIndex {
                ambient: to_set(&self.globals.ambient),
                ambient_functions: to_set(&self.globals.ambient_functions),
                s3_generics: to_set(&self.globals.s3_generics),
                s3_split_denylist: to_set(&self.globals.s3_split_denylist),
                schema_semantics_fns,
            })
        })
    }

    /// O(1) membership check in `self.globals.ambient` for process-cached
    /// stubs, falling back to a direct read on mutable/cloned instances.
    #[inline]
    pub fn has_ambient(&self, name: &str) -> bool {
        if self.globals.ambient.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().ambient.contains(name)
        } else {
            self.globals.ambient.iter().any(|item| item == name)
        }
    }

    /// O(1) membership check in `self.globals.ambient_functions` for
    /// process-cached stubs, falling back to a direct read on mutable/cloned
    /// instances.
    #[inline]
    pub fn has_ambient_function(&self, name: &str) -> bool {
        if self.globals.ambient_functions.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().ambient_functions.contains(name)
        } else {
            self.globals
                .ambient_functions
                .iter()
                .any(|item| item == name)
        }
    }

    /// O(1) membership check in `self.globals.s3_generics` for process-cached
    /// stubs, falling back to a direct read on mutable/cloned instances.
    #[inline]
    pub fn has_s3_generic(&self, name: &str) -> bool {
        if self.globals.s3_generics.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().s3_generics.contains(name)
        } else {
            self.globals.s3_generics.iter().any(|item| item == name)
        }
    }

    /// O(1) membership check in `self.globals.s3_split_denylist` for
    /// process-cached stubs, falling back to a direct read on mutable/cloned
    /// instances.
    #[inline]
    pub fn has_s3_split_denylist(&self, name: &str) -> bool {
        if self.globals.s3_split_denylist.is_empty() {
            return false;
        }
        if self.indexes.frozen {
            self.globals_index().s3_split_denylist.contains(name)
        } else {
            self.globals
                .s3_split_denylist
                .iter()
                .any(|item| item == name)
        }
    }

    /// O(1) check whether `self.functions` defines `name` with
    /// [`FunctionSig::has_schema_semantics`] on process-cached stubs, falling
    /// back to a direct lookup on mutable/cloned instances.
    #[inline]
    pub fn has_schema_semantics_fn(&self, name: &str) -> bool {
        if self.indexes.frozen {
            self.globals_index().schema_semantics_fns.contains(name)
        } else {
            self.functions
                .get(name)
                .is_some_and(FunctionSig::has_schema_semantics)
        }
    }

    /// O(1) membership bitmask for `symbol` across all seven standard packages
    /// on process-cached stubs, falling back to live `standard_packages` reads
    /// on mutable/cloned instances.
    #[inline]
    pub fn standard_symbol_flags(&self, symbol: &str) -> StandardSymbolFlags {
        if self.standard_packages.is_empty() {
            if self.uses_builtin_standard_tables() {
                return standard_packages::builtin_symbol_flags(symbol);
            }
            return StandardSymbolFlags::EMPTY;
        }
        if !self.indexes.frozen {
            return standard_packages::symbol_flags_from_map(
                &self.standard_packages,
                self.uses_builtin_standard_tables(),
                symbol,
            );
        }
        let index = self.indexes.standard.get_or_init(|| {
            Arc::new(standard_packages::build_custom_index(
                &self.standard_packages,
                self.uses_builtin_standard_tables(),
            ))
        });
        index
            .get(symbol)
            .copied()
            .unwrap_or(StandardSymbolFlags::EMPTY)
    }

    /// Whether `package::symbol` is exported (or lazydata) by the standard
    /// package `package` in this base database.
    pub fn standard_package_has_export(&self, package: &str, symbol: &str) -> bool {
        if standard_packages::package_bit(package).is_some() {
            return self.standard_symbol_flags(symbol).has_export(package);
        }
        self.standard_packages
            .get(package)
            .is_some_and(|inv| inv.exports.contains(symbol) || inv.lazydata.contains(symbol))
    }

    /// Whether `package:::symbol` exists inside the standard package
    /// `package`'s namespace (exported or internal, excluding lazydata).
    pub fn standard_package_has_namespace_member(&self, package: &str, symbol: &str) -> bool {
        if standard_packages::package_bit(package).is_some() {
            return self
                .standard_symbol_flags(symbol)
                .has_namespace_member(package);
        }
        self.standard_packages
            .get(package)
            .is_some_and(|inv| inv.exports.contains(symbol) || inv.internals.contains(symbol))
    }

    /// Which of the seven standard packages exports (or provides as lazydata)
    /// `symbol`, if any.
    pub fn standard_package_export_owner(&self, symbol: &str) -> Option<&str> {
        self.standard_symbol_flags(symbol).export_owner()
    }

    /// All exported and lazydata symbols belonging to standard package
    /// `package`, for `box::use(stats[...])`-style inventories.
    pub fn standard_package_exports<'a>(&'a self, package: &str) -> Vec<&'a str> {
        if let Some(inv) = self.standard_packages.get(package) {
            return inv
                .exports
                .iter()
                .chain(inv.lazydata.iter())
                .map(String::as_str)
                .collect();
        }
        if self.uses_builtin_standard_tables() {
            return standard_packages::builtin_tables(package)
                .map(|tables| {
                    tables
                        .exports
                        .iter()
                        .chain(tables.lazydata.iter())
                        .copied()
                        .collect()
                })
                .unwrap_or_default();
        }
        Vec::new()
    }
}

/// One `s3_methods` entry: the `(generic, class)` key that becomes the
/// BTreeMap key, plus the shared signature shape.
///
/// `deny_unknown_fields` here is load-bearing. Under `flatten` serde
/// ignores that attribute on the flattened struct, so only this one
/// rejects an unknown field.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawS3Method {
    generic: String,
    class: String,
    #[serde(flatten)]
    signature: FunctionSig,
}

/// Inflate one build-time-deflated embedded stub (see `build.rs`).
///
/// The blobs are produced by this crate's own build script, so a
/// decompression failure is a build bug rather than a runtime
/// condition; panicking mirrors the existing contract that embedded
/// stubs always parse.
fn inflate_embedded(data: &[u8], name: &str) -> String {
    let mut json = Vec::new();
    flate2::read::DeflateDecoder::new(data)
        .read_to_end(&mut json)
        .unwrap_or_else(|error| panic!("embedded typeshed `{name}` must inflate: {error}"));
    String::from_utf8(json)
        .unwrap_or_else(|error| panic!("embedded typeshed `{name}` must be UTF-8: {error}"))
}

pub fn load_base() -> Result<Typeshed, TypeshedError> {
    let json = inflate_embedded(BASE_JSON, "<embedded base>");
    parse_typeshed(&json, Path::new("<embedded base>"))
}

/// Reject duplicate JSON keys before they can overwrite a signature.
struct RawFunctions(BTreeMap<String, FunctionSig>);

impl<'de> Deserialize<'de> for RawFunctions {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RawFunctionsVisitor;

        impl<'de> Visitor<'de> for RawFunctionsVisitor {
            type Value = RawFunctions;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object mapping function names to signatures")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = BTreeMap::new();
                while let Some((name, signature)) = map.next_entry::<String, FunctionSig>()? {
                    match entries.entry(name) {
                        Entry::Vacant(slot) => {
                            slot.insert(signature);
                        }
                        Entry::Occupied(slot) => {
                            return Err(serde::de::Error::custom(format!(
                                "duplicate function `{}`",
                                slot.key()
                            )));
                        }
                    }
                }
                Ok(RawFunctions(entries))
            }
        }

        deserializer.deserialize_map(RawFunctionsVisitor)
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    schema_version: Option<String>,
    #[serde(default)]
    package: Option<String>,
    version: String,
    #[serde(default)]
    partial: bool,
    #[serde(default)]
    provenance: Option<ProvenanceTier>,
    #[serde(default)]
    exports_complete: bool,
    functions: RawFunctions,
    #[serde(default)]
    globals: Globals,
    #[serde(default)]
    datasets: BTreeMap<String, JsonRType>,
    #[serde(default)]
    s3_methods: Vec<RawS3Method>,
    #[serde(default)]
    attaches: Vec<String>,
    #[serde(default)]
    standard_packages: BTreeMap<String, PackageNamespaceInventory>,
}

fn parse_typeshed(json: &str, path: &Path) -> Result<Typeshed, TypeshedError> {
    let raw: RawFile = serde_json::from_str(json).map_err(|source| TypeshedError::JsonAtPath {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(schema_version) = raw.schema_version.as_deref()
        && !matches!(schema_version, "1" | "2")
    {
        return Err(TypeshedError::UnsupportedSchema {
            path: path.to_path_buf(),
            schema_version: schema_version.to_string(),
        });
    }
    let mut s3_methods = BTreeMap::new();
    for m in raw.s3_methods {
        match s3_methods.entry((m.generic, m.class)) {
            Entry::Vacant(slot) => {
                slot.insert(m.signature);
            }
            Entry::Occupied(slot) => {
                let (generic, class) = slot.key();
                return Err(TypeshedError::DuplicateMethod {
                    path: path.to_path_buf(),
                    generic: generic.clone(),
                    class: class.clone(),
                });
            }
        }
    }
    Ok(Typeshed {
        schema_version: raw.schema_version,
        package: raw.package,
        version: raw.version,
        partial: raw.partial,
        provenance: raw.provenance,
        exports_complete: raw.exports_complete,
        functions: raw.functions.0,
        globals: raw.globals,
        datasets: raw.datasets,
        s3_methods,
        attaches: raw.attaches,
        standard_packages: raw.standard_packages,
        degraded: false,
        indexes: TypeshedIndexCache::default(),
    })
}

fn base_cache() -> &'static Arc<Typeshed> {
    static CACHE: OnceLock<Arc<Typeshed>> = OnceLock::new();
    // The embedded JSON always parses. A failure is a build-time data bug,
    // so panicking on first access is acceptable.
    CACHE.get_or_init(|| {
        let mut base = load_base()
            .unwrap_or_else(|error| panic!("embedded base typeshed must parse: {error}"));
        base.freeze_immutable();
        Arc::new(base)
    })
}

/// Load the base typeshed and cache it for the life of the process.
///
/// The base typeshed is compile-time-embedded and never changes, so
/// parsing it on every `Checker::new` (once per file in a `Project`, and
/// once per keystroke in the LSP) is wasted work.
///
/// Callers that mutate the typeshed should `.clone()` the returned
/// reference rather than mutating the cache.
pub fn load_base_cached() -> Result<&'static Typeshed, TypeshedError> {
    Ok(base_cache().as_ref())
}

/// Shared `Arc` handle to the process-cached embedded base typeshed.
pub fn load_base_arc() -> Result<Arc<Typeshed>, TypeshedError> {
    Ok(Arc::clone(base_cache()))
}

/// Whether `typeshed` points to the immutable process-cached embedded base
/// database (allowing zero-clone `'static` borrows of its entries). Because
/// this compares `Arc` identity directly, `Arc::make_mut` on a caller's copy
/// immediately returns `false`.
#[inline]
pub fn is_embedded_base_arc(typeshed: &Arc<Typeshed>) -> bool {
    Arc::ptr_eq(typeshed, base_cache())
}

/// Load a non-base package's typeshed. Returns `None` for an unknown
/// package name (the checker treats that as "no signatures available",
/// i.e. opaque). The known packages are those in `PACKAGE_SPECS`; each
/// maps one-to-one to a vendored JSON file.
///
/// Packages parse lazily and independently: requesting one package
/// parses only that package's JSON, never the others. Each result is
/// cached for the life of the process (the JSON documents are
/// compile-time-embedded and never change), so repeated lookups are
/// cheap.
pub fn load_package(name: &str) -> Option<&'static Typeshed> {
    find_package_spec(name)
        // The specs live in a `static`, so the parsed reference is
        // `'static` for the caller.
        .map(PackageSpec::load)
}

/// The stub for `package`. A user stub replaces the embedded one wholesale.
pub fn package_stub<'a>(
    user_stubs: &'a BTreeMap<String, Typeshed>,
    package: &str,
) -> Option<&'a Typeshed> {
    user_stubs.get(package).or_else(|| load_package(package))
}

/// Whether the user supplied the stub for `package`, which replaces both
/// the embedded stub and ry's built-in modelling of the package. A stub
/// degraded for version drift (#811) is the embedded one with fewer type
/// claims, so it keeps the built-in modelling.
pub fn has_user_stub(user_stubs: &BTreeMap<String, Typeshed>, package: &str) -> bool {
    user_stubs.get(package).is_some_and(|stub| !stub.degraded)
}

/// Whether a package name is known to ry's embedded typeshed. Used by
/// the checker to decide whether a `library(pkg)` contributes
/// signatures (unknown packages are still recorded as loaded for NSE
/// gating, e.g. `forcats`, but contribute no function signatures).
pub fn is_known_package(name: &str) -> bool {
    find_package_spec(name).is_some()
}

/// Prefilter flags for the embedded stub of `name`, or `None` for an
/// unknown package. Computed at build time with zero runtime inflation.
fn embedded_stub_flags(name: &str) -> Option<StubFlags> {
    find_package_spec(name).map(|spec| spec.flags)
}

/// Conservative prefilter: whether the embedded stub for `name` mentions
/// an `injects` field.
///
/// The `package_has_*` prefilters share this contract. `false` guarantees
/// that no signature in the package carries the field, so callers can skip
/// the package without parsing it (keeping [`load_package`] lazy). `true`
/// may be a false alarm, for example an empty list, which only costs one
/// unnecessary parse. Unknown packages return `false`. User-supplied stubs
/// are not consulted. Callers that resolve through their own stubs must
/// check those separately.
pub fn package_has_injects(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.injects)
}

/// Whether the embedded stub for `name` mentions the evaluation mode
/// `captures_promise`. Same contract as [`package_has_injects`].
pub fn package_has_captures_promise(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.captures_promise)
}

/// Whether the embedded stub for `name` mentions an `s3_methods` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_s3_methods(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.s3_methods)
}

/// Whether the embedded stub for `name` mentions a `network_call` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_network_call(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.network_call)
}

/// Whether the embedded stub for `name` mentions a `format_template` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_format_template(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.format_template)
}

/// Whether the embedded stub for `name` mentions an `eval` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_eval(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.eval)
}

/// Whether the embedded stub for `name` may declare schema semantics
/// (`schema_effect`, `data_mask`, or `tidy_select`). Same contract as
/// [`package_has_injects`].
pub fn package_has_schema_semantics(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.schema_semantics)
}

/// Whether the embedded stub for `name` mentions an `assertion` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_assertion(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.assertion)
}

/// Whether the embedded stub for `name` mentions an `attaches` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_attaches(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.attaches)
}

/// Whether the embedded stub for `name` mentions a `datasets` field.
/// Same contract as [`package_has_injects`].
pub fn package_has_datasets(name: &str) -> bool {
    embedded_stub_flags(name).is_some_and(|flags| flags.datasets)
}

/// Whether the embedded base database declares any `network_call` tag.
pub fn base_has_network_call() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        load_base_cached()
            .map(|base| base.functions.values().any(|sig| sig.network_call))
            .unwrap_or(false)
    })
}

/// Whether the embedded base database declares any `format_template` tag.
pub fn base_has_format_template() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        load_base_cached()
            .map(|base| {
                base.functions
                    .values()
                    .any(|sig| sig.format_template.is_some())
            })
            .unwrap_or(false)
    })
}

/// Whether `package`'s active stub (user override or embedded) is marked
/// `partial: true`. Uses the prefilter flag to avoid parsing complete
/// embedded stubs.
pub fn package_is_partial(user_stubs: &BTreeMap<String, Typeshed>, package: &str) -> bool {
    match user_stubs.get(package) {
        Some(typeshed) => typeshed.partial,
        None => embedded_stub_flags(package)
            .is_some_and(|flags| flags.partial && load_package(package).is_some_and(|t| t.partial)),
    }
}

/// Whether `package` has a stub that claims a complete export inventory
/// (i.e. a stub exists and is not marked `partial: true`).
pub fn package_has_complete_exports(
    user_stubs: &BTreeMap<String, Typeshed>,
    package: &str,
) -> bool {
    match user_stubs.get(package) {
        Some(typeshed) => !typeshed.partial,
        None => embedded_stub_flags(package).is_some_and(|flags| {
            !flags.partial || load_package(package).is_some_and(|t| !t.partial)
        }),
    }
}

/// Load stub files from a user-supplied directory. Both flat
/// (`<dir>/<pkg>.json`) and nested (`<dir>/<folder>/<pkg>.json`) layouts are
/// accepted. The `package` header names the package; legacy files fall back
/// to their file stem. A user package replaces an embedded package wholesale.
pub fn load_stub_dir(dir: &Path) -> Result<BTreeMap<String, Typeshed>, TypeshedError> {
    let (stubs, errors) = load_stub_dir_with_warnings(dir)?;
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
    }
    Ok(stubs)
}

/// Tolerant variant used by long-running and batch frontends. Valid files are
/// retained while each malformed file is returned for warning emission.
pub fn load_stub_dir_with_warnings(
    dir: &Path,
) -> Result<(BTreeMap<String, Typeshed>, Vec<TypeshedError>), TypeshedError> {
    let paths = discover_stub_files(dir)?;

    let mut stubs = BTreeMap::new();
    let mut errors = Vec::new();
    for path in paths {
        match load_stub_file(&path) {
            Ok(typeshed) => {
                let package = typeshed.package.clone().or_else(|| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .map(str::to_owned)
                });
                if let Some(package) = package {
                    stubs.insert(package, typeshed);
                }
            }
            Err(error) => errors.push(error),
        }
    }
    Ok((stubs, errors))
}

/// Discover the files accepted by [`load_stub_dir`], in both flat and
/// nested layouts.
fn discover_stub_files(dir: &Path) -> Result<Vec<PathBuf>, TypeshedError> {
    let mut directories = vec![dir.to_path_buf()];
    let mut paths = Vec::new();
    while let Some(directory) = directories.pop() {
        let io_error = |source| TypeshedError::Io {
            path: directory.clone(),
            source,
        };
        for entry in std::fs::read_dir(&directory).map_err(io_error)? {
            let path = entry.map_err(io_error)?.path();
            if path.is_dir() {
                if directory == dir {
                    directories.push(path);
                }
            } else if path.extension().is_some_and(|ext| ext == "json") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    Ok(paths)
}

/// Load one stub through the normative parser used by the runtime loader.
fn load_stub_file(path: &Path) -> Result<Typeshed, TypeshedError> {
    let json = std::fs::read_to_string(path).map_err(|source| TypeshedError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_typeshed(&json, path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationProblem {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Debug, Default)]
pub struct ValidationReport {
    pub files: usize,
    pub problems: Vec<ValidationProblem>,
}

impl ValidationReport {
    pub fn error_count(&self) -> usize {
        self.problems.len()
    }
}

/// Validate repository conventions on top of the normative runtime parser.
pub fn validate_stub_dirs(dirs: &[PathBuf]) -> ValidationReport {
    let mut report = ValidationReport::default();
    for dir in dirs {
        let paths = match discover_stub_files(dir) {
            Ok(paths) => paths,
            Err(error) => {
                report.problems.push(ValidationProblem {
                    path: dir.clone(),
                    message: validation_error_message(&error),
                });
                continue;
            }
        };
        if paths.is_empty() {
            report.problems.push(ValidationProblem {
                path: dir.clone(),
                message: "no stub files found".to_string(),
            });
            continue;
        }
        for path in paths {
            report.files += 1;
            validate_stub_file(&path, &mut report);
        }
    }
    report
}

fn validation_error_message(error: &TypeshedError) -> String {
    match error {
        TypeshedError::DuplicateMethod { generic, class, .. } => {
            format!("duplicate S3 method `{generic}.{class}`")
        }
        TypeshedError::Io { source, .. } => format!("failed to read typeshed: {source}"),
        TypeshedError::JsonAtPath { source, .. } => format!("typeshed parse error: {source}"),
        TypeshedError::UnsupportedSchema { schema_version, .. } => {
            format!("unsupported typeshed schema version `{schema_version}`")
        }
    }
}

fn validate_stub_file(path: &Path, report: &mut ValidationReport) {
    let typeshed = match load_stub_file(path) {
        Ok(parsed) => parsed,
        Err(error) => {
            report.problems.push(ValidationProblem {
                path: path.to_path_buf(),
                message: validation_error_message(&error),
            });
            return;
        }
    };

    if typeshed.schema_version.is_none() {
        validation_error(report, path, "missing required `schema_version` field");
    }
    let expected_package = path.file_stem().and_then(|stem| stem.to_str());
    match (typeshed.package.as_deref(), expected_package) {
        (None, _) => validation_error(report, path, "missing required `package` field"),
        (Some(actual), Some(expected)) if actual != expected => validation_error(
            report,
            path,
            format!("package `{actual}` does not match file name `{expected}.json`"),
        ),
        _ => {}
    }

    if typeshed.partial && typeshed.exports_complete {
        validation_error(
            report,
            path,
            "`exports_complete: true` cannot be combined with `partial: true`",
        );
    }

    for (index, attached) in typeshed.attaches.iter().enumerate() {
        if attached.is_empty()
            || typeshed.package.as_ref() == Some(attached)
            || typeshed.attaches[..index].contains(attached)
        {
            validation_error(
                report,
                path,
                format!("attaches[{index}]: `{attached}` must name another package once"),
            );
        }
    }

    if !typeshed.standard_packages.is_empty()
        && !matches!(typeshed.package.as_deref(), None | Some("base"))
    {
        validation_error(
            report,
            path,
            format!(
                "standard_packages: only valid on base stubs, not package {:?}",
                typeshed.package
            ),
        );
    }
    for (std_pkg, inventory) in &typeshed.standard_packages {
        if !STANDARD_PACKAGES.contains(&std_pkg.as_str()) {
            validation_error(
                report,
                path,
                format!("standard_packages.{std_pkg}: unknown standard package"),
            );
        }
        for (kind, entries) in [
            ("exports", &inventory.exports),
            ("lazydata", &inventory.lazydata),
            ("internals", &inventory.internals),
        ] {
            if entries.iter().any(String::is_empty) {
                validation_error(
                    report,
                    path,
                    format!("standard_packages.{std_pkg}.{kind}: symbol names must be non-empty"),
                );
            }
        }
        for (kind_a, set_a, kind_b, set_b) in [
            (
                "exports",
                &inventory.exports,
                "lazydata",
                &inventory.lazydata,
            ),
            (
                "exports",
                &inventory.exports,
                "internals",
                &inventory.internals,
            ),
            (
                "lazydata",
                &inventory.lazydata,
                "internals",
                &inventory.internals,
            ),
        ] {
            let shared: Vec<&str> = set_a.intersection(set_b).map(String::as_str).collect();
            if !shared.is_empty() {
                validation_error(
                    report,
                    path,
                    format!(
                        "standard_packages.{std_pkg}: symbols appear in both {kind_a} and {kind_b}: {}",
                        shared.join(", ")
                    ),
                );
            }
        }
    }

    let mut owners: HashMap<&str, &str> = typeshed
        .functions
        .keys()
        .map(|name| (name.as_str(), name.as_str()))
        .collect();
    for (name, signature) in &typeshed.functions {
        validate_signature(report, path, &format!("functions.{name}"), signature);
        for alias in &signature.aliases {
            if let Some(owner) = owners.insert(alias, name) {
                validation_error(
                    report,
                    path,
                    format!(
                        "duplicate function name `{alias}` after alias expansion (`{owner}` and `{name}`)"
                    ),
                );
            }
        }
    }
    for (name, rtype) in &typeshed.datasets {
        validate_rtype(report, path, &format!("datasets.{name}"), rtype);
    }
    for ((generic, class), signature) in &typeshed.s3_methods {
        validate_signature(
            report,
            path,
            &format!("s3_methods[{generic}.{class}]"),
            signature,
        );
    }
}

fn validation_error(report: &mut ValidationReport, path: &Path, message: impl Into<String>) {
    report.problems.push(ValidationProblem {
        path: path.to_path_buf(),
        message: message.into(),
    });
}

fn validate_signature(
    report: &mut ValidationReport,
    path: &Path,
    location: &str,
    signature: &FunctionSig,
) {
    for (index, param) in signature.params.iter().enumerate() {
        let param_location = format!("{location}.params[{index}]");
        if param.name.is_empty() {
            validation_error(
                report,
                path,
                format!("{param_location}.name: must not be empty"),
            );
        }
        if signature.params[..index]
            .iter()
            .any(|previous| previous.name == param.name)
        {
            validation_error(
                report,
                path,
                format!(
                    "{param_location}.name: duplicate parameter `{}`",
                    param.name
                ),
            );
        }
        if param.name == "..." && (param.required || param.type_.is_some()) {
            validation_error(
                report,
                path,
                format!("{param_location}: `...` cannot be required or typed"),
            );
        }
        if param.required && param.default == Some(true) {
            validation_error(
                report,
                path,
                format!("{param_location}: a required parameter cannot have a default"),
            );
        }
        if let Some(rtype) = &param.type_ {
            validate_rtype(report, path, &format!("{param_location}.type"), rtype);
        }
    }
    if let ReturnSpec::Concrete(rtype) = &signature.return_ {
        validate_rtype(report, path, &format!("{location}.return"), rtype);
    }
    if let Some(FunctionProvenance::Claims(claims)) = &signature.provenance
        && claims.return_type.is_none()
        && claims.params.is_none()
    {
        validation_error(
            report,
            path,
            format!(
                "{location}.provenance: claim provenance object must specify at least one of `return` or `params`"
            ),
        );
    }
    if let Some(higher_order) = &signature.higher_order
        && let Some(mode) = higher_order.result.mode.as_deref()
        && !JsonMode::parse(mode).is_some_and(JsonMode::is_higher_order_result)
    {
        validation_error(
            report,
            path,
            format!("{location}.higher_order.result.mode: invalid mode `{mode}`"),
        );
    }
    if let Some(higher_order) = &signature.higher_order {
        if higher_order
            .callback_return_mode
            .as_deref()
            .is_some_and(|mode| {
                !matches!(
                    JsonMode::parse(mode),
                    Some(
                        JsonMode::Logical
                            | JsonMode::Integer
                            | JsonMode::Double
                            | JsonMode::Character
                    )
                )
            })
        {
            validation_error(
                report,
                path,
                format!(
                    "{location}.higher_order.callback_return_mode: expected a typed atomic mode"
                ),
            );
        }
        for (field, index) in [
            ("length_arg", higher_order.result.length_arg),
            ("source_arg", higher_order.result.source_arg),
            ("template_position", higher_order.result.template_position),
        ] {
            if index.is_some_and(|index| index >= signature.params.len()) {
                validation_error(
                    report,
                    path,
                    format!(
                        "{location}.higher_order.result.{field}: must identify a formal parameter"
                    ),
                );
            }
        }
    }
    validate_function_semantics(report, path, location, signature);
}

fn validate_function_semantics(
    report: &mut ValidationReport,
    path: &Path,
    location: &str,
    signature: &FunctionSig,
) {
    let has_param = |name: &str| signature.params.iter().any(|param| param.name == name);
    let validate_param = |report: &mut ValidationReport, field: &str, name: &str| {
        if !has_param(name) {
            validation_error(
                report,
                path,
                format!("{location}.{field}: unknown parameter `{name}`"),
            );
        }
    };
    if let Some(ForceSpec::SoleArgument { param, allow_named }) = &signature.force {
        validate_param(report, "force.param", param);
        if signature.params.first().map(|formal| &formal.name) != Some(param) {
            validation_error(
                report,
                path,
                format!("{location}.force.param: must be the first formal"),
            );
        }
        if param == "..." && *allow_named {
            validation_error(
                report,
                path,
                format!("{location}.force.allow_named: must be false for `...`"),
            );
        }
        if signature
            .params
            .iter()
            .skip(1)
            .any(|formal| formal.required)
        {
            validation_error(
                report,
                path,
                format!("{location}.force: other formals must not be required"),
            );
        }
        if signature
            .eval
            .get(param)
            .is_some_and(|mode| *mode != EvalMode::Normal)
        {
            validation_error(
                report,
                path,
                format!("{location}.force.param: must use normal evaluation"),
            );
        }
    }
    for param in signature.injection.keys() {
        validate_param(report, "injection", param);
    }
    if let Some(higher_order) = &signature.higher_order
        && signature
            .params
            .get(higher_order.callback_position)
            .map(|param| &param.name)
            != Some(&higher_order.callback_param)
    {
        validation_error(
            report,
            path,
            format!(
                "{location}.higher_order.callback_position: must identify callback_param `{}`",
                higher_order.callback_param
            ),
        );
    }
    if let Some(predicate) = &signature.predicate {
        validate_param(report, "predicate.subject_param", &predicate.subject_param);
        validate_rtype(
            report,
            path,
            &format!("{location}.predicate.target"),
            &predicate.target,
        );
    }
    if let Some(assertion) = &signature.assertion {
        validate_param(report, "assertion.subject_param", &assertion.subject_param);
        validate_rtype(
            report,
            path,
            &format!("{location}.assertion.target"),
            &assertion.target,
        );
        for (field, param) in [
            (
                "assertion.allow_null_param",
                assertion.allow_null_param.as_deref(),
            ),
            (
                "assertion.allow_na_param",
                assertion.allow_na_param.as_deref(),
            ),
            (
                "assertion.collect_param",
                assertion.collect_param.as_deref(),
            ),
            ("assertion.length_param", assertion.length_param.as_deref()),
            (
                "assertion.allow_missing_param",
                assertion.allow_missing_param.as_deref(),
            ),
            ("assertion.ptype_param", assertion.ptype_param.as_deref()),
            (
                "assertion.choices_param",
                assertion.choices_param.as_deref(),
            ),
        ] {
            if let Some(param) = param {
                validate_param(report, field, param);
            }
        }
        let provenance_valid = match &assertion.provenance {
            AssertionProvenance {
                kind: AssertionProvenanceKind::StandaloneTypesCheck,
                fingerprint_params,
            } => fingerprint_params
                .iter()
                .map(String::as_str)
                .eq(["arg", "call"]),
            AssertionProvenance {
                kind:
                    AssertionProvenanceKind::CheckmateAssert | AssertionProvenanceKind::VctrsAssert,
                ..
            } => true,
        };
        if !provenance_valid {
            validation_error(
                report,
                path,
                format!("{location}.assertion.provenance: unsupported provenance"),
            );
        }
        for param in &assertion.provenance.fingerprint_params {
            validate_param(report, "assertion.provenance.fingerprint_params", param);
        }
    }
    if let Some(effect) = &signature.conditional_scope_effect {
        // Schema 2 restricts this rule to a true trigger, even though the checker
        // can compare either boolean. Keep producers within the documented contract.
        if !effect.current_scope_when.equals {
            validation_error(
                report,
                path,
                format!(
                    "{location}.conditional_scope_effect.current_scope_when.equals: only `equals: true` is supported"
                ),
            );
        }
        validate_param(
            report,
            "conditional_scope_effect.current_scope_when.param",
            &effect.current_scope_when.param,
        );
    }
    match &signature.return_mode {
        Some(ReturnModeSpec::TestTemplate { test, values }) => {
            validate_param(report, "return_mode.test", test);
            if values.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.values: must not be empty"),
                );
            }
            if values.contains(test) {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode: test must not also be a value"),
                );
            }
            for param in values {
                validate_param(report, "return_mode.values", param);
            }
        }
        Some(ReturnModeSpec::InputMode {
            params,
            modes,
            drop_controls,
            ..
        }) => {
            if params.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.params: must not be empty"),
                );
            }
            for (index, param) in params.iter().enumerate() {
                if params[..index].contains(param) {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_mode.params: duplicate parameter `{param}`"),
                    );
                }
                validate_param(report, "return_mode.params", param);
            }
            if modes.is_empty() {
                validation_error(
                    report,
                    path,
                    format!("{location}.return_mode.modes: must not be empty"),
                );
            }
            for (input_mode, outcome) in modes {
                let targets = outcome.modes();
                if targets.is_empty() {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.modes.{input_mode:?}: must list at least one mode"
                        ),
                    );
                }
                for (index, target) in targets.iter().enumerate() {
                    if targets[..index].contains(target) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_mode.modes.{input_mode:?}: duplicate target mode `{target:?}`"
                            ),
                        );
                    }
                }
            }
            for (index, control) in drop_controls.iter().enumerate() {
                if control.is_empty() || control == "..." {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.drop_controls: invalid control parameter `{control}`"
                        ),
                    );
                } else if drop_controls[..index].contains(control) || params.contains(control) {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_mode.drop_controls: duplicate or overlapping parameter `{control}`"
                        ),
                    );
                } else if !has_param("...") {
                    validate_param(report, "return_mode.drop_controls", control);
                }
            }
        }
        None => {}
    }
    if let Some(length) = &signature.return_length {
        let has_duplicates = |params: &[String]| {
            params
                .iter()
                .enumerate()
                .any(|(index, param)| params[..index].contains(param))
        };
        match length {
            ReturnLengthSpec::ParamValue { param, .. }
            | ReturnLengthSpec::SameEmptiness { param } => {
                validate_param(report, "return_length.param", param);
            }
            ReturnLengthSpec::ZeroIfAnyParamZero { params }
            | ReturnLengthSpec::ZeroIfAllParamsZero { params } => {
                if params.is_empty() || has_duplicates(params) {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_length.params: require at least one parameter, without duplicates"
                        ),
                    );
                }
                for param in params {
                    validate_param(report, "return_length.params", param);
                }
            }
            ReturnLengthSpec::RecycledValues(spec) => {
                if spec.value_params.is_empty() {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_length.value_params: must not be empty"),
                    );
                }
                for param in spec.value_params.iter().chain(&spec.control_params) {
                    validate_param(report, "return_length.params", param);
                }
                if has_duplicates(&spec.value_params)
                    || has_duplicates(&spec.control_params)
                    || spec
                        .value_params
                        .iter()
                        .any(|param| spec.control_params.contains(param))
                {
                    validation_error(
                        report,
                        path,
                        format!(
                            "{location}.return_length: value and control parameters must be disjoint and unique"
                        ),
                    );
                }
                if let Some(collapse) = &spec.collapse {
                    validate_param(report, "return_length.collapse.param", &collapse.param);
                    if !spec.control_params.contains(&collapse.param) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_length.collapse.param: must declare a control parameter"
                            ),
                        );
                    }
                    if collapse.when != "non_null" || collapse.length != "1" {
                        validation_error(
                            report,
                            path,
                            format!("{location}.return_length: unsupported recycled-values rule"),
                        );
                    }
                }
                if let Some(recycle0) = &spec.recycle0 {
                    validate_param(report, "return_length.recycle0.param", &recycle0.param);
                    if !spec.control_params.contains(&recycle0.param) {
                        validation_error(
                            report,
                            path,
                            format!(
                                "{location}.return_length.recycle0.param: must declare a control parameter"
                            ),
                        );
                    }
                    if recycle0.when != "true" || recycle0.any_value_zero != "zero" {
                        validation_error(
                            report,
                            path,
                            format!("{location}.return_length: unsupported recycled-values rule"),
                        );
                    }
                }
                let all_zero_ok = spec
                    .all_values_zero
                    .as_deref()
                    .is_none_or(|value| value == "zero");
                let any_zero_ok = spec
                    .any_value_zero
                    .as_deref()
                    .is_none_or(|value| value == "zero");
                let has_zero_rule = spec.all_values_zero.is_some() || spec.any_value_zero.is_some();
                if !all_zero_ok
                    || !any_zero_ok
                    || !has_zero_rule
                    || (spec.any_value_zero.is_some()
                        && (spec.recycle0.is_some() || spec.all_values_zero.is_some()))
                {
                    validation_error(
                        report,
                        path,
                        format!("{location}.return_length: unsupported recycled-values rule"),
                    );
                }
            }
        }
    }
}

fn validate_rtype(report: &mut ValidationReport, path: &Path, location: &str, rtype: &JsonRType) {
    if JsonMode::parse(&rtype.mode).is_none() {
        validation_error(
            report,
            path,
            format!("{location}.mode: invalid mode `{}`", rtype.mode),
        );
    }
    if JsonLength::parse(&rtype.length).is_none() {
        validation_error(
            report,
            path,
            format!("{location}.length: invalid length `{}`", rtype.length),
        );
    }
    if rtype.mode == "union" {
        if rtype.members.is_empty() {
            validation_error(
                report,
                path,
                format!("{location}.members: union must not be empty"),
            );
        }
        for member in &rtype.members {
            if !matches!(
                JsonMode::parse(member),
                Some(
                    JsonMode::Character
                        | JsonMode::Complex
                        | JsonMode::Double
                        | JsonMode::Function
                        | JsonMode::Integer
                        | JsonMode::List
                        | JsonMode::Logical
                        | JsonMode::Null
                        | JsonMode::Opaque
                        | JsonMode::Raw
                )
            ) {
                validation_error(
                    report,
                    path,
                    format!("{location}.members: invalid concrete mode `{member}`"),
                );
            }
        }
    } else if !rtype.members.is_empty() {
        validation_error(
            report,
            path,
            format!("{location}.members: only `union` mode may declare members"),
        );
    }
    if let Some(openness) = rtype.class_openness {
        if rtype.class.is_empty() {
            validation_error(
                report,
                path,
                format!("{location}.class_openness: requires non-empty `class`"),
            );
        } else if openness == JsonClassOpenness::Exact && rtype.class.len() > 4 {
            validation_error(
                report,
                path,
                format!(
                    "{location}.class_openness: `exact` supports at most 4 class entries (got {})",
                    rtype.class.len()
                ),
            );
        }
    }
    if !rtype.enum_values.is_empty() {
        if rtype.mode != "character" {
            validation_error(
                report,
                path,
                format!("{location}.enum: only `character` mode may declare enum values"),
            );
        }
        if rtype.enum_values.len() > 32 {
            validation_error(
                report,
                path,
                format!("{location}.enum: at most 32 enum values are supported"),
            );
        }
        let mut seen = std::collections::HashSet::new();
        for value in &rtype.enum_values {
            if !seen.insert(value.as_str()) {
                validation_error(
                    report,
                    path,
                    format!("{location}.enum: duplicate enum value `{value}`"),
                );
            }
        }
    }
    for (name, column) in &rtype.columns {
        validate_rtype(report, path, &format!("{location}.columns.{name}"), column);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_json_loads() {
        let t = load_base().expect("loads");
        assert!(t.functions.contains_key("length"));
        assert!(t.functions.contains_key("c"));
        assert!(t.functions.len() >= 40, "typeshed has at least 40 entries");
    }

    /// `base::ifelse`'s `return_mode` spec (the data behind RY106) lives
    /// in the upstream stub. The weekly `Typeshed bump` wholesale-replaces
    /// vendor/ from the r-typeshed checkout, so this pin surfaces an
    /// upstream regression that would strip the spec from the snapshot ry
    /// embeds.
    #[test]
    fn vendored_base_carries_the_ifelse_return_mode() {
        let vendor_base = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/base/base.json"),
        )
        .expect("read vendored base stub");
        assert!(
            vendor_base.contains("\"return_mode\""),
            "vendored base.json must keep ifelse's return_mode spec (upstream base 0.0.19)"
        );
        let t = load_base().expect("loads");
        assert!(
            t.functions["ifelse"].return_mode.is_some(),
            "load_base must surface the vendored return_mode spec"
        );
    }

    /// Retired `demand_only` metadata must fail loudly everywhere a stub
    /// can enter the system, never silently degrade into ordinary type
    /// enforcement. Before the flag's removal a `demand_only: true`
    /// parameter armed RY110's demand gate while staying exempt from
    /// RY092; a loader that ignored the unknown field would keep the
    /// `type` and start asserting it as a plain requirement -- the exact
    /// false-positive the flag existed to prevent (legal cross-type
    /// `vctrs::vec_cast` calls). `deny_unknown_fields` rejects the file
    /// at parse time, so both stub directories and the tolerant loader
    /// exclude it entirely.
    #[test]
    fn stale_demand_only_metadata_is_rejected_not_silently_enforced() {
        let dir = tempfile::tempdir().expect("temp stub dir");
        let stale = r#"{
            "schema_version": "2",
            "package": "vctrs",
            "version": "stale",
            "functions": {
                "vec_cast": {
                    "params": [
                        {
                            "name": "x",
                            "type": {"mode": "double", "length": "unknown"},
                            "required": true,
                            "demand_only": true
                        },
                        {"name": "to", "required": true}
                    ],
                    "return": {"mode": "opaque", "length": "unknown"}
                }
            }
        }"#;
        let path = dir.path().join("vctrs.json");
        std::fs::write(&path, stale).expect("write stale stub");
        // The normative validator reports the unknown field by name.
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 1, "{report:?}");
        assert!(
            report.problems[0].message.contains("demand_only"),
            "error must name the retired flag: {}",
            report.problems[0].message
        );
        // The tolerant loader used by long-running frontends drops the
        // whole file (recording it for warning emission), so the stale
        // numeric type can never reach argument checking as an ordinary
        // requirement.
        let (stubs, errors) =
            load_stub_dir_with_warnings(dir.path()).expect("stub dir discovery succeeds");
        assert!(stubs.is_empty(), "stale stub must not load: {stubs:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].to_string().contains("demand_only"),
            "loader error must name the retired flag: {errors:?}"
        );
    }

    #[test]
    fn path_constructor_semantics_are_declarative() {
        let testthat = load_package("testthat").expect("testthat is known");
        assert_eq!(
            testthat.functions["test_path"].source_relative_path_arg,
            Some(0)
        );
    }

    #[test]
    fn scope_effect_is_loaded_from_function_stub() {
        let typeshed = parse_typeshed(
            r#"{"schema_version":"1","package":"effects","version":"test","functions":{"inject":{"params":[],"return":{"mode":"opaque","length":"unknown"},"scope_effect":"unknown_bindings"}}}"#,
            Path::new("effects.json"),
        )
        .expect("scope effect stub loads");
        assert_eq!(
            typeshed.functions["inject"].scope_effect,
            Some(ScopeEffect::UnknownBindings)
        );
    }

    fn fixture(package: Option<&str>, function: &str) -> String {
        let package = package
            .map(|name| format!(r#", "package": "{name}""#))
            .unwrap_or_default();
        format!(
            r#"{{"schema_version":"1"{package},"version":"test","functions":{{"{function}":{{"params":[],"return":{{"mode":"integer","length":"1"}}}}}}}}"#
        )
    }

    #[test]
    fn load_stub_dir_accepts_flat_and_nested_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [
            "flat.json",
            "nested/nested.json",
            "rcpp/Rcpp.json",
            "s7/S7.json",
        ];
        for path in paths {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let package = path.file_stem().unwrap().to_str().unwrap();
            std::fs::write(&path, fixture(Some(package), "one")).unwrap();
        }
        // Discovery stops after one directory level and ignores non-JSON files.
        std::fs::create_dir_all(dir.path().join("nested/deeper")).unwrap();
        std::fs::write(dir.path().join("nested/deeper/ignored.json"), "invalid").unwrap();
        std::fs::write(dir.path().join("nested/README.md"), "not a stub").unwrap();

        let stubs = load_stub_dir(dir.path()).unwrap();
        assert_eq!(stubs.len(), paths.len());
        for package in ["flat", "nested", "Rcpp", "S7"] {
            assert!(stubs[package].functions.contains_key("one"));
        }
        assert_eq!(
            discover_stub_files(dir.path()).unwrap(),
            paths.map(|p| dir.path().join(p))
        );
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.files, paths.len());
        assert_eq!(report.error_count(), 0, "{report:?}");
    }

    #[test]
    fn load_stub_dir_uses_file_stem_without_package_header() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("legacy.json"), fixture(None, "old")).unwrap();
        let stubs = load_stub_dir(dir.path()).unwrap();
        assert!(stubs["legacy"].functions.contains_key("old"));
    }

    #[test]
    fn user_stub_wholesale_overrides_embedded_package_and_base() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dplyr.json"),
            fixture(Some("dplyr"), "custom"),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("base.json"),
            fixture(Some("base"), "custom_base"),
        )
        .unwrap();
        let stubs = load_stub_dir(dir.path()).unwrap();
        assert!(stubs["dplyr"].functions.contains_key("custom"));
        assert!(!stubs["dplyr"].functions.contains_key("filter"));
        assert!(stubs["base"].functions.contains_key("custom_base"));
        assert!(!stubs["base"].functions.contains_key("length"));
    }

    #[test]
    fn malformed_stub_error_names_the_file_and_lossy_load_keeps_valid_files() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, "not json").unwrap();
        std::fs::write(dir.path().join("good.json"), fixture(Some("good"), "ok")).unwrap();

        let error = load_stub_dir(dir.path()).unwrap_err();
        assert!(error.to_string().contains(&bad.display().to_string()));
        let (stubs, errors) = load_stub_dir_with_warnings(dir.path()).unwrap();
        assert!(stubs.contains_key("good"));
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn schema_two_function_semantics_load_and_schema_one_remains_compatible() {
        let json = r#"{"schema_version":"2","package":"fixture","version":"test","functions":{"predicate":{"params":["x"],"return":{"mode":"logical","length":"1"},"predicate":{"subject_param":"x","target":{"mode":"null","length":"0"}}},"check":{"params":["x","arg","call"],"return":{"mode":"null","length":"0"},"assertion":{"subject_param":"x","target":{"mode":"character","length":"1"},"provenance":{"kind":"standalone_types_check","fingerprint_params":["arg","call"]}}}}}"#;
        let typeshed = parse_typeshed(json, Path::new("fixture.json")).unwrap();
        assert!(typeshed.functions["predicate"].predicate.is_some());
        assert!(typeshed.functions["check"].assertion.is_some());
        assert_eq!(
            parse_typeshed(&fixture(Some("legacy"), "f"), Path::new("legacy.json"))
                .unwrap()
                .schema_version
                .as_deref(),
            Some("1")
        );
    }

    #[test]
    fn sole_argument_force_contracts_are_validated() {
        use serde_json::json;
        let valid = json!({"schema_version":"2", "package":"fixture", "version":"test",
            "functions":{"f":{"params":["x"], "return":"arg0",
                "force":{"kind":"sole_argument", "param":"x", "allow_named":true}}}});
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let validate = |value: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_string(value).unwrap()).unwrap();
            validate_stub_dirs(&[dir.path().to_path_buf()])
        };
        assert_eq!(validate(&valid).error_count(), 0);
        for (pointer, value, message) in [
            (
                "/functions/f/force/kind",
                json!("always"),
                "unknown variant",
            ),
            ("/functions/f/force/extra", json!(true), "unknown field"),
            (
                "/functions/f/force/param",
                json!("absent"),
                "unknown parameter",
            ),
            ("/functions/f/params", json!(["y", "x"]), "first formal"),
            (
                "/functions/f/params",
                json!(["x", {"name":"y", "required":true}]),
                "must not be required",
            ),
            (
                "/functions/f/eval",
                json!({"x":"captures_promise"}),
                "normal evaluation",
            ),
            (
                "/functions/f/eval",
                json!({"x":"quoted_expression"}),
                "normal evaluation",
            ),
            (
                "/functions/f/force/allow_named",
                json!("yes"),
                "invalid type",
            ),
        ] {
            let mut invalid = valid.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            invalid.pointer_mut(parent).unwrap()[key] = value;
            let report = validate(&invalid);
            assert!(
                report
                    .problems
                    .iter()
                    .any(|problem| problem.message.contains(message)),
                "{pointer}: {report:?}"
            );
        }
        let mut dots = valid.clone();
        dots["functions"]["f"]["params"] = json!(["..."]);
        dots["functions"]["f"]["force"]["param"] = json!("...");
        assert!(
            validate(&dots)
                .problems
                .iter()
                .any(|problem| problem.message.contains("must be false"))
        );
        dots["functions"]["f"]["force"]["allow_named"] = json!(false);
        assert_eq!(validate(&dots).error_count(), 0);
        let mut missing = valid.clone();
        missing["functions"]["f"]["force"]
            .as_object_mut()
            .unwrap()
            .remove("allow_named");
        assert!(validate(&missing).error_count() > 0);
    }

    #[test]
    fn function_semantics_contracts_are_validated() {
        use serde_json::json;
        let valid: serde_json::Value =
            serde_json::from_str(include_str!("../testdata/function-semantics.json")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let validate = |value: &serde_json::Value| {
            std::fs::write(&path, serde_json::to_string(value).unwrap()).unwrap();
            validate_stub_dirs(&[dir.path().to_path_buf()])
        };
        for (field, value, message) in [
            (
                "injection",
                json!({"missing": "full"}),
                "unknown parameter `missing`",
            ),
            ("injection", json!({"f": "invalid"}), "unknown variant"),
            (
                "return_length",
                json!({"kind": "param_value", "param": "missing", "default_length": 0}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "missing", "values": ["yes", "no"]}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": []}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": ["test", "no"]}),
                "test must not also be a value",
            ),
            (
                "return_mode",
                json!({"kind": "test_template", "test": "test", "values": ["yes", "missing"]}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "unsupported", "test": "test", "values": ["yes", "no"]}),
                "unknown variant",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": [], "modes": {"integer": "integer"}}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x", "x"], "modes": {"integer": "integer"}}),
                "duplicate parameter `x`",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["missing"], "modes": {"integer": "integer"}}),
                "unknown parameter `missing`",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x"], "modes": {}}),
                "must not be empty",
            ),
            (
                "return_mode",
                json!({"kind": "input_mode", "params": ["x"], "modes": {"integer": "list"}}),
                "unknown variant",
            ),
        ] {
            let mut invalid = valid.clone();
            invalid["functions"]["apply"][field] = value;
            let report = validate(&invalid);
            assert!(
                report.problems.iter().any(|p| p.message.contains(message)),
                "{report:?}"
            );
        }
        let mut invalid = valid.clone();
        invalid["functions"]["apply"]["higher_order"]["callback_return_mode"] = json!("list");
        assert!(validate(&invalid).error_count() > 0);
        let report = validate(&valid);
        assert_eq!(report.error_count(), 0, "{report:?}");
        assert_eq!(report.files, 1);

        for (pointer, value, message) in [
            (
                "/functions/apply/params",
                json!(["f", "f"]),
                "duplicate parameter `f`",
            ),
            (
                "/functions/recycle/params",
                json!(["...", "collapse", "recycle0", "..."]),
                "duplicate parameter `...`",
            ),
            (
                "/functions/recycle/return_length/all_values_zero",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/collapse/when",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/collapse/length",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/recycle0/when",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/recycle/return_length/recycle0/any_value_zero",
                json!("unsupported"),
                "unsupported recycled-values rule",
            ),
            (
                "/functions/intersect_like/return_length/params",
                json!([]),
                "require at least one parameter, without duplicates",
            ),
            (
                "/functions/check_string/assertion/provenance/fingerprint_params",
                json!(["call", "arg"]),
                "unsupported provenance",
            ),
            (
                "/functions/check_string/assertion/provenance/kind",
                json!("unsupported"),
                "unknown variant",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "length_arg":99}),
                "result.length_arg: must identify a formal parameter",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "source_arg":99}),
                "result.source_arg: must identify a formal parameter",
            ),
            (
                "/functions/apply/higher_order/result",
                json!({"kind":"list_of_callback_return", "template_position":99}),
                "result.template_position: must identify a formal parameter",
            ),
            (
                "/functions/check_string/params",
                json!(["x", "allow_null", "allow_na", "arg"]),
                "unknown parameter `call`",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["recycle0"]),
                "collapse.param: must declare a control parameter",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["collapse"]),
                "recycle0.param: must declare a control parameter",
            ),
            (
                "/functions/intersect_like/return_length/params",
                json!(["x", "y", "x"]),
                "require at least one parameter, without duplicates",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!([]),
                "must not be empty",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!(["...", "..."]),
                "disjoint and unique",
            ),
            (
                "/functions/recycle/return_length/control_params",
                json!(["collapse", "recycle0", "collapse"]),
                "disjoint and unique",
            ),
            (
                "/functions/recycle/return_length/value_params",
                json!(["collapse"]),
                "disjoint and unique",
            ),
            (
                "/functions/source_like/conditional_scope_effect/current_scope_when/equals",
                json!(false),
                "only `equals: true` is supported",
            ),
            (
                "/functions/apply/higher_order/callback_position",
                json!(2),
                "callback_position",
            ),
            (
                "/functions/apply/higher_order/callback_position",
                json!(0),
                "callback_position",
            ),
            (
                "/functions/apply/higher_order/callback_param",
                json!("missing"),
                "callback_position",
            ),
            (
                "/functions/intersect_like/return_length",
                json!({"kind":"zero_if_any_param_zero", "params":["x","y"], "extra":true}),
                "unknown field",
            ),
            (
                "/functions/recycle/return_length/collapse",
                json!({"param":"collapse", "when":"non_null", "length":"1", "any_value_zero":null}),
                "unknown field",
            ),
            (
                "/functions/recycle/return_length/recycle0",
                json!({"param":"recycle0", "when":"true", "any_value_zero":"zero", "length":null}),
                "unknown field",
            ),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            let report = validate(&invalid);
            assert!(
                report
                    .problems
                    .iter()
                    .any(|problem| problem.message.contains(message)),
                "{pointer}: expected {message}: {report:?}"
            );
        }
    }

    #[test]
    fn s3_method_parameter_names_must_be_unique() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        for (params, errors) in [
            (serde_json::json!(["x", "..."]), 0),
            (serde_json::json!(["x", {"name": "x"}]), 1),
            (serde_json::json!(["...", "..."]), 1),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "s3_methods": [{
                    "generic": "print", "class": "example",
                    "params": params, "return": {"mode": "opaque", "length": "unknown", "na": false}
                }]
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
            assert_eq!(report.error_count(), errors, "{report:?}");
            if errors > 0 {
                assert!(
                    report.problems[0].message.starts_with(
                        "s3_methods[print.example].params[1].name: duplicate parameter"
                    )
                );
            }
        }
    }

    #[test]
    fn attaches_name_other_packages_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        for (attaches, errors) in [
            (serde_json::json!(["dplyr", "tidyr"]), 0),
            (serde_json::json!(["dplyr", "dplyr"]), 1),
            (serde_json::json!(["fixture"]), 1),
            (serde_json::json!([""]), 1),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "attaches": attaches
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
            assert_eq!(report.error_count(), errors, "{attaches}: {report:?}");
        }
    }

    #[test]
    fn duplicate_definitions_are_rejected_before_loading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let signature = r#"{"params": [], "return": "arg0"}"#;
        let duplicate_functions = format!(
            r#"{{"schema_version":"2","package":"fixture","version":"test","functions":{{"f":{signature},"f":{signature}}}}}"#
        );
        std::fs::write(&path, duplicate_functions).unwrap();
        assert!(
            load_stub_file(&path)
                .unwrap_err()
                .to_string()
                .contains("duplicate function `f`")
        );
        assert_eq!(
            validate_stub_dirs(&[dir.path().to_path_buf()]).error_count(),
            1
        );
        for (generic, class, errors) in [
            ("print", "example", 1),
            ("print", "other", 0),
            ("summary", "example", 0),
        ] {
            let stub = serde_json::json!({
                "schema_version": "2", "package": "fixture", "version": "test", "functions": {},
                "s3_methods": [
                    {"generic": "print", "class": "example", "params": [], "return": "arg0"},
                    {"generic": generic, "class": class, "params": [], "return": "arg0"}
                ]
            });
            std::fs::write(&path, stub.to_string()).unwrap();
            assert_eq!(
                validate_stub_dirs(&[dir.path().to_path_buf()]).error_count(),
                errors
            );
            if errors == 0 {
                assert_eq!(load_stub_file(&path).unwrap().s3_methods.len(), 2);
            } else {
                let error = load_stub_file(&path).unwrap_err().to_string();
                assert!(
                    error.contains("print.example") && error.contains("fixture.json"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn unsupported_schema_is_rejected_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.json");
        let json = fixture(Some("future"), "f")
            .replace(r#""schema_version":"1""#, r#""schema_version":"3""#);
        std::fs::write(&path, json).unwrap();
        let error = load_stub_dir(dir.path()).unwrap_err();
        assert!(matches!(error, TypeshedError::UnsupportedSchema { .. }));
        assert!(error.to_string().contains(&path.display().to_string()));
    }

    #[test]
    fn typeshed_preserves_embedded_schema_version() {
        let t = load_base().expect("loads");
        assert_eq!(t.schema_version.as_deref(), Some("2"));
    }

    #[test]
    fn every_known_package_loads() {
        let report = validate_stub_dirs(&[Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor")]);
        assert_eq!(report.error_count(), 0, "{report:?}");
        assert_eq!(
            report.files,
            known_packages().count() + 1,
            "every vendored package must be embedded (plus base)"
        );
        for name in known_packages() {
            assert!(load_package(name).is_some(), "{name} must load");
        }
    }

    #[test]
    fn stub_prefilters_never_miss_a_declaration() {
        // The substring prefilters back lazy loading: a gated scan skips
        // exactly the packages for which they return `false`, so a
        // `false` next to a real declaration would silently drop data.
        // Parse every stub and hold them to that guarantee.
        for name in known_packages() {
            let typeshed = load_package(name).expect("vendored stub parses");
            let declares_injects = typeshed
                .functions
                .values()
                .chain(typeshed.s3_methods.values())
                .any(|signature| !signature.injects.is_empty());
            assert!(
                !declares_injects || package_has_injects(name),
                "{name}: declares injects but the prefilter misses it"
            );
            let declares_capture = typeshed
                .functions
                .values()
                .chain(typeshed.s3_methods.values())
                .any(|signature| {
                    signature
                        .eval
                        .values()
                        .any(|mode| *mode == EvalMode::CapturesPromise)
                });
            assert!(
                !declares_capture || package_has_captures_promise(name),
                "{name}: declares captures_promise but the prefilter misses it"
            );
            assert!(
                typeshed.s3_methods.is_empty() || package_has_s3_methods(name),
                "{name}: declares s3_methods but the prefilter misses it"
            );
            assert!(
                !typeshed.partial || package_is_partial(&BTreeMap::new(), name),
                "{name}: declares partial but the prefilter misses it"
            );
        }
        // Pin the current inventory so a data change that flips a
        // prefilter is a deliberate one.
        for name in ["R6", "S7", "withr"] {
            assert!(package_has_injects(name), "{name} declares injects");
        }
        for name in ["rlang", "ggplot2"] {
            assert!(package_has_captures_promise(name), "{name} captures");
        }
        assert!(package_has_s3_methods("survival"));
        assert!(!package_has_injects("dplyr"));
        assert!(!package_has_captures_promise("dplyr"));
        assert!(!package_has_s3_methods("dplyr"));
        assert!(!package_has_injects("doesnotexist"));
        assert!(!package_has_captures_promise("doesnotexist"));
        assert!(!package_has_s3_methods("doesnotexist"));
    }

    #[test]
    fn literal_lengths_are_not_limited_to_the_vendored_inventory() {
        for length in [0, 1, 10, 999_999, usize::MAX] {
            assert_eq!(
                JsonLength::parse(&length.to_string()),
                Some(JsonLength::Known(length))
            );
        }
        for invalid in ["", "-1", "+1", "1.5", " 1", "184467440737095516160"] {
            assert_eq!(JsonLength::parse(invalid), None);
        }
    }

    #[test]
    fn unknown_return_slot_is_rejected() {
        let json = r#"{"params":[],"return":"arg_0"}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn params_accept_legacy_names_and_typed_objects() {
        let json = r#"{"params":["x",{"name":"trim","type":{"mode":"logical","length":"1"},"required":true,"default":false}],"return":"arg0"}"#;
        let signature: FunctionSig = serde_json::from_str(json).unwrap();
        assert_eq!(signature.params[0].name, "x");
        assert!(!signature.params[0].required);
        assert_eq!(signature.params[1].name, "trim");
        assert_eq!(signature.params[1].type_.as_ref().unwrap().mode, "logical");
        assert!(signature.params[1].required);
        assert_eq!(signature.params[1].default, Some(false));
    }

    #[test]
    fn function_injects_are_parsed() {
        let json = r#"{"params":["new","code"],"injects":[{"into":["code"],"strings_from":["new"],"names":["self"]}],"return":{"mode":"opaque","length":"unknown"}}"#;
        let signature: FunctionSig = serde_json::from_str(json).unwrap();
        assert_eq!(signature.injects.len(), 1);
        assert_eq!(signature.injects[0].into, ["code"]);
        assert_eq!(signature.injects[0].strings_from, ["new"]);
        assert_eq!(signature.injects[0].names, ["self"]);
    }

    #[test]
    fn param_objects_reject_unknown_fields() {
        let json = r#"{"params":[{"name":"x","optional":true}],"return":"arg0"}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn signatures_reject_unknown_fields() {
        let json = r#"{"params":[],"return":"arg0","returns":null}"#;
        assert!(serde_json::from_str::<FunctionSig>(json).is_err());
    }

    #[test]
    fn s3_entries_reject_unknown_fields() {
        let json = r#"{"schema_version":"1","package":"p","version":"test","functions":{},"s3_methods":[{"generic":"print","class":"foo","params":["x"],"return":"arg0","typo":true}]}"#;
        let error = parse_typeshed(json, Path::new("p.json")).unwrap_err();
        assert!(
            error.to_string().contains("unknown field `typo`"),
            "{error}"
        );
    }

    #[test]
    fn s3_entries_split_the_dispatch_key_from_the_signature() {
        let json = r#"{"schema_version":"1","package":"p","version":"test","functions":{},"s3_methods":[{"generic":"print","class":"foo","params":["x"],"no_return":true,"return":{"mode":"null","length":"0"}}]}"#;
        let typeshed = parse_typeshed(json, Path::new("p.json")).unwrap();
        let signature = &typeshed.s3_methods[&("print".to_string(), "foo".to_string())];
        assert_eq!(signature.param_names().collect::<Vec<_>>(), ["x"]);
        assert!(signature.no_return);
    }

    #[test]
    fn signatures_round_trip_through_json() {
        let base = load_base().expect("loads");
        for signature in base.functions.values().chain(base.s3_methods.values()) {
            let json = serde_json::to_string(signature).unwrap();
            assert!(
                json.contains("\"return\":"),
                "field must stay `return`: {json}"
            );
            assert!(!json.contains("\"return_\":"), "{json}");
            assert_eq!(
                &serde_json::from_str::<FunctionSig>(&json).unwrap(),
                signature
            );
        }
    }

    #[test]
    fn load_package_unknown_returns_none() {
        assert!(load_package("doesnotexist").is_none());
    }

    #[test]
    fn load_package_returns_the_cached_instance_per_package() {
        // Parsing is cached per package: repeated loads hand out the same
        // instance, and looking up one package does not require touching
        // any other package's JSON.
        assert!(std::ptr::eq(
            load_package("dplyr").expect("dplyr is known"),
            load_package("dplyr").expect("dplyr is known"),
        ));
    }

    #[test]
    fn is_known_package_recognises_known() {
        assert!(is_known_package("dplyr"));
        assert!(is_known_package("survival"));
        assert!(is_known_package("brms"));
        assert!(is_known_package("posterior"));
        assert!(!is_known_package("forcats"));
        assert!(!is_known_package("doesnotexist"));
    }

    #[test]
    fn partial_flag_defaults_false_and_distinguishes_complete_exports() {
        let partial_json = r#"{"schema_version":"2","package":"mypartial","version":"0.0.1","partial":true,"functions":{"foo":{"params":["x"],"return":{"mode":"opaque","length":"unknown"}}}}"#;
        let complete_json = r#"{"schema_version":"2","package":"mycomplete","version":"0.0.1","functions":{"foo":{"params":["x"],"return":{"mode":"opaque","length":"unknown"}}}}"#;
        let partial = parse_typeshed(partial_json, Path::new("mypartial.json")).unwrap();
        let complete = parse_typeshed(complete_json, Path::new("mycomplete.json")).unwrap();
        assert!(partial.partial);
        assert!(!complete.partial);

        let mut user_stubs = BTreeMap::new();
        user_stubs.insert("mypartial".to_string(), partial);
        user_stubs.insert("mycomplete".to_string(), complete);

        assert!(package_is_partial(&user_stubs, "mypartial"));
        assert!(!package_has_complete_exports(&user_stubs, "mypartial"));
        assert!(!package_is_partial(&user_stubs, "mycomplete"));
        assert!(package_has_complete_exports(&user_stubs, "mycomplete"));
        assert!(!package_is_partial(&user_stubs, "doesnotexist"));
        assert!(!package_has_complete_exports(&user_stubs, "doesnotexist"));
    }

    #[test]
    fn input_mode_accepts_multi_mode_outcomes_and_drop_controls() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "demo",
            "version": "0.0.1",
            "functions": {
                "sum_like": {
                    "params": ["...", {"name": "na.rm", "default": true}],
                    "return": {"mode": "opaque", "length": "1"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["..."],
                        "modes": {
                            "logical": "integer",
                            "integer": ["integer", "double"],
                            "double": "double"
                        },
                        "drop_controls": ["na.rm"]
                    }
                },
                "range_like": {
                    "params": ["..."],
                    "return": {"mode": "opaque", "length": "2"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["..."],
                        "modes": {"integer": "integer", "double": "double"},
                        "empty": "double",
                        "drop_controls": ["na.rm", "finite"]
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("demo.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        // Empty outcome array and duplicate modes must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "bad",
            "version": "0.0.1",
            "functions": {
                "f": {
                    "params": ["x"],
                    "return": {"mode": "opaque", "length": "1"},
                    "return_mode": {
                        "kind": "input_mode",
                        "params": ["x"],
                        "modes": {"integer": [], "double": ["double", "double"]},
                        "drop_controls": ["x"]
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("bad.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert!(bad_report.error_count() >= 3, "{:?}", bad_report.problems);
    }

    #[test]
    fn recycled_values_accepts_any_value_zero_without_controls() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "demo",
            "version": "0.0.1",
            "functions": {
                "round_like": {
                    "params": ["x", "digits"],
                    "return": {"mode": "double", "length": "unknown"},
                    "return_length": {
                        "kind": "recycled_values",
                        "value_params": ["x", "digits"],
                        "any_value_zero": "zero"
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("demo.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        // Missing both all_values_zero and any_value_zero must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "bad",
            "version": "0.0.1",
            "functions": {
                "f": {
                    "params": ["x", "y"],
                    "return": {"mode": "double", "length": "unknown"},
                    "return_length": {
                        "kind": "recycled_values",
                        "value_params": ["x", "y"]
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("bad.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert!(bad_report.error_count() > 0, "{:?}", bad_report.problems);
    }

    #[test]
    fn declarative_network_call_and_format_template_tags_parse_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "myhttp",
            "version": "0.1.0",
            "functions": {
                "fetch": {
                    "params": ["url"],
                    "return": {"mode": "character", "length": "1"},
                    "network_call": true
                },
                "msg": {
                    "params": ["message", "..."],
                    "return": {"mode": "null", "length": "0"},
                    "format_template": "cli_message"
                },
                "vtext": {
                    "params": ["..."],
                    "return": {"mode": "null", "length": "0"},
                    "format_template": "cli_variadic_text"
                }
            }
        }"#;
        std::fs::write(dir.path().join("myhttp.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed: Typeshed = serde_json::from_str(stub).unwrap();
        assert!(parsed.functions["fetch"].network_call);
        assert_eq!(parsed.functions["fetch"].format_template, None);
        assert_eq!(
            parsed.functions["msg"].format_template,
            Some(FormatTemplateKind::CliMessage)
        );
        assert_eq!(
            parsed.functions["vtext"].format_template,
            Some(FormatTemplateKind::CliVariadicText)
        );

        // Unknown format_template variants must be rejected.
        let bad = stub.replace("cli_message", "unknown_kind");
        assert!(serde_json::from_str::<Typeshed>(&bad).is_err());
    }

    #[test]
    fn validate_provenance_accepts_valid_and_rejects_invalid_specs() {
        let dir = tempfile::tempdir().unwrap();
        let valid = r#"{
            "schema_version": "2",
            "package": "provdemo",
            "version": "0.1.0",
            "provenance": "formals-audited",
            "functions": {
                "a": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1"},
                    "provenance": "audited"
                },
                "b": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1"},
                    "provenance": {"return": "audited", "params": "authored"}
                }
            }
        }"#;
        std::fs::write(dir.path().join("provdemo.json"), valid).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        for (label, bad_prov) in [
            ("unknown tier", "\"verified\""),
            (
                "unknown claim key",
                "{\"return\": \"audited\", \"extra\": \"audited\"}",
            ),
            ("empty claim object", "{}"),
            ("wrong json type", "42"),
        ] {
            let bad_dir = tempfile::tempdir().unwrap();
            let stub = format!(
                r#"{{
                    "schema_version": "2",
                    "package": "badprov",
                    "version": "0.1.0",
                    "functions": {{
                        "f": {{
                            "params": ["x"],
                            "return": {{"mode": "integer", "length": "1"}},
                            "provenance": {bad_prov}
                        }}
                    }}
                }}"#
            );
            std::fs::write(bad_dir.path().join("badprov.json"), stub).unwrap();
            let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
            assert!(
                bad_report.error_count() > 0,
                "expected error for {label}: {:?}",
                bad_report.problems
            );
        }
    }

    #[test]
    fn standard_package_tables_are_sorted_and_schema_overrides_validate() {
        for pkg in STANDARD_PACKAGES {
            let tables = standard_packages::builtin_tables(pkg).unwrap();
            assert!(
                tables.exports.windows(2).all(|w| w[0] < w[1]),
                "{pkg} exports unsorted"
            );
            assert!(
                tables.lazydata.windows(2).all(|w| w[0] < w[1]),
                "{pkg} lazydata unsorted"
            );
            assert!(
                tables.internals.windows(2).all(|w| w[0] < w[1]),
                "{pkg} internals unsorted"
            );
        }
        let base = load_base().unwrap();
        assert!(base.standard_package_has_export("base", "toupper"));
        assert!(!base.standard_package_has_export("stats", "toupper"));
        assert!(base.standard_package_has_export("stats", "rnorm"));
        assert!(!base.standard_package_has_export("base", "rnorm"));
        assert!(base.standard_package_has_export("datasets", "mtcars"));
        assert!(!base.standard_package_has_namespace_member("datasets", "mtcars"));
        assert!(!base.standard_package_has_export("stats", "diff.ts"));
        assert!(base.standard_package_has_namespace_member("stats", "diff.ts"));
        assert_eq!(base.standard_package_export_owner("rnorm"), Some("stats"));
        assert_eq!(base.standard_package_export_owner("toupper"), Some("base"));
        assert_eq!(base.standard_package_export_owner("plot"), Some("base"));
        assert!(
            base.standard_package_exports("datasets")
                .contains(&"mtcars")
        );
        assert!(!base.standard_package_exports("stats").contains(&"diff.ts"));

        // Explicit `standard_packages` schema field overrides named packages
        // while keeping built-in fallback for omitted standard packages.
        let dir = tempfile::tempdir().unwrap();
        let good = r#"{
            "schema_version": "2",
            "package": "base",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "base": { "exports": ["custom_base"] },
                "stats": { "exports": ["custom_stat"], "internals": ["secret_stat"] }
            }
        }"#;
        std::fs::write(dir.path().join("base.json"), good).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed = parse_typeshed(good, Path::new("base.json")).unwrap();
        assert!(parsed.standard_package_has_export("base", "custom_base"));
        assert!(!parsed.standard_package_has_export("base", "toupper"));
        assert!(parsed.standard_package_has_namespace_member("stats", "secret_stat"));
        assert!(!parsed.standard_package_has_export("stats", "secret_stat"));
        assert!(parsed.standard_package_has_export("datasets", "mtcars"));
        assert_eq!(
            parsed.standard_package_export_owner("mtcars"),
            Some("datasets")
        );

        // Unknown standard package, empty symbol, overlapping sets, and non-base
        // `standard_packages` are all rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad = r#"{
            "schema_version": "2",
            "package": "base",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "dplyr": { "exports": ["filter"] },
                "stats": { "exports": ["", "dup"], "internals": ["dup"] }
            }
        }"#;
        std::fs::write(bad_dir.path().join("base.json"), bad).unwrap();
        let bad_non_base = r#"{
            "schema_version": "2",
            "package": "stats",
            "version": "0.0.1",
            "functions": {},
            "standard_packages": {
                "stats": { "exports": ["rnorm"] }
            }
        }"#;
        std::fs::write(bad_dir.path().join("stats.json"), bad_non_base).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 4, "{:?}", bad_report.problems);
    }

    #[test]
    fn class_openness_and_enum_metadata_parse_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let stub = r#"{
            "schema_version": "2",
            "package": "vocab",
            "version": "0.1.0",
            "functions": {
                "align": {
                    "params": [
                        {
                            "name": "df",
                            "required": true,
                            "type": {
                                "mode": "list",
                                "length": "unknown",
                                "class": ["data.frame"],
                                "class_openness": "contains"
                            }
                        },
                        {
                            "name": "side",
                            "required": true,
                            "type": {
                                "mode": "character",
                                "length": "1",
                                "enum": ["left", "right", "center"]
                            }
                        }
                    ],
                    "return": {
                        "mode": "list",
                        "length": "unknown",
                        "class": ["tbl_df", "tbl"],
                        "class_openness": "prefix"
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("vocab.json"), stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);
        let parsed: Typeshed = serde_json::from_str(stub).unwrap();
        let sig = &parsed.functions["align"];
        assert_eq!(
            sig.params[0].type_.as_ref().unwrap().class_openness,
            Some(JsonClassOpenness::Contains)
        );
        assert_eq!(
            sig.params[1].type_.as_ref().unwrap().enum_values,
            vec!["left", "right", "center"]
        );
        match &sig.return_ {
            ReturnSpec::Concrete(ret) => {
                assert_eq!(ret.class_openness, Some(JsonClassOpenness::Prefix));
            }
            other => panic!("expected Concrete return, got {other:?}"),
        }

        // Invalid combinations: class_openness without class, non-character enum, duplicate enum.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "badvocab",
            "version": "0.1.0",
            "functions": {
                "f1": {
                    "params": ["x"],
                    "return": {"mode": "list", "length": "unknown", "class_openness": "contains"}
                },
                "f2": {
                    "params": ["x"],
                    "return": {"mode": "integer", "length": "1", "enum": ["a"]}
                },
                "f3": {
                    "params": ["x"],
                    "return": {"mode": "character", "length": "1", "enum": ["a", "a"]}
                },
                "f4": {
                    "params": ["x"],
                    "return": {
                        "mode": "list",
                        "length": "unknown",
                        "class": ["c1", "c2", "c3", "c4", "c5"],
                        "class_openness": "exact"
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("badvocab.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 4, "{:?}", bad_report.problems);

        // Enum cardinality boundary: 32 distinct values accepted, 33 rejected.
        let make_enum_stub = |pkg: &str, count: usize| {
            let vals: Vec<String> = (0..count).map(|i| format!("\"v{i}\"")).collect();
            format!(
                r#"{{"schema_version":"2","package":"{pkg}","version":"0.1.0","functions":{{"f":{{"params":["x"],"return":{{"mode":"character","length":"1","enum":[{}]}}}}}}}}"#,
                vals.join(",")
            )
        };
        let dir32 = tempfile::tempdir().unwrap();
        std::fs::write(dir32.path().join("ok32.json"), make_enum_stub("ok32", 32)).unwrap();
        let report32 = validate_stub_dirs(&[dir32.path().to_path_buf()]);
        assert_eq!(report32.error_count(), 0, "{:?}", report32.problems);

        let dir33 = tempfile::tempdir().unwrap();
        std::fs::write(dir33.path().join("bad33.json"), make_enum_stub("bad33", 33)).unwrap();
        let report33 = validate_stub_dirs(&[dir33.path().to_path_buf()]);
        assert_eq!(report33.error_count(), 1, "{:?}", report33.problems);
    }

    #[test]
    fn checkmate_and_vctrs_assertion_provenance_and_complete_params_validate() {
        let dir = tempfile::tempdir().unwrap();
        let good_stub = r#"{
            "schema_version": "2",
            "package": "mychecks",
            "version": "0.1.0",
            "functions": {
                "assert_str": {
                    "params": ["x", "na.ok", "null.ok", "add"],
                    "return": {"mode": "character", "length": "1"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "character", "length": "1"},
                        "allow_null_param": "null.ok",
                        "allow_na_param": "na.ok",
                        "collect_param": "add",
                        "provenance": {
                            "kind": "checkmate_assert",
                            "fingerprint_params": ["add"]
                        }
                    }
                },
                "vec_assert_like": {
                    "params": [{"name": "x", "required": true}, "ptype", "size", "arg", "call"],
                    "complete_params": false,
                    "return": {"mode": "opaque", "length": "unknown"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "opaque", "length": "unknown"},
                        "ptype_param": "ptype",
                        "length_param": "size",
                        "provenance": {
                            "kind": "vctrs_assert",
                            "fingerprint_params": ["arg", "call"]
                        }
                    }
                }
            }
        }"#;
        std::fs::write(dir.path().join("mychecks.json"), good_stub).unwrap();
        let report = validate_stub_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(report.error_count(), 0, "{:?}", report.problems);

        let loaded = load_stub_dir(dir.path()).unwrap();
        let stub = loaded.get("mychecks").unwrap();
        assert_eq!(
            stub.functions["assert_str"]
                .assertion
                .as_ref()
                .unwrap()
                .provenance
                .kind,
            AssertionProvenanceKind::CheckmateAssert
        );
        assert_eq!(
            stub.functions["vec_assert_like"].complete_params,
            Some(false)
        );

        // Unknown collect_param / ptype_param must be rejected.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_stub = r#"{
            "schema_version": "2",
            "package": "badchecks",
            "version": "0.1.0",
            "functions": {
                "f": {
                    "params": ["x"],
                    "return": {"mode": "opaque", "length": "unknown"},
                    "assertion": {
                        "subject_param": "x",
                        "target": {"mode": "character", "length": "1"},
                        "collect_param": "missing_add",
                        "ptype_param": "missing_ptype",
                        "provenance": {"kind": "checkmate_assert"}
                    }
                }
            }
        }"#;
        std::fs::write(bad_dir.path().join("badchecks.json"), bad_stub).unwrap();
        let bad_report = validate_stub_dirs(&[bad_dir.path().to_path_buf()]);
        assert_eq!(bad_report.error_count(), 2, "{:?}", bad_report.problems);
    }

    #[test]
    fn package_specs_sorted_and_build_time_flags_are_sound() {
        assert!(
            PACKAGE_SPECS.windows(2).all(|w| w[0].name < w[1].name),
            "PACKAGE_SPECS must stay sorted for binary search"
        );
        for spec in &PACKAGE_SPECS {
            assert!(is_known_package(spec.name));
            let stub = spec.load();
            let has_injects = stub.functions.values().any(|sig| !sig.injects.is_empty());
            let has_captures_promise = stub.functions.values().any(|sig| {
                sig.eval
                    .values()
                    .any(|mode| matches!(mode, EvalMode::CapturesPromise))
            });
            let has_s3_methods = !stub.s3_methods.is_empty();
            let has_network_call = stub.functions.values().any(|sig| sig.network_call);
            let has_format_template = stub
                .functions
                .values()
                .any(|sig| sig.format_template.is_some());
            let has_eval = stub.functions.values().any(|sig| !sig.eval.is_empty())
                || stub.s3_methods.values().any(|sig| !sig.eval.is_empty());
            let has_schema_semantics = stub
                .functions
                .values()
                .any(FunctionSig::has_schema_semantics);
            let has_assertion = stub.functions.values().any(|sig| sig.assertion.is_some());

            if has_injects {
                assert!(package_has_injects(spec.name), "{}", spec.name);
                assert!(
                    packages_with_injects().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if has_captures_promise {
                assert!(package_has_captures_promise(spec.name), "{}", spec.name);
                assert!(
                    packages_with_captures_promise().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if has_s3_methods {
                assert!(package_has_s3_methods(spec.name), "{}", spec.name);
                assert!(
                    packages_with_s3_methods().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if stub.partial {
                assert!(spec.flags.partial, "{}", spec.name);
            }
            if has_network_call {
                assert!(package_has_network_call(spec.name), "{}", spec.name);
            }
            if has_format_template {
                assert!(package_has_format_template(spec.name), "{}", spec.name);
            }
            if has_eval {
                assert!(package_has_eval(spec.name), "{}", spec.name);
                assert!(packages_with_eval().contains(&spec.name), "{}", spec.name);
            }
            if has_schema_semantics {
                assert!(package_has_schema_semantics(spec.name), "{}", spec.name);
                assert!(
                    packages_with_schema_semantics().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if has_assertion {
                assert!(package_has_assertion(spec.name), "{}", spec.name);
                assert!(
                    packages_with_assertion().contains(&spec.name),
                    "{}",
                    spec.name
                );
            }
            if !stub.attaches.is_empty() {
                assert!(package_has_attaches(spec.name), "{}", spec.name);
            }
            if !stub.datasets.is_empty() {
                assert!(package_has_datasets(spec.name), "{}", spec.name);
            }
        }
        // Verify build-time EMBEDDED_EVAL_FUNCTIONS and
        // EMBEDDED_CAPTURES_PROMISE_FUNCTIONS match exact serde_json parse.
        let mut expected_eval: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        let mut expected_capture: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        let base = load_base_cached().expect("base");
        for (fn_name, sig) in &base.functions {
            if sig
                .eval
                .values()
                .any(|mode| *mode == EvalMode::CapturesPromise)
            {
                expected_capture
                    .entry(fn_name.clone())
                    .or_default()
                    .push("base");
            }
        }
        for spec in &PACKAGE_SPECS {
            let stub = spec.load();
            for (fn_name, sig) in &stub.functions {
                if !sig.eval.is_empty() {
                    expected_eval
                        .entry(fn_name.clone())
                        .or_default()
                        .push(spec.name);
                }
                if sig
                    .eval
                    .values()
                    .any(|mode| *mode == EvalMode::CapturesPromise)
                {
                    expected_capture
                        .entry(fn_name.clone())
                        .or_default()
                        .push(spec.name);
                }
            }
        }
        assert_eq!(EMBEDDED_EVAL_FUNCTIONS.len(), expected_eval.len());
        for (fn_name, pkgs) in &expected_eval {
            assert_eq!(
                embedded_eval_packages_for(fn_name),
                pkgs.as_slice(),
                "mismatch for eval function `{fn_name}`"
            );
        }
        assert_eq!(
            EMBEDDED_CAPTURES_PROMISE_FUNCTIONS.len(),
            expected_capture.len()
        );
        for (fn_name, mut pkgs) in expected_capture {
            pkgs.sort();
            pkgs.dedup();
            assert_eq!(
                embedded_captures_promise_packages_for(&fn_name),
                pkgs.as_slice(),
                "mismatch for captures_promise function `{fn_name}`"
            );
        }
        assert!(embedded_eval_packages_for("c").is_empty());
        assert!(embedded_eval_packages_for("print").is_empty());
        assert!(embedded_captures_promise_packages_for("c").is_empty());
    }

    #[test]
    fn cloned_or_mutated_typeshed_never_reads_stale_indexes() {
        // Warm cached indexes on the process-cached base stub first.
        let cached = load_base_cached().expect("base");
        assert!(!cached.has_ambient("__ry_test_ambient__"));
        assert!(!cached.has_schema_semantics_fn("__ry_test_schema__"));

        // Clone and mutate public fields both before and after querying.
        let mut cloned = cached.clone();
        assert!(!cloned.has_ambient("__ry_test_ambient__"));
        cloned.globals.ambient.push("__ry_test_ambient__".into());
        assert!(cloned.has_ambient("__ry_test_ambient__"));

        cloned
            .globals
            .s3_generics
            .push("__ry_test_generic__".into());
        assert!(cloned.has_s3_generic("__ry_test_generic__"));

        assert!(!cloned.has_schema_semantics_fn("__ry_test_schema__"));
        let mut sig = cloned.functions.values().next().expect("sig").clone();
        sig.schema_effect = Some(SchemaEffect::Join);
        cloned.functions.insert("__ry_test_schema__".into(), sig);
        assert!(cloned.has_schema_semantics_fn("__ry_test_schema__"));

        assert!(!cloned.has_schema_semantics_fn("__ry_test_mask__"));
        let mut mask_sig = cloned.functions.values().next().expect("sig").clone();
        mask_sig.schema_effect = None;
        mask_sig.eval.insert("x".into(), EvalMode::DataMask);
        cloned.functions.insert("__ry_test_mask__".into(), mask_sig);
        assert!(cloned.has_schema_semantics_fn("__ry_test_mask__"));

        let mut custom_stats = PackageNamespaceInventory::default();
        custom_stats.exports.insert("__ry_test_export__".into());
        cloned
            .standard_packages
            .insert("stats".into(), custom_stats);
        assert!(cloned.standard_package_has_export("stats", "__ry_test_export__"));
        assert!(!cloned.standard_package_has_export("stats", "__ry_test_export_2__"));
        cloned
            .standard_packages
            .get_mut("stats")
            .unwrap()
            .exports
            .insert("__ry_test_export_2__".into());
        assert!(cloned.standard_package_has_export("stats", "__ry_test_export_2__"));
    }
}
