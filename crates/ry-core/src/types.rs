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

/// A fully-described R type at the granularity v1 cares about. Includes
/// an optional S3 class vector and an optional record schema (data
/// frame columns, named list shape); arithmetic / comparison strip the
/// class and schema (matching R), and control-flow `join` keeps both
/// only when both sides agree.
///
/// `RType` is `Clone` (not `Copy`): the `columns` and `fn_sig` fields
/// hold `Arc`-shared heap data, and the `class` names are `Arc<str>`.
/// Cloning bumps refcounts and is cheap.
///
/// Equality treats union members as a set: `join` keeps members in the
/// order the branches were seen, for messages, but `a.join(b)` must equal
/// `b.join(a)` so the fixpoint loop converges on the same type either way.
#[derive(Debug, Clone, Eq)]
pub struct RType {
    pub mode: Mode,
    pub length: Length,
    pub class: ClassVector,
    /// Optional record schema for data frames and named lists. Shared
    /// via `Arc` so cloning an `RType` is cheap. `None` means "we don't
    /// know the shape" (the conservative default for values whose
    /// construction we can't see).
    pub columns: Option<Arc<ColumnSchema>>,
    /// Optional inferred signature for `Mode::Function` values. Carries
    /// the joined return type (and any positional param types we could
    /// infer) for closures returned from function factories like
    /// `make_counter <- function() { function() { 1L } }`.
    ///
    /// `None` for opaque functions (built-ins without a typeshed entry,
    /// user functions whose body we couldn't walk, or closures deeper
    /// than the 3-level nesting cap).
    ///
    /// For non-`Function` modes this is always `None`; arithmetic and
    /// comparison ops clear it (you cannot meaningfully add two
    /// closures).
    pub fn_sig: Option<Arc<FunctionSignature>>,
    /// Members of a union type (`mode == Mode::Union`). `None` for all
    /// non-union types. Members retain their class, columns, and function
    /// signature; the union can also carry its own metadata. Built by `join`
    /// when two incompatible branches merge (e.g. `if (p) 1L else "a"`),
    /// capped at `MAX_UNION_MEMBERS` (beyond the cap, join collapses to
    /// `RType::unknown()`).
    pub members: Option<Arc<[RType]>>,
    /// Bounded value evidence for numeric coercion. It is deliberately not
    /// rendered as a type: losing this evidence must never invent a warning.
    /// Equality includes these facts so fixpoint refinement reaches callers.
    pub value_facts: ValueFacts,
    /// Closed sorted deduplicated set of possible string literal values for a
    /// `Mode::Character` value (e.g. `"left"`, or `enum["left", "right"]`, #818).
    /// Capped at [`MAX_STRING_VALUES`]; `None` means unconstrained character data.
    pub string_values: Option<Arc<[Arc<str>]>>,
}

