use super::*;

#[derive(Clone, Copy)]
pub(crate) enum NarrowingBranch {
    Then,
    Else,
}

/// Clone both branches when their independent outcomes must be merged.
/// The returned names identify branch-local refinements that assignment merging
/// must exclude from the parent scope.
#[cfg(test)]
pub(crate) fn apply_narrowing(
    base: &Scope,
    narrowing: &Narrowing,
) -> (Scope, Scope, HashSet<String>) {
    let (mut then_scope, mut else_scope) = (base.clone(), base.clone());
    let then_name = apply_narrowing_branch(&mut then_scope, narrowing, NarrowingBranch::Then);
    let else_name = apply_narrowing_branch(&mut else_scope, narrowing, NarrowingBranch::Else);
    let narrowed = then_name
        .into_iter()
        .chain(else_name)
        .map(str::to_owned)
        .collect();
    (then_scope, else_scope, narrowed)
}

/// Whether every mode `existing` may take is one of `target`'s tested modes,
/// so the predicate's false path excludes the whole recorded type. A union
/// target (`is.numeric`) tests each of its member modes.
pub(super) fn type_is_exactly_tested_family(existing: &RType, target: &RType) -> bool {
    let tested = |mode: Mode| -> bool {
        match target.mode {
            Mode::Union => target
                .members
                .as_ref()
                .is_some_and(|members| members.iter().any(|member| member.mode == mode)),
            _ => mode == target.mode,
        }
    };
    match existing.mode {
        Mode::Union => existing.members.as_ref().is_some_and(|members| {
            !members.is_empty() && members.iter().all(|member| tested(member.mode))
        }),
        mode => tested(mode),
    }
}

/// Install the selected branch's failed-namespace fact (RY123): the
/// `FALSE` branch gains the package, the `TRUE` branch loses it (a nested
/// positive guard proves the namespace loaded).
pub(crate) fn apply_failed_namespace_branch(
    scope: &mut Scope,
    guard: &Option<(String, bool)>,
    branch: NarrowingBranch,
) {
    let Some((package, failed_then)) = guard else {
        return;
    };
    let failed = matches!(
        (branch, failed_then),
        (NarrowingBranch::Then, true) | (NarrowingBranch::Else, false)
    );
    if failed {
        scope.failed_namespaces.insert(package.clone());
    } else {
        scope.failed_namespaces.remove(package);
    }
}

/// The if-join for failed-namespace facts (RY123): a fact reaches the
/// continuation only if every continuing arm still holds it — an
/// arm-local clear (a call that may have loaded the namespace) is not
/// undone, and an arm-local install escapes only when its sibling
/// diverges. Shared by the journal and cloned-scope walkers so their
/// joins cannot drift.
pub(crate) fn join_failed_namespaces(
    base: &crate::FxSet<String>,
    then_set: &crate::FxSet<String>,
    else_set: &crate::FxSet<String>,
    then_diverges: bool,
    else_diverges: bool,
) -> crate::FxSet<String> {
    if base.is_empty() && then_set.is_empty() && else_set.is_empty() {
        return crate::FxSet::default();
    }
    base.iter()
        .chain(then_set.iter())
        .chain(else_set.iter())
        .filter(|package| {
            (then_diverges || then_set.contains(*package))
                && (else_diverges || else_set.contains(*package))
        })
        .cloned()
        .collect()
}

/// Apply all facts proved by the selected branch and return their binding names.
pub(crate) fn apply_narrowing_branch<'a>(
    scope: &mut Scope,
    narrowing: &'a Narrowing,
    branch: NarrowingBranch,
) -> Vec<&'a str> {
    if let Narrowing::Compound {
        base,
        on_true,
        on_false,
    } = narrowing
    {
        let mut names = apply_narrowing_branch(scope, base, branch);
        let facts = match branch {
            NarrowingBranch::Then => on_true,
            NarrowingBranch::Else => on_false,
        };
        for fact in facts {
            names.extend(apply_narrowing_branch(scope, fact, NarrowingBranch::Then));
        }
        names
    } else {
        apply_single_narrowing_branch(scope, narrowing, branch)
            .into_iter()
            .collect()
    }
}

