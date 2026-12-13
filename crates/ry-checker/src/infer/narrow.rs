//! Type facts established by guards and assertions.

use super::*;

mod apply;
mod extract;
pub(crate) use extract::literal_require_namespace_package;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use apply::apply_narrowing;
use apply::*;
pub(crate) use apply::{
    NarrowingBranch, apply_failed_namespace_branch, apply_narrowing_branch, join_failed_namespaces,
};
use extract::*;
pub(crate) use extract::{UnseenReads, extract_builtin_type_narrowing};
/// A type refinement extracted from an `if` condition. Represents the
/// information we can glean from a type predicate call like
/// `is.numeric(x)` or `is.null(x)`.
///
/// `Narrowing::Positive` means "in the `then` branch, `var` satisfies the
/// predicate". `Negative` is its negated counterpart: the `else` branch
/// satisfies the predicate, while the `then` branch may be narrowed away
/// from it when that complement is representable.
#[derive(Debug, Clone)]
pub(crate) enum Narrowing {
    /// Each list contains facts proved on that path through a compound guard.
    Compound {
        base: Box<Narrowing>,
        on_true: Vec<Narrowing>,
        on_false: Vec<Narrowing>,
    },
    /// No refinement could be extracted from the condition.
    None,
    /// `var` is narrowed to `target` in the positive (then) branch.
    /// `target` is a full RType: a scalar mode for single-mode
    /// predicates (`is.double`, `is.integer`, ...), or a union for
    /// group predicates (`is.numeric` -> union[integer, double]). This
    /// replaces the old `Mode`-only form, which could not distinguish
    /// `is.numeric` (a group) from `is.double` (a single mode) and so
    /// rewrote a known Integer to Double.
    Positive { var: String, target: RType },
    /// `var` satisfies `target` in the `else` branch of `!predicate(var)`.
    Negative { var: String, target: RType },
    /// A zero-length guard (`!length(x)` or `length(x) == 0`) whose false
    /// path proves only that `x` is non-NULL.  This is deliberately weaker
    /// than claiming anything about its storage mode or non-emptiness.
    NonNullElse { var: String },
    /// A rejecting `||` chain containing `length(x) != 1`. Its false path
    /// proves that `x` has length one. A negated type predicate over the same
    /// variable (for example `!is.numeric(x)`) may additionally prove mode.
    ScalarElse { var: String, target: Option<RType> },
    /// A true guard proves that the loop-carried vector alternative cannot
    /// reach its body. This does not rewrite the binding's general RType.
    ScalarThen { var: String },
    /// `!missing(x)`: the caller supplied `x` in the then branch, so a
    /// defaulted parameter's omitted-call type does not describe it.
    Supplied { var: String },
    /// A passing length comparison (`length(x) > 1L`) proves `var`
    /// holds at least `min` elements on the selected path (issue #649).
    LengthAtLeast { var: String, min: usize },
    /// R never enters this branch with `var`'s recorded type, so code there
    /// sees an unknown value (base `is.numeric()` on a Date).
    Unreached { var: String },
}

impl Narrowing {
    /// Whether any fact in this narrowing is about one of `names`.
    pub(crate) fn mentions_any(&self, names: &HashSet<String>) -> bool {
        !names.is_empty() && self.mentions_where(&|var| names.contains(var))
    }

    /// Whether any fact in this narrowing is about `name`.
    pub(crate) fn mentions(&self, name: &str) -> bool {
        self.mentions_where(&|var| var == name)
    }

    /// Append every variable name mentioned by this narrowing to `out`,
    /// deduplicating only within the newly appended slice so nested guards
    /// over the same name keep their own arm-entry slice.
    pub(crate) fn collect_names(&self, out: &mut Vec<String>) {
        let start = out.len();
        self.collect_names_since(start, out);
    }

