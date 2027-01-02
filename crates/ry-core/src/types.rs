//! R type lattice.
//!
//! Models what R's `typeof()` would return, plus length, class, and,
//! where known, a column schema, a function signature, union members, and
//! bounded value facts (exact numeric bounds and NA provenance, see
//! [`ValueFacts`]). This is intentionally coarser than R's
//! actual semantics: S4 and RC are stubbed, environments and language
//! objects carry no contents model, and "unknown" (`Mode::Opaque`) is used
//! whenever inference gives up (e.g. function call whose signature is not in
//! the typeshed).

use std::fmt;
use std::sync::Arc;

use crate::ast::BinOpKind;

mod class;
mod columns;
mod facts;
mod length;
mod mode;

pub use class::*;
pub use columns::*;
pub use facts::*;
pub use length::*;
pub use mode::*;

/// Inferred signature for a function value (closures returned from
/// function factories, curried helpers, etc.).
///
/// This is v1's answer to R closures without a full dependent type
/// system. The checker walks a function literal's body, collects its
/// return types, and stores the joined result here. The signature is
/// attached to a `Mode::Function` `RType` via the `fn_sig` field so
/// callers can resolve indirect calls like `f <- make_counter();
/// f()`.
///
/// Scope limits (see `ry-checker/src/lib.rs` for the implementation):
///   * Maximum nesting depth: 3 levels of closures. Deeper nests get
///     `fn_sig = None` (opaque).
///   * Captured bindings are snapshotted at the point where the inner
///     function is inferred. Closures that close over mutable state
///     (reassigned in the body) get opaque for the captured binding.
///   * `params` carries positional inferred-or-default types and may be
///     shorter than the real arity (we only fill entries we can infer).
///
/// Stored behind an `Arc` on `RType` (see `RType::fn_sig`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSignature {
    /// Positional parameter types the checker could infer from
    /// defaults or call sites. May be shorter than the real arity;
    /// missing entries are treated as opaque by callers.
    pub params: Vec<RType>,
    /// Joined return type of the function body. `RType::unknown()` if the
    /// body gave us nothing to work with.
    pub return_type: Box<RType>,
}

/// Rare / heap-backed payload of an [`RType`]. Plain atomic types, numeric
/// literals, `c(1, 2)` numeric vectors, `NULL`, `NA`, and `unknown` keep
/// `extra: None` so they fit in 32 bytes inline with zero heap allocations
/// and zero `Arc` refcount operations on clone or drop.
#[derive(Debug, Clone, Eq, Default)]
struct RTypeExtra {
    class_data: Option<Arc<class::ClassData>>,
    columns: Option<Arc<ColumnSchema>>,
    fn_sig: Option<Arc<FunctionSignature>>,
    members: Option<Arc<[RType]>>,
    string_values: Option<Arc<[Arc<str>]>>,
    /// Only populated when `length_tag` is `LEN_KNOWN_LARGE` or `LEN_AT_LEAST_LARGE`.
    large_length: usize,
}

impl RTypeExtra {
    #[inline]
    fn is_empty(&self) -> bool {
        self.class_data.is_none()
            && self.columns.is_none()
            && self.fn_sig.is_none()
            && self.members.is_none()
            && self.string_values.is_none()
            && self.large_length == 0
    }
}

impl PartialEq for RTypeExtra {
    fn eq(&self, other: &Self) -> bool {
        self.large_length == other.large_length
            && opt_arc_eq(&self.class_data, &other.class_data)
            && opt_arc_eq(&self.columns, &other.columns)
            && opt_arc_eq(&self.fn_sig, &other.fn_sig)
            && self.string_values == other.string_values
            && match (&self.members, &other.members) {
                (Some(left), Some(right)) => {
                    Arc::ptr_eq(left, right) || pair_members_by(left, right, RType::eq).is_some()
                }
                (None, None) => true,
                _ => false,
            }
    }
}

#[inline]
fn opt_arc_eq<T: PartialEq>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(l), Some(r)) => Arc::ptr_eq(l, r) || l == r,
        _ => false,
    }
}

const LEN_ZERO: u8 = 0;
const LEN_ONE: u8 = 1;
const LEN_KNOWN: u8 = 2;
const LEN_UNKNOWN: u8 = 3;
const LEN_NONEMPTY: u8 = 4;
const LEN_AT_LEAST: u8 = 5;
const LEN_KNOWN_LARGE: u8 = 6;
const LEN_AT_LEAST_LARGE: u8 = 7;

const FACTS_HAS_BOUNDS: u8 = 0x01;
const FACTS_ALL_KNOWN: u8 = 0x02;
const FACTS_PRIOR_NA: u8 = 0x04;
const FACTS_NEW_NA_SHIFT: u8 = 3;
const FACTS_NEW_NA_MASK: u8 = 0x18;
const FACTS_NON_FUNCTION: u8 = 0x20;

#[inline]
const fn pack_facts_flags(facts: ValueFacts) -> u8 {
    let new_na = match facts.new_na {
        NewNaProvenance::None => 0,
        NewNaProvenance::Possible => 1,
        NewNaProvenance::ProvenContains => 2,
        NewNaProvenance::ProvenOnly => 3,
    };
    (if facts.numeric_bounds.is_some() {
        FACTS_HAS_BOUNDS
    } else {
        0
    }) | (if facts.all_values_known {
        FACTS_ALL_KNOWN
    } else {
        0
    }) | (if facts.prior_na { FACTS_PRIOR_NA } else { 0 })
        | (new_na << FACTS_NEW_NA_SHIFT)
        | (if facts.non_function {
            FACTS_NON_FUNCTION
        } else {
            0
        })
}