/// Apply only the selected path's refinement. Assertions keep this scope;
/// conditional expressions supply a single isolated clone for their RHS.
pub(super) fn apply_single_narrowing_branch<'a>(
    scope: &mut Scope,
    narrowing: &'a Narrowing,
    branch: NarrowingBranch,
) -> Option<&'a str> {
    match (narrowing, branch) {
        (Narrowing::Positive { var, target }, NarrowingBranch::Then) => {
            // A mode-only predicate never rewrites a KNOWN type
            // (`is.numeric` on Integer must not become Double);
            // class targets and incompatible parameter defaults
            // do install.
            if let Some(existing) = scope.get(var).cloned() {
                if disjoint_mode_guard(scope, var, &existing, target) {
                    scope.insert_narrowed(var.clone(), RType::unknown());
                    return Some(var.as_str());
                }
                let class_narrowing = target.class.has_known_class();
                let incompatible_parameter_default =
                    scope.is_default_parameter(var) && !types_intersect(&existing, target);
                let should_install = incompatible_parameter_default
                    || class_narrowing
                    || match existing.mode {
                        mode if mode.is_unknown_or_non_vector() => true,
                        // A NULL default in a function signature means "the
                        // caller may provide something else"; a positive type
                        // predicate proves the branch is in that non-default
                        // shape.
                        Mode::Null => target.mode != Mode::Null,
                        Mode::Union => {
                            // Existing union: only narrow if it contains the
                            // predicate's mode (the predicate confirms one
                            // member); otherwise leave untouched.
                            target.mode == Mode::Union
                                || existing
                                    .members
                                    .as_ref()
                                    .map(|ms| {
                                        ms.iter().any(|m| {
                                            target.mode == Mode::Union || m.mode == target.mode
                                        })
                                    })
                                    .unwrap_or(false)
                        }
                        other => {
                            // Known atomic: narrow only if it already
                            // matches the predicate (idempotent). Incompatible
                            // known modes are left untouched.
                            if target.mode == Mode::Union {
                                target
                                    .members
                                    .as_ref()
                                    .map(|ms| ms.iter().any(|m| m.mode == other))
                                    .unwrap_or(false)
                            } else {
                                other == target.mode
                            }
                        }
                    };
                if should_install
                    && (incompatible_parameter_default
                        || class_narrowing
                        || existing.mode.is_unknown_or_non_vector()
                        || matches!(existing.mode, Mode::Null | Mode::Union))
                {
                    let narrowed = guarded_type(scope, var, &existing, target);
                    scope.insert_narrowed(var.clone(), narrowed);
                    return Some(var.as_str());
                }
                // `is.null(x)` leaves a NULL default's type unchanged but
                // proves it on this path, so a later `Supplied` keeps it
                // (see the `Supplied` arm's narrowed-binding guard).
                if target.mode == Mode::Null
                    && existing.mode == Mode::Null
                    && scope.is_default_parameter(var)
                {
                    scope.insert_narrowed(var.clone(), existing);
                }
            }
        }
        (Narrowing::Positive { var, target }, NarrowingBranch::Else)
        | (Narrowing::Negative { var, target }, NarrowingBranch::Then) => {
            // Only NULL has a representable negative-path complement.
            if target.mode == Mode::Null && narrow_away_from_null_in(scope, var) {
                return Some(var.as_str());
            }
            if let Some(existing) = scope.get(var)
                && proven_class_guard(scope, var, existing, target)
            {
                scope.insert_narrowed(var.clone(), RType::unknown());
                return Some(var.as_str());
            }
            // When a mode predicate's false path proves the runtime value
            // is not any tested mode, the recorded type cannot describe it
            // here; degrade to unknown in this branch only. For a defaulted
            // parameter that type is only the omitted-argument call shape
            // (`diagnostic_parameter_type`); for any other binding R never
            // enters the branch, so code there cannot be proven to fail, the
            // mirror of `disjoint_mode_guard`. A known class on the value or
            // any union member keeps its type: `is.numeric()` is FALSE for a
            // Date or factor. A class predicate's false path rejects the
            // class claim, not the mode, so it never degrades, and mixed
            // unions keep any surviving member.
            if is_mode_predicate(target)
                && let Some(existing) = scope.get(var)
                && !existing.class.has_known_class()
                && existing.members.as_ref().is_none_or(|members| {
                    members.iter().all(|member| !member.class.has_known_class())
                })
                && type_is_exactly_tested_family(existing, target)
            {
                scope.insert_narrowed(var.clone(), RType::unknown());
                return Some(var.as_str());
            }
        }
        (Narrowing::Negative { var, target }, NarrowingBranch::Else) => {
            if install_positive_narrowing(scope, var, target) {
                return Some(var.as_str());
            }
        }
        (Narrowing::NonNullElse { var }, NarrowingBranch::Else) => {
            if narrow_away_from_null_in(scope, var) {
                return Some(var.as_str());
            }
        }
        (Narrowing::ScalarElse { var, target }, NarrowingBranch::Else) => {
            if let Some(existing) = scope.get(var).cloned() {
                // A concrete NULL local cannot satisfy length(x) == 1. A
                // parameter default is not exhaustive: callers can pass a scalar.
                if existing.mode == Mode::Null && !scope.is_default_parameter(var) {
                    scope.unreachable = true;
                } else {
                    let mut scalar = match target {
                        Some(target) => guarded_type(scope, var, &existing, target),
                        None if existing.mode == Mode::Null => RType::unknown(),
                        None => existing,
                    };
                    scalar.length = Length::One;
                    scope.insert_narrowed(var.clone(), scalar);
                    return Some(var.as_str());
                }
            }
        }
        (Narrowing::Unreached { var }, NarrowingBranch::Then) => {
            scope.insert_narrowed(var.clone(), RType::unknown());
            return Some(var.as_str());
        }
        (Narrowing::LengthAtLeast { var, min }, NarrowingBranch::Then) => {
            if let Some(mut existing) = scope.get(var).cloned()
                && refine_length_at_least(&mut existing, *min)
            {
                scope.insert_narrowed(var.clone(), existing);
                return Some(var.as_str());
            }
        }
        (Narrowing::ScalarThen { var }, NarrowingBranch::Then) => {
            scope.clear_loop_vector(var);
        }
        // Only the omitted-call type goes; an earlier guard's fact stays.
        // The `is.null(x)` NULL-default proof in the Positive arm above
        // relies on this: it marks `x` narrowed so that a nested
        // `if (!missing(x))` keeps the NULL for `f(NULL)`.
        (Narrowing::Supplied { var }, NarrowingBranch::Then)
            if scope.is_default_parameter(var) && !scope.narrowed_bindings.contains(var) =>
        {
            scope.insert_narrowed(var.clone(), RType::unknown());
            return Some(var.as_str());
        }
        _ => {}
    }
    None
}