    fn collect_names_since(&self, start: usize, out: &mut Vec<String>) {
        match self {
            Narrowing::Compound {
                base,
                on_true,
                on_false,
            } => {
                base.collect_names_since(start, out);
                for narrowing in on_true.iter().chain(on_false) {
                    narrowing.collect_names_since(start, out);
                }
            }
            Narrowing::None => {}
            Narrowing::Positive { var, .. }
            | Narrowing::Negative { var, .. }
            | Narrowing::NonNullElse { var }
            | Narrowing::ScalarElse { var, .. }
            | Narrowing::ScalarThen { var }
            | Narrowing::Supplied { var }
            | Narrowing::LengthAtLeast { var, .. }
            | Narrowing::Unreached { var } => {
                if !out[start..].iter().any(|existing| existing == var) {
                    out.push(var.clone());
                }
            }
        }
    }

    fn mentions_where(&self, about: &dyn Fn(&str) -> bool) -> bool {
        match self {
            Narrowing::Compound {
                base,
                on_true,
                on_false,
            } => {
                base.mentions_where(about)
                    || on_true
                        .iter()
                        .chain(on_false)
                        .any(|narrowing| narrowing.mentions_where(about))
            }
            Narrowing::None => false,
            Narrowing::Positive { var, .. }
            | Narrowing::Negative { var, .. }
            | Narrowing::NonNullElse { var }
            | Narrowing::ScalarElse { var, .. }
            | Narrowing::ScalarThen { var }
            | Narrowing::Supplied { var }
            | Narrowing::LengthAtLeast { var, .. }
            | Narrowing::Unreached { var } => about(var),
        }
    }

    /// This narrowing without the length lower bounds whose subject
    /// `untrusted` rejects.
    fn without_length_bounds(self, untrusted: &dyn Fn(&str) -> bool) -> Narrowing {
        let keep = |facts: Vec<Narrowing>| -> Vec<Narrowing> {
            facts
                .into_iter()
                .map(|fact| fact.without_length_bounds(untrusted))
                .filter(|fact| !matches!(fact, Narrowing::None))
                .collect()
        };
        match self {
            Narrowing::Compound {
                base,
                on_true,
                on_false,
            } => Narrowing::Compound {
                base: Box::new(base.without_length_bounds(untrusted)),
                on_true: keep(on_true),
                on_false: keep(on_false),
            },
            Narrowing::LengthAtLeast { ref var, .. } if untrusted(var) => Narrowing::None,
            fact => fact,
        }
    }

    /// This narrowing without its facts about `names`.
    fn without(self, names: &HashSet<String>) -> Narrowing {
        let keep = |facts: Vec<Narrowing>| -> Vec<Narrowing> {
            facts
                .into_iter()
                .map(|fact| fact.without(names))
                .filter(|fact| !matches!(fact, Narrowing::None))
                .collect()
        };
        match self {
            Narrowing::Compound {
                base,
                on_true,
                on_false,
            } => Narrowing::Compound {
                base: Box::new(base.without(names)),
                on_true: keep(on_true),
                on_false: keep(on_false),
            },
            fact if fact.mentions_any(names) => Narrowing::None,
            fact => fact,
        }
    }
}

/// For a comparison against the literal one written either way round
/// (`length(x) == 1`, `1L != length(x)`), the other operand.
pub(crate) fn compared_with_one<'a>(lhs: &'a Expr, rhs: &'a Expr) -> Option<&'a Expr> {
    if is_literal_eq(rhs, 1.0) {
        Some(lhs)
    } else if is_literal_eq(lhs, 1.0) {
        Some(rhs)
    } else {
        None
    }
}

/// Whether `expr` is the whole-number literal `value` (`0`, `1`, `1.0`),
/// for the length-guard shapes `length(x) == 0` / `length(x) != 1`.
fn is_literal_eq(expr: &Expr, value: f64) -> bool {
    match expr {
        Expr::Integer(n, _) => *n as f64 == value,
        Expr::Double(n, _) => *n == value,
        _ => false,
    }
}