#[inline]
const fn unpack_facts(flags: u8, numeric_bounds: (u64, u64)) -> ValueFacts {
    let new_na = match (flags & FACTS_NEW_NA_MASK) >> FACTS_NEW_NA_SHIFT {
        1 => NewNaProvenance::Possible,
        2 => NewNaProvenance::ProvenContains,
        3 => NewNaProvenance::ProvenOnly,
        _ => NewNaProvenance::None,
    };
    ValueFacts {
        numeric_bounds: if (flags & FACTS_HAS_BOUNDS) != 0 {
            Some(numeric_bounds)
        } else {
            None
        },
        all_values_known: (flags & FACTS_ALL_KNOWN) != 0,
        prior_na: (flags & FACTS_PRIOR_NA) != 0,
        new_na,
        non_function: (flags & FACTS_NON_FUNCTION) != 0,
    }
}

/// A fully-described R type at the granularity v1 cares about. Includes
/// an optional S3 class vector and an optional record schema (data
/// frame columns, named list shape); arithmetic / comparison strip the
/// class and schema (matching R), and control-flow `join` keeps both
/// only when both sides agree.
///
/// `RType` is 32 bytes inline (`Clone`, not `Copy`): plain types, numeric
/// literals, `c(...)` numeric vectors, and `unknown` hold `extra: None`
/// and perform zero heap allocations and zero atomic refcount ops on clone
/// or drop.
///
/// Equality treats union members as a set: `join` keeps members in the
/// order the branches were seen, for messages, but `a.join(b)` must equal
/// `b.join(a)` so the fixpoint loop converges on the same type either way.
#[derive(Clone, Eq)]
pub struct RType {
    pub mode: Mode,
    length_tag: u8,
    class_flags: u8,
    facts_flags: u8,
    length_val: u32,
    numeric_bounds: (u64, u64),
    extra: Option<Arc<RTypeExtra>>,
}

impl fmt::Debug for RType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RType")
            .field("mode", &self.mode)
            .field("length", &self.length())
            .field("class", &self.class())
            .field("columns", &self.columns())
            .field("fn_sig", &self.fn_sig())
            .field("members", &self.members())
            .field("value_facts", &self.value_facts())
            .field("string_values", &self.string_values())
            .finish()
    }
}

impl PartialEq for RType {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if self.mode != other.mode
            || self.length_tag != other.length_tag
            || self.length_val != other.length_val
            || !class::flags_eq(self.class_flags, other.class_flags)
            || self.facts_flags != other.facts_flags
            || self.numeric_bounds != other.numeric_bounds
        {
            return false;
        }
        match (&self.extra, &other.extra) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        }
    }
}

/// For each member of `left`, the index of a distinct member of `right`
/// that `matches` it, or `None` when the lists do not pair up one to one.
/// No union repeats a shape (see [`merge_repeated_shapes`]), so a match is
/// unique; using each right-hand member at most once keeps the pairing one
/// to one even so.
fn pair_members_by(
    left: &[RType],
    right: &[RType],
    matches: impl Fn(&RType, &RType) -> bool,
) -> Option<Vec<usize>> {
    if left.len() != right.len() {
        return None;
    }
    let mut used = vec![false; right.len()];
    left.iter()
        .map(|member| {
            let index = (0..right.len()).find(|&i| !used[i] && matches(member, &right[i]))?;
            used[index] = true;
            Some(index)
        })
        .collect()
}

/// [`pair_members_by`] on shape, for `same_shape` and `merge_same_shape`.
fn pair_members(left: &[RType], right: &[RType]) -> Option<Vec<usize>> {
    pair_members_by(left, right, RType::same_shape)
}

/// Maximum number of distinct members in a union. Beyond this, `join`
/// gives up and collapses to `RType::unknown()` (matching ty's approach
/// to large literal unions). 4 is enough for the common control-flow
/// merges without letting pathological joins explode.
pub const MAX_UNION_MEMBERS: usize = 4;

/// Maximum number of distinct string literals tracked in a closed `enum` set
/// (#818). Joining beyond this cap widens to unconstrained `character`.
pub const MAX_STRING_VALUES: usize = 32;

/// Commutative, associative, idempotent join of two closed string-literal sets.
fn join_string_values(
    left: Option<&[Arc<str>]>,
    right: Option<&[Arc<str>]>,
) -> Option<Arc<[Arc<str>]>> {
    let (Some(left), Some(right)) = (left, right) else {
        return None;
    };
    let mut merged: Vec<Arc<str>> = Vec::with_capacity(left.len() + right.len());
    merged.extend(left.iter().cloned());
    merged.extend(right.iter().cloned());
    merged.sort();
    merged.dedup();
    (!merged.is_empty() && merged.len() <= MAX_STRING_VALUES).then(|| Arc::from(merged))
}

impl RType {
    #[inline]
    fn extra_mut(&mut self) -> &mut RTypeExtra {
        Arc::make_mut(
            self.extra
                .get_or_insert_with(|| Arc::new(RTypeExtra::default())),
        )
    }

    #[inline]
    fn prune_extra(&mut self) {
        if self.extra.as_ref().is_some_and(|e| e.is_empty()) {
            self.extra = None;
        }
    }

    /// Length of the value.
    #[inline]
    pub fn length(&self) -> Length {
        match self.length_tag {
            LEN_ZERO => Length::Zero,
            LEN_ONE => Length::One,
            LEN_KNOWN => Length::Known(self.length_val as usize),
            LEN_UNKNOWN => Length::Unknown,
            LEN_NONEMPTY => Length::Nonempty,
            LEN_AT_LEAST => Length::AtLeast(self.length_val as usize),
            LEN_KNOWN_LARGE => Length::Known(self.extra.as_ref().map_or(0, |e| e.large_length)),
            LEN_AT_LEAST_LARGE => {
                Length::AtLeast(self.extra.as_ref().map_or(0, |e| e.large_length))
            }
            _ => Length::Unknown,
        }
    }