/// The target of a predicate a compound guard accepts: a one-argument
/// type predicate, or `inherits(x, "cls")` with a literal class.
pub(super) fn compound_predicate_target(name: &str, args: &[Arg]) -> Option<RType> {
    match crate::semantic_lists::bare_name(name) {
        "inherits" if args.len() == 2 => predicate_call_target("inherits", args),
        name if args.len() == 1 => predicate_target(name),
        _ => None,
    }
}

/// Whether `target` tests only a mode (`is.list`, `is.numeric`, ...).
/// `Mode::Opaque` targets are class predicates (`inherits`, `is.<class>`),
/// and a concrete mode can still carry a class claim (`is.data.frame` is
/// list + "data.frame").
pub(super) fn is_mode_predicate(target: &RType) -> bool {
    matches!(
        target.mode,
        Mode::Logical
            | Mode::Integer
            | Mode::Double
            | Mode::Character
            | Mode::Complex
            | Mode::Raw
            | Mode::List
            | Mode::Function
            | Mode::Union
    ) && !target.class.has_known_class()
}

/// A passing mode guard on a binding ry typed with no member of the tested
/// mode, other than a default parameter (which installs the tested type).
/// Either the branch is dead or a caller passed what ry's type misses. The
/// tested type would make dead branches report errors on it (`dof + 1`
/// under `is.character(dof)`), so the branch sees an unknown value instead
/// (#741, #752).
pub(super) fn disjoint_mode_guard(
    scope: &Scope,
    var: &str,
    existing: &RType,
    target: &RType,
) -> bool {
    is_mode_predicate(target)
        && !existing.mode.is_unknown_or_non_vector()
        && existing.mode != Mode::Null
        && !scope.is_default_parameter(var)
        && !types_intersect(existing, target)
}

/// Base `is.numeric.Date`, `is.numeric.POSIXt` and `is.numeric.difftime`
/// return FALSE, and so does the primitive for a factor. Any other class
/// keeps `is.numeric()` TRUE for an integer or double. Whether every value
/// of `existing` carries one of these classes.
pub(super) fn never_numeric(existing: &RType) -> bool {
    let rejected = |cv: &ClassVector| {
        ["Date", "POSIXt", "difftime", "factor"]
            .iter()
            .any(|class| cv.contains(class))
    };
    rejected(&existing.class)
        || existing.members.as_ref().is_some_and(|members| {
            !members.is_empty() && members.iter().all(|member| rejected(&member.class))
        })
}

/// A failing class test (`!inherits(x, "Date")`) on a value whose fully known
/// classes include every tested class: R never enters that branch.
pub(super) fn proven_class_guard(
    scope: &Scope,
    var: &str,
    existing: &RType,
    target: &RType,
) -> bool {
    target.class.has_known_class()
        && existing.class.has_known_class()
        && !existing.class.guarded
        && (existing.class.len as usize) < existing.class.names.len()
        && !scope.is_default_parameter(var)
        && target
            .class
            .names
            .iter()
            .take(target.class.len as usize)
            .all(|class| {
                class
                    .as_deref()
                    .is_some_and(|class| existing.class.contains(class))
            })
}

pub(super) fn install_positive_narrowing(scope: &mut Scope, var: &str, target: &RType) -> bool {
    let Some(existing) = scope.get(var).cloned() else {
        return false;
    };
    if disjoint_mode_guard(scope, var, &existing, target) {
        scope.insert_narrowed(var.to_string(), RType::unknown());
        return true;
    }
    let class_narrowing = target.class.has_known_class();
    let incompatible_parameter_default =
        scope.is_default_parameter(var) && !types_intersect(&existing, target);
    let should_install = incompatible_parameter_default
        || class_narrowing
        || existing.mode.is_unknown_or_non_vector()
        || matches!(existing.mode, Mode::Null | Mode::Union);
    if should_install {
        let narrowed = guarded_type(scope, var, &existing, target);
        scope.insert_narrowed(var.to_string(), narrowed);
        return true;
    }
    false
}