/// Map a type predicate name to the `RType` it tests for. Group
/// predicates return a union: `is.numeric` matches integer OR double,
/// so its narrowing target is `union[integer, double]` (NOT plain
/// Double, which would rewrite a known Integer to Double).
pub(crate) fn predicate_target(name: &str) -> Option<RType> {
    match name {
        // numeric = double or integer (a group, not a single mode).
        "is.numeric" => Some(RType::scalar(Mode::Integer).join(RType::scalar(Mode::Double))),
        "is.double" => Some(RType::scalar(Mode::Double)),
        "is.integer" => Some(RType::scalar(Mode::Integer)),
        "is.character" => Some(RType::scalar(Mode::Character)),
        "is.logical" => Some(RType::scalar(Mode::Logical)),
        "is.complex" => Some(RType::scalar(Mode::Complex)),
        "is.list" => Some(RType::scalar(Mode::List)),
        "is.function" => Some(RType::scalar(Mode::Function)),
        // Data frames are list-backed in the current type lattice.
        "is.data.frame" => {
            Some(RType::scalar(Mode::List).with_class(ClassVector::guard("data.frame")))
        }
        "is.null" => Some(RType::new(Mode::Null, Length::Zero)),
        "is.raw" => Some(RType::scalar(Mode::Raw)),
        _ => None,
    }
}

/// Whether `extract_builtin_type_narrowing` trusts the call head `name` by
/// spelling alone, so a rebinding or a non-`base::` qualifier must void it.
/// The `is.<class>` fallback, which project predicates use, is not.
fn builtin_guard_callee(name: &str) -> bool {
    let name = crate::semantic_lists::bare_name(name);
    predicate_target(name).is_some() || matches!(name, "inherits" | "length" | "missing")
}

pub(crate) fn s3_predicate_target(name: &str) -> Option<RType> {
    let class = name.strip_prefix("is.")?;
    if class.is_empty() {
        return None;
    }
    Some(RType::unknown().with_class(ClassVector::guard(class)))
}

/// Mark a stub-declared predicate or assertion target's classes as guard
/// evidence, like the built-in class tests. Union members, columns, and a
/// closure's return type carry their own classes.
pub(crate) fn guard_target(mut target: RType) -> RType {
    if target.class.has_known_class() {
        target.class.guarded = true;
        if target.class.openness == ry_core::types::ClassOpenness::Exact {
            target.class.openness = ry_core::types::ClassOpenness::Contains;
        }
    }
    if let Some(sig) = &target.fn_sig {
        let mut sig = FunctionSignature::clone(sig);
        sig.return_type = Box::new(guard_target(*sig.return_type));
        target.fn_sig = Some(Arc::new(sig));
    }
    if let Some(members) = &target.members {
        // Guarding can make two members' classes agree.
        let members =
            ry_core::types::merge_repeated_shapes(members.iter().cloned().map(guard_target));
        if let [only] = members.as_slice() {
            return only.clone();
        }
        target.members = Some(members.into());
    }
    if let Some(schema) = &target.columns {
        let mut schema = ColumnSchema::clone(schema);
        for (_, column) in &mut schema.columns {
            *column = guard_target(column.clone());
        }
        target.columns = Some(Arc::new(schema));
    }
    target
}

/// A method selected from guard evidence need not be the one R dispatches
/// to, so the classes of its result are guard evidence as well.
pub(crate) fn dispatch_result(guarded_receiver: bool, result: RType) -> RType {
    if guarded_receiver {
        guard_target(result)
    } else {
        result
    }
}

/// The type a passing guard installs. A guard filters paths without
/// changing the value, so an exact known class outlives the guard's class
/// evidence. A default parameter's type describes only the omitted call.
/// A NULL cannot pass a non-NULL guard, so its zero length says nothing
/// about the value that does.
fn guarded_type(scope: &Scope, var: &str, existing: &RType, target: &RType) -> RType {
    let length = if existing.mode == Mode::Null && target.mode != Mode::Null {
        Length::Unknown
    } else {
        existing.length
    };
    let mut narrowed = RType {
        mode: target.mode,
        length,
        ..target.clone()
    };
    if existing.class.has_known_class()
        && !existing.class.guarded
        && !scope.is_default_parameter(var)
    {
        narrowed.class = existing.class.clone();
    }
    narrowed
}