    /// Replace this type's length in place.
    #[inline]
    pub fn set_length(&mut self, length: Length) {
        let was_large = matches!(self.length_tag, LEN_KNOWN_LARGE | LEN_AT_LEAST_LARGE);
        match length {
            Length::Zero => {
                self.length_tag = LEN_ZERO;
                self.length_val = 0;
            }
            Length::One => {
                self.length_tag = LEN_ONE;
                self.length_val = 0;
            }
            Length::Known(n) => {
                if let Ok(small) = u32::try_from(n) {
                    self.length_tag = LEN_KNOWN;
                    self.length_val = small;
                } else {
                    self.length_tag = LEN_KNOWN_LARGE;
                    self.length_val = 0;
                    self.extra_mut().large_length = n;
                    return;
                }
            }
            Length::Unknown => {
                self.length_tag = LEN_UNKNOWN;
                self.length_val = 0;
            }
            Length::Nonempty => {
                self.length_tag = LEN_NONEMPTY;
                self.length_val = 0;
            }
            Length::AtLeast(n) => {
                if let Ok(small) = u32::try_from(n) {
                    self.length_tag = LEN_AT_LEAST;
                    self.length_val = small;
                } else {
                    self.length_tag = LEN_AT_LEAST_LARGE;
                    self.length_val = 0;
                    self.extra_mut().large_length = n;
                    return;
                }
            }
        }
        if was_large && let Some(extra) = self.extra.as_mut() {
            Arc::make_mut(extra).large_length = 0;
            self.prune_extra();
        }
    }

    /// Return a copy of `self` with its length replaced.
    #[inline]
    pub fn with_length(mut self, length: Length) -> Self {
        self.set_length(length);
        self
    }

