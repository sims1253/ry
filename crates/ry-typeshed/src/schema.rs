//! Serializable schema types for R typeshed stubs, shared between runtime
//! parsing (`src/lib.rs`) and build-time compilation (`build.rs`).

use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer, StrDeserializer};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Which claims of a [`FunctionSig`] are degraded: return type claims,
/// parameter type claims, or both.
#[derive(Clone, Debug)]
struct DegradedClaims {
    return_type: bool,
    params: bool,
    used: Arc<AtomicBool>,
}

/// The degraded mark on a [`FunctionSig`]: absent on an audited signature, and
/// on a degraded one the degraded claim mask plus a flag shared by the whole
/// degraded stub set, which every read of a degraded claim sets. Marks never
/// take part in equality.
#[derive(Clone, Debug, Default)]
pub struct DegradedMark(Option<DegradedClaims>);

impl DegradedMark {
    pub(crate) fn all(used: &Arc<AtomicBool>) -> Self {
        Self(Some(DegradedClaims {
            return_type: true,
            params: true,
            used: Arc::clone(used),
        }))
    }

    pub(crate) fn claims(return_type: bool, params: bool, used: &Arc<AtomicBool>) -> Self {
        if !return_type && !params {
            return Self(None);
        }
        Self(Some(DegradedClaims {
            return_type,
            params,
            used: Arc::clone(used),
        }))
    }

    pub(crate) fn consult_return(&self) -> bool {
        self.0.as_ref().is_some_and(|claims| {
            if claims.return_type {
                claims.used.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        })
    }

    pub(crate) fn consult_params(&self) -> bool {
        self.0.as_ref().is_some_and(|claims| {
            if claims.params {
                claims.used.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        })
    }
}

impl PartialEq for DegradedMark {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for DegradedMark {}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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
        modes: BTreeMap<AtomicMode, InputModeOutcome>,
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
    pub columns: BTreeMap<String, JsonRType>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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
    pub eval: BTreeMap<String, EvalMode>,
    #[serde(default)]
    pub force: Option<ForceSpec>,
    /// Formals whose expressions support tidy-evaluation injection.
    #[serde(default)]
    pub injection: BTreeMap<String, InjectionMode>,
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
    /// [`FunctionSig::is_return_degraded`] or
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

/// One `s3_methods` entry: the `(generic, class)` key that becomes the
/// BTreeMap key, plus the shared signature shape.
///
/// `deny_unknown_fields` here is load-bearing. Under `flatten` serde
/// ignores that attribute on the flattened struct, so only this one
/// rejects an unknown field.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawS3Method {
    pub(crate) generic: String,
    pub(crate) class: String,
    #[serde(flatten)]
    pub(crate) signature: FunctionSig,
}

/// Reject duplicate JSON keys before they can overwrite a signature.
pub(crate) struct RawFunctions(pub(crate) BTreeMap<String, FunctionSig>);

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawFile {
    #[serde(default)]
    pub(crate) schema_version: Option<String>,
    #[serde(default)]
    pub(crate) package: Option<String>,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) partial: bool,
    #[serde(default)]
    pub(crate) provenance: Option<ProvenanceTier>,
    #[serde(default)]
    pub(crate) exports_complete: bool,
    pub(crate) functions: RawFunctions,
    #[serde(default)]
    pub(crate) globals: Globals,
    #[serde(default)]
    pub(crate) datasets: BTreeMap<String, JsonRType>,
    #[serde(default)]
    pub(crate) s3_methods: Vec<RawS3Method>,
    #[serde(default)]
    pub(crate) attaches: Vec<String>,
    #[serde(default)]
    pub(crate) standard_packages: BTreeMap<String, PackageNamespaceInventory>,
}