/// Narrowing targets for `assert_*_scalar` calls. This map and the
/// stub-driven assertion machinery in `infer_call` (a signature's
/// `assertion` field, e.g. rlang's `check_bool`) encode the same
/// knowledge: a call that asserts narrows its subject binding. The map
/// exists only because no stub declares these functions yet; folding it
/// into the stubs is blocked on r-typeshed (issue #41).
pub(crate) fn assertion_call_target(name: &str) -> Option<RType> {
    match name {
        "assert_character_scalar" => Some(RType::scalar(Mode::Character)),
        "assert_numeric_scalar" => Some(RType::scalar(Mode::Double)),
        "assert_logical_scalar" => Some(RType::scalar(Mode::Logical)),
        "assert_integer_scalar" => Some(RType::scalar(Mode::Integer)),
        "assert_function" => Some(RType::scalar(Mode::Function)),
        _ => None,
    }
}

/// Narrow a type away from NULL: the value is known to be non-null in
/// this branch. Returns `None` when nothing changes (the type carries no
/// NULL member to remove).
///
/// - Pure `Null`: degrade to opaque (we know nothing else about it).
/// - A union containing a NULL member: rebuild the union without NULL.
///   If NULL was the only member this collapses to opaque via the empty
///   case; if exactly one non-null member remains, the union collapses
///   to that member (see `RType::union`).
/// - Anything else: unchanged (`None`).
pub(crate) fn narrow_away_from_null(t: &RType) -> Option<RType> {
    match t.mode {
        Mode::Null => Some(RType::unknown()),
        Mode::Union => {
            let members = t.members.as_ref()?;
            // Only act if at least one member is NULL.
            if !members.iter().any(|m| m.mode == Mode::Null) {
                return None;
            }
            let kept: Vec<RType> = members
                .iter()
                .filter(|m| m.mode != Mode::Null)
                .cloned()
                .collect();
            if kept.is_empty() {
                // Union was NULL-only; we only know it's non-null now.
                Some(RType::unknown())
            } else {
                Some(RType::union(Arc::from(kept)))
            }
        }
        _ => None,
    }
}

/// Strengthen a type's length (and every union member's) with a
/// proven lower bound; returns whether anything changed. Exact
/// member lengths stay: a member the bound rules out is impossible
/// on this path, not misdescribed. The member list is rebuilt only
/// when some member actually strengthened.
pub(crate) fn refine_length_at_least(ty: &mut RType, min: usize) -> bool {
    let refined = ty.length.refine_at_least(min);
    let mut changed = refined != ty.length;
    ty.length = refined;
    if let Some(members) = &ty.members {
        let mut members_changed = false;
        let mut refined_members: Vec<RType> = Vec::with_capacity(members.len());
        for member in members.iter() {
            let mut member = member.clone();
            members_changed |= refine_length_at_least(&mut member, min);
            refined_members.push(member);
        }
        if members_changed {
            // A refined length can make two members' shapes agree.
            let members = ry_core::types::merge_repeated_shapes(refined_members);
            if let [only] = members.as_slice() {
                *ty = only.clone();
            } else {
                ty.members = Some(Arc::from(members));
            }
            changed = true;
        }
    }
    changed
}

/// Record that `var` is non-null, returning whether a non-null fact was
/// recorded. An opaque defaulted formal keeps its `unknown` type; only the
/// narrowed mark records the proof (#970).
fn narrow_away_from_null_in(scope: &mut Scope, var: &str) -> bool {
    let Some(existing) = scope.get(var).cloned() else {
        return false;
    };
    if let Some(n) = narrow_away_from_null(&existing) {
        scope.insert_narrowed(var.to_string(), n);
        return true;
    }
    // An opaque defaulted formal keeps its type, but the guard still
    // proves the authored default cannot reach this path (#970).
    if existing == RType::unknown() && scope.is_default_parameter(var) {
        scope.insert_narrowed(var.to_string(), existing);
        return true;
    }
    false
}