    /// Borrowed view of the S3 class vector.
    #[inline]
    pub fn class(&self) -> ClassRef<'_> {
        ClassRef {
            flags: self.class_flags,
            data: self.extra.as_ref().and_then(|e| e.class_data.as_ref()),
        }
    }

    /// Owned copy of the S3 class vector (O(1) `Arc` clone when classed,
    /// zero-cost when classless or unknown).
    #[inline]
    pub fn class_owned(&self) -> ClassVector {
        self.class().to_owned()
    }

    /// Replace the S3 class vector in place.
    #[inline]
    pub fn set_class(&mut self, class: ClassVector) {
        self.class_flags = class.flags;
        match class.data {
            Some(data) => {
                self.extra_mut().class_data = Some(data);
            }
            None => {
                if self.extra.as_ref().is_some_and(|e| e.class_data.is_some()) {
                    Arc::make_mut(self.extra.as_mut().unwrap()).class_data = None;
                    self.prune_extra();
                }
            }
        }
    }

    /// Return a copy of `self` with the S3 class vector replaced.
    #[inline]
    pub fn with_class(mut self, class: ClassVector) -> Self {
        self.set_class(class);
        self
    }

    #[inline]
    pub fn set_class_storage_proxy(&mut self, value: bool) {
        self.class_flags = class::flags_set_storage_proxy(self.class_flags, value);
    }

    #[inline]
    pub fn set_class_guarded(&mut self, value: bool) {
        self.class_flags = class::flags_set_guarded(self.class_flags, value);
    }

    #[inline]
    pub fn clear_s4_instance(&mut self) {
        if self
            .extra
            .as_ref()
            .and_then(|e| e.class_data.as_ref())
            .is_some_and(|d| d.s4_instance.is_some())
        {
            let extra = Arc::make_mut(self.extra.as_mut().unwrap());
            if let Some(data) = extra.class_data.as_mut() {
                Arc::make_mut(data).s4_instance = None;
                if class::flags_len(self.class_flags) == 0 {
                    extra.class_data = None;
                }
            }
            self.prune_extra();
        }
    }

    /// Optional record schema for data frames and named lists.
    #[inline]
    pub fn columns(&self) -> Option<&Arc<ColumnSchema>> {
        self.extra.as_ref().and_then(|e| e.columns.as_ref())
    }

    /// Replace the column schema in place.
    #[inline]
    pub fn set_columns(&mut self, schema: Option<Arc<ColumnSchema>>) {
        match schema {
            Some(schema) => {
                self.extra_mut().columns = Some(schema);
            }
            None => {
                if self.extra.as_ref().is_some_and(|e| e.columns.is_some()) {
                    Arc::make_mut(self.extra.as_mut().unwrap()).columns = None;
                    self.prune_extra();
                }
            }
        }
    }

    /// Mutable access to the column schema if present (copy-on-write).
    #[inline]
    pub fn columns_mut(&mut self) -> Option<&mut ColumnSchema> {
        if self.extra.as_ref().is_some_and(|e| e.columns.is_some()) {
            let extra = Arc::make_mut(self.extra.as_mut().unwrap());
            extra.columns.as_mut().map(Arc::make_mut)
        } else {
            None
        }
    }

    /// Return a copy of `self` with the column schema replaced.
    #[inline]
    pub fn with_columns(mut self, schema: Arc<ColumnSchema>) -> Self {
        self.set_columns(Some(schema));
        self
    }

    /// Optional inferred signature for `Mode::Function` values.
    #[inline]
    pub fn fn_sig(&self) -> Option<&Arc<FunctionSignature>> {
        self.extra.as_ref().and_then(|e| e.fn_sig.as_ref())
    }

    /// Replace the function signature in place.
    #[inline]
    pub fn set_fn_sig(&mut self, sig: Option<Arc<FunctionSignature>>) {
        match sig {
            Some(sig) => {
                self.extra_mut().fn_sig = Some(sig);
            }
            None => {
                if self.extra.as_ref().is_some_and(|e| e.fn_sig.is_some()) {
                    Arc::make_mut(self.extra.as_mut().unwrap()).fn_sig = None;
                    self.prune_extra();
                }
            }
        }
    }

    /// Return a copy of `self` with the function signature replaced.
    /// Only meaningful when `mode` is `Mode::Function`; on other modes
    /// the signature is silently dropped (arithmetic / comparison clear
    /// it).
    #[inline]
    pub fn with_fn_sig(mut self, sig: Arc<FunctionSignature>) -> Self {
        self.set_fn_sig(Some(sig));
        self
    }

    /// Members of a union type (`mode == Mode::Union`). `None` for all
    /// non-union types.
    #[inline]
    pub fn members(&self) -> Option<&Arc<[RType]>> {
        self.extra.as_ref().and_then(|e| e.members.as_ref())
    }

    /// Replace the union member list in place.
    #[inline]
    pub fn set_members(&mut self, members: Option<Arc<[RType]>>) {
        match members {
            Some(members) => {
                self.extra_mut().members = Some(members);
            }
            None => {
                if self.extra.as_ref().is_some_and(|e| e.members.is_some()) {
                    Arc::make_mut(self.extra.as_mut().unwrap()).members = None;
                    self.prune_extra();
                }
            }
        }
    }

    /// Bounded value evidence for numeric coercion.
    #[inline]
    pub fn value_facts(&self) -> ValueFacts {
        unpack_facts(self.facts_flags, self.numeric_bounds)
    }

    /// Replace bounded value evidence in place.
    #[inline]
    pub fn set_value_facts(&mut self, facts: ValueFacts) {
        self.facts_flags = pack_facts_flags(facts);
        self.numeric_bounds = facts.numeric_bounds.unwrap_or((0, 0));
    }

    /// Mutate bounded value evidence in place.
    #[inline]
    pub fn update_value_facts(&mut self, update: impl FnOnce(&mut ValueFacts)) {
        let mut facts = self.value_facts();
        update(&mut facts);
        self.set_value_facts(facts);
    }

    #[inline]
    pub fn with_value_facts(mut self, facts: ValueFacts) -> Self {
        self.set_value_facts(facts);
        self
    }

    /// Fast predicate for `value_facts().non_function`.
    #[inline]
    pub fn is_non_function(&self) -> bool {
        (self.facts_flags & FACTS_NON_FUNCTION) != 0
    }

    /// Closed set of possible string literal values, if known (#818).
    #[inline]
    pub fn string_values(&self) -> Option<&[Arc<str>]> {
        self.extra.as_ref().and_then(|e| e.string_values.as_deref())
    }

    /// Owned `Arc` slice of closed string literal values, if known.
    #[inline]
    pub fn string_values_arc(&self) -> Option<&Arc<[Arc<str>]>> {
        self.extra.as_ref().and_then(|e| e.string_values.as_ref())
    }

    /// Replace the closed string literal values in place.
    #[inline]
    pub fn set_string_values(&mut self, values: Option<Arc<[Arc<str>]>>) {
        match values {
            Some(values) => {
                self.extra_mut().string_values = Some(values);
            }
            None => {
                if self
                    .extra
                    .as_ref()
                    .is_some_and(|e| e.string_values.is_some())
                {
                    Arc::make_mut(self.extra.as_mut().unwrap()).string_values = None;
                    self.prune_extra();
                }
            }
        }
    }

    /// Compare type structure without allocating or comparing value evidence.
    fn same_shape(&self, other: &Self) -> bool {
        if self.mode != other.mode
            || self.length_tag != other.length_tag
            || self.length_val != other.length_val
            || !class::flags_eq(self.class_flags, other.class_flags)
        {
            return false;
        }
        let (left_extra, right_extra) = match (&self.extra, &other.extra) {
            (None, None) => return true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => return true,
            (l, r) => (l.as_deref(), r.as_deref()),
        };
        if left_extra.map_or(0, |e| e.large_length) != right_extra.map_or(0, |e| e.large_length) {
            return false;
        }
        if !opt_arc_eq(
            &left_extra.and_then(|e| e.class_data.clone()),
            &right_extra.and_then(|e| e.class_data.clone()),
        ) {
            return false;
        }
        let columns = match (
            left_extra.and_then(|e| e.columns.as_ref()),
            right_extra.and_then(|e| e.columns.as_ref()),
        ) {
            (Some(left), Some(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.complete == right.complete
                        && left.locally_constructed == right.locally_constructed
                        && left.columns.len() == right.columns.len()
                        && left.columns.iter().zip(&right.columns).all(
                            |((name, ty), (other_name, other_ty))| {
                                name == other_name && ty.same_shape(other_ty)
                            },
                        ))
            }
            (None, None) => true,
            _ => false,
        };
        if !columns {
            return false;
        }
        let signature = match (
            left_extra.and_then(|e| e.fn_sig.as_ref()),
            right_extra.and_then(|e| e.fn_sig.as_ref()),
        ) {
            (Some(left), Some(right)) => {
                Arc::ptr_eq(left, right)
                    || (left.params.len() == right.params.len()
                        && left
                            .params
                            .iter()
                            .zip(&right.params)
                            .all(|(ty, other_ty)| ty.same_shape(other_ty))
                        && left.return_type.same_shape(&right.return_type))
            }
            (None, None) => true,
            _ => false,
        };
        if !signature {
            return false;
        }
        match (
            left_extra.and_then(|e| e.members.as_ref()),
            right_extra.and_then(|e| e.members.as_ref()),
        ) {
            (Some(left), Some(right)) => {
                Arc::ptr_eq(left, right) || pair_members(left, right).is_some()
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn merge_same_shape(mut self, other: &Self) -> Self {
        if &self == other {
            return self;
        }
        self.set_value_facts(self.value_facts().join(other.value_facts()));
        let merged_strings = join_string_values(self.string_values(), other.string_values());
        self.set_string_values(merged_strings);
        if let (Some(left), Some(right)) = (self.columns().cloned(), other.columns()) {
            let mut schema = (*left).clone();
            for ((_, ty), (_, other_ty)) in schema.columns.iter_mut().zip(&right.columns) {
                *ty = ty.clone().merge_same_shape(other_ty);
            }
            self.set_columns(Some(Arc::new(schema)));
        }
        if let (Some(left), Some(right)) = (self.fn_sig().cloned(), other.fn_sig()) {
            let mut signature = (*left).clone();
            for (ty, other_ty) in signature.params.iter_mut().zip(&right.params) {
                *ty = ty.clone().merge_same_shape(other_ty);
            }
            signature.return_type = Box::new(
                signature
                    .return_type
                    .clone()
                    .merge_same_shape(&right.return_type),
            );
            self.set_fn_sig(Some(Arc::new(signature)));
        }
        if let (Some(left), Some(right)) = (self.members().cloned(), other.members())
            && let Some(pairs) = pair_members(&left, right)
        {
            let merged: Arc<[RType]> = Arc::from(
                left.iter()
                    .zip(pairs)
                    .map(|(a, b)| a.clone().merge_same_shape(&right[b]))
                    .collect::<Vec<_>>(),
            );
            self.extra_mut().members = Some(merged);
        }
        self
    }

    /// The opaque "unknown" type: opaque mode, unknown length, no class
    /// or schema. Used whenever inference gives up.
    #[inline]
    pub const fn unknown() -> RType {
        RType {
            mode: Mode::Opaque,
            length_tag: LEN_UNKNOWN,
            class_flags: class::UNKNOWN_CLASS_FLAGS,
            facts_flags: 0,
            length_val: 0,
            numeric_bounds: (0, 0),
            extra: None,
        }
    }

    #[inline]
    pub fn new(mode: Mode, length: Length) -> Self {
        let mut ty = RType {
            mode,
            length_tag: LEN_UNKNOWN,
            class_flags: class::EMPTY_CLASS_FLAGS,
            facts_flags: 0,
            length_val: 0,
            numeric_bounds: (0, 0),
            extra: None,
        };
        ty.set_length(length);
        ty
    }

    /// A scalar literal of the given mode.
    #[inline]
    pub const fn scalar(mode: Mode) -> Self {
        RType {
            mode,
            length_tag: LEN_ONE,
            class_flags: class::EMPTY_CLASS_FLAGS,
            facts_flags: 0,
            length_val: 0,
            numeric_bounds: (0, 0),
            extra: None,
        }
    }

    /// Attach a singleton closed string-literal value to a character type (#818).
    pub fn with_string_literal(mut self, value: &str) -> Self {
        if self.mode == Mode::Character {
            self.set_string_values(Some(Arc::from([Arc::from(value)])));
        }
        self
    }

    /// Attach a closed sorted deduplicated string-literal set (`enum`) to a
    /// character type (#818). Empty sets or sets above [`MAX_STRING_VALUES`]
    /// widen to unconstrained character (`None`).
    pub fn with_string_values<I, S>(mut self, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        if self.mode == Mode::Character {
            let mut set: Vec<Arc<str>> =
                values.into_iter().map(|s| Arc::from(s.as_ref())).collect();
            set.sort();
            set.dedup();
            self.set_string_values(
                (!set.is_empty() && set.len() <= MAX_STRING_VALUES).then(|| Arc::from(set)),
            );
        }
        self
    }

    /// Checked constructor for a `Mode::Union` type. All union construction
    /// must go through here so a malformed union (`mode == Union`,
    /// `members == None`) cannot be built. Downstream inference relies on
    /// every union carrying its members when distributing operations.
    ///
    /// Panics (debug) / silently degrades (release) on an empty member list,
    /// since a union of nothing has no sound rendering. A single-member input
    /// collapses to that member (so "all *multi-member* union construction
    /// goes through here"; a 1-member call is an identity).
    pub fn union(members: Arc<[RType]>) -> Self {
        debug_assert!(
            !members.is_empty(),
            "RType::union requires at least one member"
        );
        if members.is_empty() {
            return RType::unknown();
        }
        // Merge repeated shapes so member pairing in `same_shape`, `==`, and
        // `join` is unique.
        let members: Arc<[RType]> = if members
            .iter()
            .enumerate()
            .any(|(i, m)| members[..i].iter().any(|n| n.same_shape(m)))
        {
            Arc::from(merge_repeated_shapes(members.iter().cloned()))
        } else {
            members
        };
        if members.len() == 1 {
            return (*members.first().unwrap()).clone();
        }
        // Length: least upper bound across members — the common
        // length when they all agree, the weaker lower bound when
        // they prove different ones, else Unknown.
        let length = members
            .iter()
            .map(RType::length)
            .reduce(|a, b| a.join(b))
            .unwrap_or(Length::Unknown);
        let mut out = RType::new(Mode::Union, length);
        out.extra_mut().members = Some(members);
        out
    }

    /// Primitive arithmetic after method dispatch. Division and powers promote
    /// integer results to double; remainder and integer division reject
    /// nonempty complex operands. Non-arithmetic operators return `None`.
    ///
    /// Union semantics: distribute over members; the op errors ONLY if every
    /// member-pair errors.
    pub fn arith_for(self, rhs: RType, op: BinOpKind) -> Option<RType> {
        if !op.is_arithmetic() {
            return None;
        }
        distribute(self, rhs, |a, b| a.arith_atomic(b, op))
    }

    /// Atomic (non-union) arithmetic; called per-member by `arith`'s
    /// distributor.
    fn arith_atomic(self, rhs: RType, op: BinOpKind) -> Option<RType> {
        // A union member reaches here without S3 dispatch. An environment's
        // class is never proven empty, and a classed or unknown-class operand
        // on either side may own an `Ops` method, so only a pair of classless
        // operands can prove a language error. Both checks precede the raw
        // rule: `if (p) new.env() else 1L` plus a raw value may dispatch.
        if self.mode == Mode::Environment
            || rhs.mode == Mode::Environment
            || ((self.mode == Mode::Language || rhs.mode == Mode::Language)
                && !(self.class().is_classless() && rhs.class().is_classless()))
        {
            return Some(RType::unknown());
        }
        let mut mode = self.mode.arith_result(rhs.mode)?;
        let self_len = self.length();
        let rhs_len = rhs.length();
        // R returns a zero-length vector when one operand is NULL (e.g.
        // `NULL + 1` -> `numeric(0)`); model the length as Zero in that
        // case, overriding the normal recycling rule.
        let length = match (self.mode, rhs.mode) {
            (Mode::Null, _) | (_, Mode::Null) => Length::Zero,
            _ => self_len.binary(rhs_len),
        };
        if matches!(op, BinOpKind::Div | BinOpKind::Pow) && mode == Mode::Integer {
            mode = Mode::Double;
        }
        if matches!(op, BinOpKind::Mod | BinOpKind::IDiv)
            && (self.mode == Mode::Complex || rhs.mode == Mode::Complex)
            && length != Length::Zero
        {
            let nonempty = |length| {
                matches!(
                    length,
                    Length::One | Length::Known(1..) | Length::Nonempty | Length::AtLeast(_)
                )
            };
            if nonempty(self_len) && nonempty(rhs_len) {
                return None;
            }
            // Empty complex arithmetic succeeds before R checks the operator.
            // An unknown length cannot prove that the call reaches the error.
            return Some(RType::unknown());
        }
        // R's primitive copies the class attribute of the longer operand, but
        // a classed operand may own an `Ops` method that this storage model
        // cannot see, and an unknown class may be either. Only two classless
        // operands prove the result classless; the checker applies the
        // primitive retention rule once it has ruled out dispatch.
        let class_flags = if self.class().is_classless() && rhs.class().is_classless() {
            if self.class().is_storage_proxy() || rhs.class().is_storage_proxy() {
                class::STORAGE_PROXY_CLASS_FLAGS
            } else {
                class::EMPTY_CLASS_FLAGS
            }
        } else {
            class::UNKNOWN_CLASS_FLAGS
        };
        let mut out = RType::new(mode, length);
        out.class_flags = class_flags;
        Some(out)
    }

    /// Comparison operators return plain logical values (no class, no
    /// schema). Like `arith`, distributes over union members.
    pub fn compare(self, rhs: RType) -> Option<RType> {
        distribute(self, rhs, |a, b| a.compare_atomic(b))
    }

    fn compare_atomic(self, rhs: RType) -> Option<RType> {
        let mode = self.mode.compare_result(rhs.mode)?;
        let length = self.length().binary(rhs.length());
        Some(RType::new(mode, length))
    }

    /// Join (least upper bound) of two types, used when control flow
    /// merges: e.g. the result of `if (cond) x else y`.
    ///
    /// R NEVER coerces at a control-flow merge. If
    /// the two branches have the same type, that type wins. Otherwise
    /// we build an honest **union** of the two (deduplicated, capped at
    /// `MAX_UNION_MEMBERS`, collapsing to `RType::unknown()` beyond the
    /// cap).
    ///
    /// Unknown is absorbing: joining anything with unknown yields unknown,
    /// keeping only a length above one and `non_function` when both sides
    /// prove them.
    /// Known environment and language values join like any other mode.
    ///
    /// The S3 class vector, column schema, and function signature are
    /// preserved only when both sides agree exactly; otherwise dropped.
    pub fn join(self, other: RType) -> RType {
        if self.mode.is_unknown() || other.mode.is_unknown() {
            // A length above one that both sides prove survives the
            // unknown mode (issue #838). Weaker lengths (`Nonempty`)
            // stay unknown, as before, so ordinary opaque joins keep
            // their type; only the bounds RY001/RY002 read are kept.
            let length = self.length().join(other.length());
            let non_function = self.is_non_function() && other.is_non_function();
            let mut out = RType::unknown();
            if length.proven_above_one() {
                out.set_length(length);
            }
            if non_function {
                out.facts_flags = FACTS_NON_FUNCTION;
            }
            return out;
        }
        // Equality ignores the export-only proxy marker; keep it from either side.
        let proxy = self.class().is_storage_proxy() || other.class().is_storage_proxy();
        let mut joined = if self == other {
            self
        } else if self.same_shape(&other) {
            self.merge_same_shape(&other)
        } else {
            return union_of(self, other);
        };
        if proxy {
            joined.set_class_storage_proxy(true);
        }
        joined
    }

    /// Element type of an iterable used in `for (var in iter)`. For an
    /// atomic vector this is a length-1 value of the same mode; for a
    /// list it is a length-1 list; for opaque input it stays opaque.
    /// The class and column schema are dropped: iterating over a classed
    /// vector such as a `Date` yields the bare elements in R. A factor is
    /// the exception: `for` reads it through `asCharacterFactor`, so each
    /// element is a level string. R refuses class `"factor"` on anything
    /// but integer storage, and `structure()` converts a double to integer
    /// for it, so only an integer or double whose class is unknown, or only
    /// guarded, may be a factor and claims no element mode (#861).
    ///
    /// `NULL` has no elements: neither a `for` body nor a callback ever
    /// runs over one, so a `NULL` claims nothing (unknown) and a `NULL`
    /// union member contributes nothing -- the elements of `names(x)`
    /// (`character | NULL`) are length-1 strings.
    ///
    /// For a `Mode::Union`, the element type is the union of each non-NULL
    /// member's element type. Distributing -- rather than passing
    /// `Mode::Union` through the `_` arm and building a malformed union
    /// with `members: None` -- is what stops `for (x in if(...) TRUE else
    /// 1L) { if (x) ... }` from reporting `union[]` as the condition.
    pub fn element(&self) -> RType {
        match self.mode {
            Mode::Null => RType::unknown(),
            m if m.is_unknown_or_non_vector() => RType::unknown(),
            Mode::List => {
                // `[[`-style element extraction from a list yields the
                // UNWRAPPED element, not `list<1>`. For a
                // homogeneous list (`list(1, 2, 3)`) the unwrapped element
                // type is the common column type; heterogeneous or
                // schema-less lists degrade to unknown. Atomic vectors
                // keep the length-1 same-mode behavior below.
                match self.columns() {
                    Some(schema) => schema
                        .homogeneous_element_type()
                        .unwrap_or_else(RType::unknown),
                    None => RType::unknown(),
                }
            }
            // A class on the union itself applies to every member.
            _ if self.class().contains("factor") => RType::scalar(Mode::Character),
            _ if (!self.class().known() || self.class().guarded())
                && self.may_be_factor_storage() =>
            {
                RType::unknown()
            }
            Mode::Union => match self.members() {
                Some(ms) => ms
                    .iter()
                    .filter(|m| m.mode != Mode::Null)
                    .map(RType::element)
                    .reduce(RType::join)
                    .unwrap_or_else(RType::unknown),
                None => RType::unknown(),
            },
            _ => {
                let facts = self.value_facts();
                let mut elem_facts = facts.for_subset();
                let len = self.length();
                // The only element of a fully known scalar, including `NA`, or
                // any element of a fully known NA-free logical vector.
                if (matches!(len, Length::One | Length::Known(1))
                    || (self.mode == Mode::Logical
                        && !facts.prior_na
                        && facts.new_na == NewNaProvenance::None))
                    && facts.all_values_known
                {
                    if matches!(len, Length::One | Length::Known(1)) {
                        elem_facts.numeric_bounds = facts.numeric_bounds;
                    }
                    elem_facts.all_values_known = true;
                }
                RType::scalar(self.mode).with_value_facts(elem_facts)
            }
        }
    }

    /// Whether this may be, or `structure()` may convert it to, the
    /// integer storage every factor has.
    fn may_be_factor_storage(&self) -> bool {
        match self.mode {
            Mode::Integer | Mode::Double => true,
            Mode::Union => self
                .members()
                .is_none_or(|members| members.iter().any(RType::may_be_factor_storage)),
            _ => false,
        }
    }

    /// Result of the primitive `:` operator `self:other` (`from:to`),
    /// following base R's `do_colon`/`seq_colon`.
    pub fn seq(self, other: RType, non_factor_endpoint: bool) -> RType {
        let rejected = |t: &RType| {
            matches!(
                t.mode,
                Mode::List
                    | Mode::Function
                    | Mode::Null
                    | Mode::Raw
                    | Mode::Character
                    | Mode::Environment
                    | Mode::Language
            ) || (t.mode == Mode::Union
                && t.members()
                    .is_some_and(|ms| ms.iter().any(|m| m.mode == Mode::Character)))
        };
        if rejected(&self) || rejected(&other) {
            return RType::unknown();
        }
        if !non_factor_endpoint {
            return RType::unknown();
        }
        let integer = RType::new(Mode::Integer, Length::Nonempty);
        let double = RType::new(Mode::Double, Length::Nonempty);
        const INT_MAX: f64 = i32::MAX as f64;
        let int_storage = |t: &RType| matches!(t.mode, Mode::Integer | Mode::Logical);
        let from_integer_valued = int_storage(&self)
            || self
                .exact_scalar_number()
                .is_some_and(|v| v.fract() == 0.0 && v.abs() <= INT_MAX);
        let from_never_integer = self
            .exact_scalar_number()
            .is_some_and(|v| v.fract() != 0.0 || !(-INT_MAX - 1.0..=INT_MAX).contains(&v));
        let to_in_range = int_storage(&other)
            || other
                .exact_scalar_number()
                .is_some_and(|v| v.abs() <= INT_MAX - 1.0);
        if from_never_integer {
            double
        } else if from_integer_valued && to_in_range {
            integer
        } else {
            RType::union(Arc::from(vec![integer, double]))
        }
    }

    /// The single numeric value of a fully observed scalar (a literal or a
    /// value whose exact number was tracked), if any.
    fn exact_scalar_number(&self) -> Option<f64> {
        let facts = self.value_facts();
        if !matches!(self.mode, Mode::Integer | Mode::Double | Mode::Logical)
            || !matches!(self.length(), Length::One | Length::Known(1))
            || !facts.all_values_known
        {
            return None;
        }
        match facts.numeric_bounds {
            Some((low, high)) if low == high => Some(f64::from_bits(low)),
            _ => None,
        }
    }
}

/// Add `member` to a union's member list. A member of the same shape
/// absorbs it, as a non-union join would. Keeping both would make the
/// member count, the collapse at `MAX_UNION_MEMBERS`, and the pairing of
/// members in later joins depend on how the branches were grouped.
fn push_union_member(members: &mut Vec<RType>, member: RType) {
    match members.iter_mut().find(|m| m.same_shape(&member)) {
        Some(existing) => {
            // Equality ignores the export-only proxy marker; keep it.
            let proxy = existing.class().is_storage_proxy() || member.class().is_storage_proxy();
            *existing = existing.clone().merge_same_shape(&member);
            existing.set_class_storage_proxy(proxy);
        }
        None => members.push(member),
    }
}

/// `members` with repeated shapes merged, in first-seen order. Every union
/// keeps its members in this form, so no two members share a shape.
pub fn merge_repeated_shapes(members: impl IntoIterator<Item = RType>) -> Vec<RType> {
    let mut out = Vec::new();
    for member in members {
        push_union_member(&mut out, member);
    }
    out
}

/// Build a union of two (non-equal, non-opaque) types.
///
/// Flattens members of existing unions, merges members of the same shape,
/// and caps at `MAX_UNION_MEMBERS` (collapsing to `RType::unknown()` beyond
/// the cap).
///
/// Member payloads (class/columns/fn_sig) are deliberately KEPT on each
/// member: distribute-based column access in a later phase needs the
/// per-member shape. The union itself carries no class/columns/fn_sig.
/// The length is the common member length if all members agree, else
/// `Length::Unknown`.
fn union_of(a: RType, b: RType) -> RType {
    let mut members: Vec<RType> = Vec::new();
    let push_dedup = push_union_member;
    match a.mode {
        Mode::Union => {
            if let Some(ms) = a.members() {
                for m in ms.iter() {
                    push_dedup(&mut members, m.clone());
                }
            }
        }
        _ => push_dedup(&mut members, a),
    }
    match b.mode {
        Mode::Union => {
            if let Some(ms) = b.members() {
                for m in ms.iter() {
                    push_dedup(&mut members, m.clone());
                }
            }
        }
        _ => push_dedup(&mut members, b),
    }
    if members.len() > MAX_UNION_MEMBERS {
        return RType::unknown();
    }
    if members.is_empty() {
        // Two malformed unions with no members: degrade honestly.
        return RType::unknown();
    }
    RType::union(Arc::from(members))
}

/// Distribute a binary type operation over union members. The op errors
/// (returns None) ONLY if every member-pair errors; otherwise the
/// successful results are joined (which may itself be a union).
fn distribute<F>(lhs: RType, rhs: RType, mut op: F) -> Option<RType>
where
    F: FnMut(RType, RType) -> Option<RType>,
{
    // Fast path: neither operand is a union (99%+ of calls) — zero Vec allocs!
    if lhs.mode != Mode::Union && rhs.mode != Mode::Union {
        return op(lhs, rhs);
    }
    let lhs_members: Vec<RType> = match lhs.members() {
        Some(ms) if lhs.mode == Mode::Union => ms.iter().cloned().collect(),
        _ => vec![lhs],
    };
    let rhs_members: Vec<RType> = match rhs.members() {
        Some(ms) if rhs.mode == Mode::Union => ms.iter().cloned().collect(),
        _ => vec![rhs],
    };
    let mut oks: Vec<RType> = Vec::new();
    for l in &lhs_members {
        for r in &rhs_members {
            if let Some(out) = op(l.clone(), r.clone()) {
                oks.push(out);
            }
        }
    }
    if oks.is_empty() {
        return None;
    }
    let mut iter = oks.into_iter();
    let first = iter.next().unwrap();
    Some(iter.fold(first, |acc, t| acc.join(t)))
}

impl fmt::Display for RType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.mode == Mode::Union {
            // A malformed union (members == None) should never exist now
            // that all construction goes through `RType::union`, but
            // render it as `opaque` rather than the misleading `union[]`
            // (defense in depth).
            return match self.members() {
                Some(ms) => {
                    f.write_str("union[")?;
                    let mut first = true;
                    for m in ms.iter() {
                        if !first {
                            f.write_str(", ")?;
                        }
                        write!(f, "{}", m)?;
                        first = false;
                    }
                    f.write_str("]")?;
                    Ok(())
                }
                None => write!(f, "opaque"),
            };
        }
        let core = write!(f, "{}<len={}>", self.mode, self.length());
        self.fmt_class(f, core)
    }
}