impl PartialEq for RType {
    fn eq(&self, other: &Self) -> bool {
        // Destructure so a new field cannot be left out of equality.
        let RType {
            mode,
            length,
            class,
            columns,
            fn_sig,
            members,
            value_facts,
            string_values,
        } = self;
        *mode == other.mode
            && *length == other.length
            && *class == other.class
            && *columns == other.columns
            && *fn_sig == other.fn_sig
            && *value_facts == other.value_facts
            && *string_values == other.string_values
            && match (members, &other.members) {
                (Some(left), Some(right)) => {
                    Arc::ptr_eq(left, right) || pair_members_by(left, right, RType::eq).is_some()
                }
                (None, None) => true,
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
    /// Compare type structure without allocating or comparing value evidence.
    fn same_shape(&self, other: &Self) -> bool {
        if self.mode != other.mode || self.length != other.length || self.class != other.class {
            return false;
        }
        let columns = match (&self.columns, &other.columns) {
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
        let signature = match (&self.fn_sig, &other.fn_sig) {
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
        let members = match (&self.members, &other.members) {
            (Some(left), Some(right)) => {
                Arc::ptr_eq(left, right) || pair_members(left, right).is_some()
            }
            (None, None) => true,
            _ => false,
        };
        columns && signature && members
    }

    fn merge_same_shape(mut self, other: &Self) -> Self {
        if &self == other {
            return self;
        }
        self.value_facts = self.value_facts.join(other.value_facts);
        self.string_values = join_string_values(
            self.string_values.as_deref(),
            other.string_values.as_deref(),
        );
        if let (Some(left), Some(right)) = (&self.columns, &other.columns) {
            let mut schema = (**left).clone();
            for ((_, ty), (_, other_ty)) in schema.columns.iter_mut().zip(&right.columns) {
                *ty = ty.clone().merge_same_shape(other_ty);
            }
            self.columns = Some(Arc::new(schema));
        }
        if let (Some(left), Some(right)) = (&self.fn_sig, &other.fn_sig) {
            let mut signature = (**left).clone();
            for (ty, other_ty) in signature.params.iter_mut().zip(&right.params) {
                *ty = ty.clone().merge_same_shape(other_ty);
            }
            signature.return_type = Box::new(
                signature
                    .return_type
                    .clone()
                    .merge_same_shape(&right.return_type),
            );
            self.fn_sig = Some(Arc::new(signature));
        }
        if let (Some(left), Some(right)) = (&self.members, &other.members)
            && let Some(pairs) = pair_members(left, right)
        {
            self.members = Some(Arc::from(
                left.iter()
                    .zip(pairs)
                    .map(|(a, b)| a.clone().merge_same_shape(&right[b]))
                    .collect::<Vec<_>>(),
            ));
        }
        self
    }

    pub fn with_value_facts(mut self, facts: ValueFacts) -> Self {
        self.value_facts = facts;
        self
    }

    pub fn coercion_new_na(&self) -> NewNaProvenance {
        if let Some(members) = &self.members {
            let mut facts = members.iter().map(RType::coercion_new_na);
            let Some(first) = facts.next() else {
                return NewNaProvenance::None;
            };
            return facts.fold(first, NewNaProvenance::join);
        }
        self.value_facts.new_na
    }

    /// The opaque "unknown" type: opaque mode, unknown length, no class
    /// or schema. Used whenever inference gives up.
    ///
    /// This is a function (not a `const`) because `RType`'s `Arc` fields
    /// cannot be constructed in a const context.
    pub fn unknown() -> RType {
        RType {
            mode: Mode::Opaque,
            length: Length::Unknown,
            class: ClassVector::unknown(),
            columns: None,
            fn_sig: None,
            members: None,
            value_facts: ValueFacts::default(),
            string_values: None,
        }
    }

    pub fn new(mode: Mode, length: Length) -> Self {
        RType {
            mode,
            length,
            class: ClassVector::empty(),
            columns: None,
            fn_sig: None,
            members: None,
            value_facts: ValueFacts::default(),
            string_values: None,
        }
    }

    /// A scalar literal of the given mode.
    pub fn scalar(mode: Mode) -> Self {
        Self::new(mode, Length::One)
    }

    /// Attach a singleton closed string-literal value to a character type (#818).
    pub fn with_string_literal(mut self, value: &str) -> Self {
        if self.mode == Mode::Character {
            self.string_values = Some(Arc::from([Arc::from(value)]));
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
            self.string_values =
                (!set.is_empty() && set.len() <= MAX_STRING_VALUES).then(|| Arc::from(set));
        }
        self
    }

    /// Closed set of possible string literal values, if known (#818).
    pub fn string_values(&self) -> Option<&[Arc<str>]> {
        self.string_values.as_deref()
    }

    /// Return a copy of `self` with the S3 class vector replaced.
    pub fn with_class(self, class: ClassVector) -> Self {
        RType { class, ..self }
    }

    /// Return a copy of `self` with the column schema replaced.
    pub fn with_columns(self, schema: Arc<ColumnSchema>) -> Self {
        RType {
            columns: Some(schema),
            ..self
        }
    }

    /// Return a copy of `self` with the function signature replaced.
    /// Only meaningful when `mode` is `Mode::Function`; on other modes
    /// the signature is silently dropped (arithmetic / comparison clear
    /// it).
    pub fn with_fn_sig(self, sig: Arc<FunctionSignature>) -> Self {
        RType {
            fn_sig: Some(sig),
            ..self
        }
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
            .map(|m| m.length)
            .reduce(|a, b| a.join(b))
            .unwrap_or(Length::Unknown);
        RType {
            mode: Mode::Union,
            length,
            class: ClassVector::empty(),
            columns: None,
            fn_sig: None,
            members: Some(members),
            value_facts: ValueFacts::default(),
            string_values: None,
        }
    }

    /// Primitive storage result for addition, subtraction or multiplication.
    /// Use [`Self::arith_for`] for operator-specific coercion. Class dispatch
    /// belongs to the checker; this operation returns no schema, and a known
    /// class only when both operands are classless.
    ///
    /// Union semantics: distribute over members;
    /// the op errors ONLY if every member-pair errors. A union of
    /// integer and character `+ 1` yields integer (the character member
    /// errors but the integer one is fine) -> stay quiet in v1.
    pub fn arith(self, rhs: RType) -> Option<RType> {
        self.arith_for(rhs, BinOpKind::Add)
    }

    /// Primitive arithmetic after method dispatch. Division and powers promote
    /// integer results to double; remainder and integer division reject
    /// nonempty complex operands. Non-arithmetic operators return `None`.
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
                && !(self.class.is_classless() && rhs.class.is_classless()))
        {
            return Some(RType::unknown());
        }
        let mut mode = self.mode.arith_result(rhs.mode)?;
        // R returns a zero-length vector when one operand is NULL (e.g.
        // `NULL + 1` -> `numeric(0)`); model the length as Zero in that
        // case, overriding the normal recycling rule.
        let length = match (self.mode, rhs.mode) {
            (Mode::Null, _) | (_, Mode::Null) => Length::Zero,
            _ => self.length.binary(rhs.length),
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
            if nonempty(self.length) && nonempty(rhs.length) {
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
        let class = if self.class.is_classless() && rhs.class.is_classless() {
            if self.class.storage_proxy || rhs.class.storage_proxy {
                ClassVector::storage_proxy()
            } else {
                ClassVector::empty()
            }
        } else {
            ClassVector::unknown()
        };
        Some(RType {
            mode,
            length,
            class,
            columns: None,
            fn_sig: None,
            value_facts: ValueFacts::default(),
            members: None,
            string_values: None,
        })
    }

    /// Comparison operators return plain logical values (no class, no
    /// schema). Like `arith`, distributes over union members.
    pub fn compare(self, rhs: RType) -> Option<RType> {
        distribute(self, rhs, |a, b| a.compare_atomic(b))
    }

    fn compare_atomic(self, rhs: RType) -> Option<RType> {
        let mode = self.mode.compare_result(rhs.mode)?;
        let length = self.length.binary(rhs.length);
        Some(RType {
            mode,
            length,
            class: ClassVector::empty(),
            columns: None,
            fn_sig: None,
            members: None,
            value_facts: ValueFacts::default(),
            string_values: None,
        })
    }

    /// Whether this type is definitely an error to use as a condition
    /// (`if (cond)`, `while (cond)`). R requires a length-1 logical, but
    /// will accept any length-1 atomic and silently coerce.
    pub fn invalid_condition(&self) -> bool {
        match self.mode {
            Mode::Union => {
                // Invalid only if EVERY member is invalid (one valid
                // branch means the runtime value could be a valid
                // condition, so stay quiet).
                //
                // A malformed union (`members == None`, which only a bug
                // can now produce) must NOT be treated as invalid -- that
                // is exactly the RY001 `union[]` false positive the checked
                // constructor exists to prevent. Treat it as opaque
                // (never invalid).
                match self.members.as_ref() {
                    Some(ms) => ms.iter().all(|t| t.invalid_condition()),
                    None => false,
                }
            }
            Mode::List | Mode::Function => true,
            // `if (e)` and `if (quote(a))` error in R; not modeled yet.
            Mode::Environment | Mode::Language => false,
            _ => matches!(self.length, Length::Zero),
        }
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
            let length = self.length.join(other.length);
            let non_function = self.value_facts.non_function && other.value_facts.non_function;
            return RType {
                length: if length.proven_above_one() {
                    length
                } else {
                    Length::Unknown
                },
                value_facts: ValueFacts {
                    non_function,
                    ..ValueFacts::default()
                },
                ..RType::unknown()
            };
        }
        // Equality ignores the export-only proxy marker; keep it from either side.
        let proxy = self.class.storage_proxy || other.class.storage_proxy;
        let mut joined = if self == other {
            self
        } else if self.same_shape(&other) {
            self.merge_same_shape(&other)
        } else {
            return union_of(self, other);
        };
        joined.class.storage_proxy |= proxy;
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
                match self.columns.as_ref() {
                    Some(schema) => schema
                        .homogeneous_element_type()
                        .unwrap_or_else(RType::unknown),
                    None => RType::unknown(),
                }
            }
            // A class on the union itself applies to every member.
            _ if self.class.contains("factor") => RType::scalar(Mode::Character),
            _ if (!self.class.known || self.class.guarded) && self.may_be_factor_storage() => {
                RType::unknown()
            }
            Mode::Union => match self.members.as_ref() {
                Some(ms) => ms
                    .iter()
                    .filter(|m| m.mode != Mode::Null)
                    .map(RType::element)
                    .reduce(RType::join)
                    .unwrap_or_else(RType::unknown),
                None => RType::unknown(),
            },
            _ => {
                let mut element = RType::new(self.mode, Length::One)
                    .with_value_facts(self.value_facts.for_subset());
                // The only element of a fully known scalar, including `NA`, or
                // any element of a fully known NA-free logical vector.
                if (matches!(self.length, Length::One | Length::Known(1))
                    || (self.mode == Mode::Logical
                        && !self.value_facts.prior_na
                        && self.value_facts.new_na == NewNaProvenance::None))
                    && self.value_facts.all_values_known
                {
                    if matches!(self.length, Length::One | Length::Known(1)) {
                        element.value_facts.numeric_bounds = self.value_facts.numeric_bounds;
                    }
                    element.value_facts.all_values_known = true;
                }
                element
            }
        }
    }

    /// Whether this may be, or `structure()` may convert it to, the
    /// integer storage every factor has.
    fn may_be_factor_storage(&self) -> bool {
        match self.mode {
            Mode::Integer | Mode::Double => true,
            Mode::Union => self
                .members
                .as_ref()
                .is_none_or(|members| members.iter().any(RType::may_be_factor_storage)),
            _ => false,
        }
    }

    /// Result of the primitive `:` operator `self:other` (`from:to`),
    /// following base R's `do_colon`/`seq_colon`:
    ///
    /// - Two factor endpoints build their interaction (`f1:f2` is a
    ///   factor). `:` is not S3 generic, so this is the only class-driven
    ///   result. Any other pair of endpoints is read through `asReal` on
    ///   the first element (a factor alone contributes its integer codes,
    ///   and classes such as `Date` are dropped), so the result is a plain
    ///   integer or double vector -- or an error (`NA`, length-0 and
    ///   non-coercible endpoints).
    /// - The result is integer exactly when `from` is integer-valued and
    ///   the last element `from +/- (n - 1)` fits in int; otherwise it is
    ///   double (`1.5:3`, `1:3e9`). The mode therefore depends on
    ///   endpoint *values*, not only their storage modes.
    /// - A successful result always has length >= 1 (`1:0` is `c(1, 0)`).
    ///
    /// `non_factor_endpoint` is the caller's proof that at least one
    /// endpoint cannot be a factor (a literal, as in `1:n`). Without it,
    /// `a:b` may be a factor interaction and stays opaque: inferred class
    /// vectors are not proof, since several routes (`c()` of a factor,
    /// `attr<-`) yield a factor whose inferred class is plain. An
    /// integer-versus-double split the operands cannot settle becomes an
    /// `integer | double` union, which still lets arithmetic with
    /// character fail in every member.
    pub fn seq(self, other: RType, non_factor_endpoint: bool) -> RType {
        // Endpoints R rejects outright (`1:NULL`, `1:list()`,
        // `1:as.raw(1)`, `1:function() 1`, `1:new.env()`, `1:quote(a)`):
        // no result type is worth propagating into code that never runs. A
        // character endpoint works only when its text parses as a finite
        // number (`"1":"3"`); `1:"a"` errors at the `:`, so a numeric result
        // would move that error onto later uses of the value. Character and
        // maybe-character endpoints therefore stay unknown, as before #648.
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
                && t.members
                    .as_ref()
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
        // `seq_colon` uses int storage only for an integer-valued `from`
        // whose last element `r = from +/- (n - 1)` satisfies
        // `INT_MIN < r <= INT_MAX`. Integer and logical storage (including a
        // lone factor's codes) are integer-valued and in range; NA
        // endpoints error before a result exists.
        const INT_MAX: f64 = i32::MAX as f64;
        let int_storage = |t: &RType| matches!(t.mode, Mode::Integer | Mode::Logical);
        let from_integer_valued = int_storage(&self)
            || self
                .exact_scalar_number()
                .is_some_and(|v| v.fract() == 0.0 && v.abs() <= INT_MAX);
        let from_never_integer = self
            .exact_scalar_number()
            .is_some_and(|v| v.fract() != 0.0 || !(-INT_MAX - 1.0..=INT_MAX).contains(&v));
        // The last element lies between `from` and `to`, except that
        // `seq_colon` adds FLT_EPSILON before truncating the count; one
        // unit of headroom keeps a fractional `to` like `2147483646.9999999`
        // from stepping past INT_MAX.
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
        if !matches!(self.mode, Mode::Integer | Mode::Double | Mode::Logical)
            || !matches!(self.length, Length::One | Length::Known(1))
            || !self.value_facts.all_values_known
        {
            return None;
        }
        match self.value_facts.numeric_bounds {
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
            let proxy = existing.class.storage_proxy || member.class.storage_proxy;
            *existing = existing.clone().merge_same_shape(&member);
            existing.class.storage_proxy = proxy;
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
            if let Some(ms) = &a.members {
                for m in ms.iter() {
                    push_dedup(&mut members, m.clone());
                }
            }
        }
        _ => push_dedup(&mut members, a),
    }
    match b.mode {
        Mode::Union => {
            if let Some(ms) = &b.members {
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
    let lhs_members: Vec<RType> = match &lhs.members {
        Some(ms) if lhs.mode == Mode::Union => ms.iter().cloned().collect(),
        _ => vec![lhs],
    };
    let rhs_members: Vec<RType> = match &rhs.members {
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
            return match self.members.as_ref() {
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
        let core = write!(f, "{}<len={}>", self.mode, self.length);
        self.fmt_class(f, core)
    }
}

impl RType {
    /// Append the `:class` suffix (and any column schema) to a
    /// partially-written `RType`. Used by `Display` so the annotations
    /// land after the mode/length.
    fn fmt_class(&self, f: &mut fmt::Formatter<'_>, core: fmt::Result) -> fmt::Result {
        core?;
        if self.class.has_known_class() {
            let mut first = true;
            f.write_str(":")?;
            for n in self
                .class
                .names
                .iter()
                .take(self.class.len as usize)
                .flatten()
            {
                if !first {
                    f.write_str(",")?;
                }
                f.write_str(n)?;
                first = false;
            }
        } else if self.class.is_unknown() {
            f.write_str(":?")?;
        }
        // Column schema annotation. Abbreviated to the first 3 columns
        // plus `...` when the schema has more entries, to keep the
        // display readable for wide data frames.
        if let Some(schema) = &self.columns {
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
        if let Some(sig) = &self.fn_sig {
            write!(f, " -> {}", sig.return_type)?;
        }
        Ok(())
    }
}