impl RType {
    /// Append the `:class` suffix (and any column schema) to a
    /// partially-written `RType`. Used by `Display` so the annotations
    /// land after the mode/length.
    fn fmt_class(&self, f: &mut fmt::Formatter<'_>, core: fmt::Result) -> fmt::Result {
        core?;
        let class = self.class();
        if class.has_known_class() {
            let mut first = true;
            f.write_str(":")?;
            for n in class.as_names() {
                if !first {
                    f.write_str(",")?;
                }
                f.write_str(n)?;
                first = false;
            }
        } else if class.is_unknown() {
            f.write_str(":?")?;
        }
        // Column schema annotation. Abbreviated to the first 3 columns
        // plus `...` when the schema has more entries, to keep the
        // display readable for wide data frames.
        if let Some(schema) = self.columns() {
            f.write_str("{")?;
            let cols = &schema.columns;
            let limit = 3;
            for (i, (name, ty)) in cols.iter().take(limit).enumerate() {
                if i > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{}:{}", name, ty)?;
            }
            if cols.len() > limit {
                f.write_str(", ...")?;
            }
            f.write_str("}")?;
        }
        // Function signature annotation for closures whose return type
        // we could infer. Shown as `-> <return_type>` so it visually
        // resembles R's own `function() {}` shape.
        if let Some(sig) = self.fn_sig() {
            write!(f, " -> {}", sig.return_type)?;
        }
        Ok(())
    }
}
