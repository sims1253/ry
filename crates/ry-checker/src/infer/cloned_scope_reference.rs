//! Test-only reference implementation for journal storage parity.
use super::*;

impl Checker {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_cloned_if(
        &mut self,
        scope: &mut Scope,
        narrowing: &Narrowing,
        failed_ns: &Option<(String, bool)>,
        literal_cond: Option<bool>,
        then: &[Stmt],
        else_: Option<&[Stmt]>,
        mut returns: Option<&mut Vec<RType>>,
    ) -> Option<RType> {
        let has_else = else_.is_some();
        let base_loop_vectors = scope.loop_vector_bindings.clone();
        let (mut then_scope, mut else_scope, narrowed) = apply_narrowing(scope, narrowing);
        apply_failed_namespace_branch(&mut then_scope, failed_ns, NarrowingBranch::Then);
        apply_failed_namespace_branch(&mut else_scope, failed_ns, NarrowingBranch::Else);
        // Pre-`if` views of the guard-narrowed names, captured before the
        // merge below replaces them: the union-guard refinement compares
        // against the original parent types, never the merged ones.
        let narrowed_originals: Vec<(String, Option<RType>, bool)> = narrowed
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    scope.get(name).cloned(),
                    scope.is_default_parameter(name),
                )
            })
            .collect();
        let guarded_len = self.guarded_null_names.len();
        narrowing.collect_names(&mut self.guarded_null_names);
        let then_null_entry: Vec<String> = self.guarded_null_names[guarded_len..]
            .iter()
            .filter(|name| then_scope.get(name.as_str()).is_some_and(type_carries_null))
            .cloned()
            .collect();
        let else_null_entry: Vec<String> = self.guarded_null_names[guarded_len..]
            .iter()
            .filter(|name| else_scope.get(name.as_str()).is_some_and(type_carries_null))
            .cloned()
            .collect();
        then_scope.branch_only_base_shadow.clear();
        else_scope.branch_only_base_shadow.clear();
        self.tail_unseen_exit_nulls.clear();
        let then_value = self.walk_if_arm(
            then,
            literal_cond == Some(false),
            &mut then_scope,
            returns.as_deref_mut(),
        );
        let then_unseen_nulls = std::mem::take(&mut self.tail_unseen_exit_nulls);
        self.tail_unseen_exit_nulls.clear();
        let else_value = match else_ {
            Some(else_) => {
                self.walk_if_arm(else_, literal_cond == Some(true), &mut else_scope, returns)
            }
            None => Some(RType::new(Mode::Null, Length::Zero)),
        };
        let else_unseen_nulls = std::mem::take(&mut self.tail_unseen_exit_nulls);
        self.guarded_null_names.truncate(guarded_len);
        // Same join as `box_imports::join_box_provenance`, over whole branch
        // scopes instead of journal deltas.
        let box_provenance: Vec<_> = {
            let mut paths = Vec::new();
            if !then_scope.unreachable {
                paths.push(&then_scope.box_objects);
            }
            if !has_else {
                paths.push(&scope.box_objects);
            } else if !else_scope.unreachable {
                paths.push(&else_scope.box_objects);
            }
            let names: FxSet<&String> = (scope.box_objects.keys())
                .chain(paths.iter().flat_map(|path| path.keys()))
                .collect();
            names
                .into_iter()
                .filter_map(|name| {
                    let mut objects = paths.iter().map(|path| path.get(name));
                    let first = objects.next()?;
                    let joined = if objects.all(|other| other == first) {
                        first.cloned()
                    } else {
                        Some(box_imports::BoxObject::OpaqueCall)
                    };
                    Some((name.clone(), joined))
                })
                .collect()
        };
        // Refinements normally remain branch-local (see
        // `apply_narrowing`). A diverging arm is the exception: the
        // continuation is reachable only through its sibling, so its
        // recorded refinements are facts in the parent scope.
        // Return-blind, matching the journal's continuation view
        // (`DivergenceView`).
        let then_diverges = (scope.loop_frame.is_some() && then_scope.unreachable)
            || self.block_diverges_for_continuation(then);
        let else_diverges = (scope.loop_frame.is_some() && else_scope.unreachable)
            || else_.is_some_and(|statements| self.block_diverges_for_continuation(statements));
        let guard_may_refine =
            narrowed_originals
                .iter()
                .any(|(name, original, original_default_parameter)| {
                    original
                        .as_ref()
                        .is_some_and(|original| narrow_away_from_null(original).is_some())
                        || [&then_scope, &else_scope].into_iter().any(|arm| {
                            let view = BranchGuardView::new(
                                arm.get(name.as_str()),
                                arm.narrowed_bindings.contains(name.as_str()),
                                arm.is_default_parameter(name.as_str()),
                            );
                            view.is_unknown_narrowing()
                                || ((*original_default_parameter || view.default_parameter)
                                    && view.is_concrete_non_null_narrowing())
                                || original.as_ref().is_some_and(|original| {
                                    view.is_length_bound_narrowing(original)
                                })
                        })
                });
        let guard_may_refine =
            guard_may_refine && !super::ops_chooser::operator_rebound(self, "return", scope);
        let binds_return = |arm: &Scope| {
            ["return", "`return`"]
                .iter()
                .any(|name| arm.get(name) != scope.get(name))
        };
        let then_return_diverges = guard_may_refine
            && !then_diverges
            && !binds_return(&then_scope)
            && self.block_diverges(then);
        let else_return_diverges = guard_may_refine
            && !else_diverges
            && !binds_return(&else_scope)
            && else_.is_some_and(|statements| self.block_diverges(statements));
        // Merge branch bindings back into the parent scope. In R,
        // assignments inside an `if` branch leak to the enclosing
        // scope, so a name bound conditionally must still be visible
        // after the `if` (otherwise uses fire RY010 false positives).
        self.merge_branch_bindings_with_shadow(
            scope,
            &then_scope,
            &else_scope,
            (then, else_),
            &narrowed,
            literal_cond.is_none()
                && !then_diverges
                && !else_diverges
                && !then_return_diverges
                && !else_return_diverges,
            literal_cond,
            then_diverges,
            else_diverges,
        );
        // Mirror the journal join: a continuing arm keeps a scalar fact only
        // if it still holds it, and passes on its binding uncertainty.
        scope.scalar_asserted_bindings.retain(|name| {
            (then_diverges || then_scope.scalar_asserted_bindings.contains(name))
                && (!has_else
                    || else_diverges
                    || else_scope.scalar_asserted_bindings.contains(name))
        });
        scope.failed_namespaces = join_failed_namespaces(
            &scope.failed_namespaces,
            &then_scope.failed_namespaces,
            &else_scope.failed_namespaces,
            then_diverges,
            else_diverges,
        );
        scope.uncertainty |= then_scope.uncertainty.continuing(then_diverges)
            | else_scope.uncertainty.continuing(else_diverges);
        let mut loop_vectors_after = FxSet::default();
        if !then_diverges && literal_cond != Some(false) {
            loop_vectors_after.extend(then_scope.loop_vector_bindings.iter().cloned());
        }
        if !else_diverges && literal_cond != Some(true) {
            loop_vectors_after.extend(if has_else {
                else_scope.loop_vector_bindings.iter().cloned()
            } else {
                base_loop_vectors.iter().cloned()
            });
        }
        let continuation = match (then_diverges, else_, else_diverges) {
            (true, Some(_), false) | (true, None, _) => Some(&else_scope),
            (false, Some(_), true) => Some(&then_scope),
            _ => None,
        };
        if let Some(continuation) = continuation {
            self.copy_continuation_narrowing(scope, continuation, &narrowed);
        }
        // Mirror of the journal walk's `union_guard_facts`: the exact
        // union-minus-NULL continuation refinement a null-guard proves.
        // Both walks share `union_guard_continuation_refinement`, so the
        // parity harness cannot drift on this behavior.
        for (name, original, original_default_parameter) in narrowed_originals {
            let Some(original) = original else {
                continue;
            };
            let then_view = BranchGuardView::new(
                then_scope.get(name.as_str()),
                then_scope.narrowed_bindings.contains(name.as_str()),
                then_scope.is_default_parameter(name.as_str()),
            );
            let else_view = BranchGuardView::new(
                else_scope.get(name.as_str()),
                else_scope.narrowed_bindings.contains(name.as_str()),
                else_scope.is_default_parameter(name.as_str()),
            );
            let then_may_exit_unseen = !then_diverges
                && !else_diverges
                && then_null_entry.iter().any(|n| n == &name)
                && then_unseen_nulls.iter().any(|n| n == &name);
            let else_may_exit_unseen = !else_diverges
                && !then_diverges
                && else_null_entry.iter().any(|n| n == &name)
                && else_unseen_nulls.iter().any(|n| n == &name);
            let Some(refined) = union_guard_continuation_refinement(UnionGuardViews {
                original: &original,
                then: then_view,
                else_: else_view,
                original_default_parameter,
                then_return_diverges,
                else_return_diverges,
                then_may_exit_unseen,
                else_may_exit_unseen,
                then_reaches: !then_scope.unreachable,
                else_reaches: has_else && !else_scope.unreachable,
                has_else,
            }) else {
                continue;
            };
            scope.insert_narrowed(name, refined);
        }
        scope.loop_vector_bindings = loop_vectors_after;
        scope.apply_box_provenance(box_provenance);
        // When both explicit arms throw, no route reaches the
        // enclosing block's continuation.
        if has_else && then_scope.unreachable && else_scope.unreachable {
            scope.unreachable = true;
        }
        self.propagate_nested_unseen_exits(
            guarded_len,
            &narrowed,
            !then_diverges && !then_return_diverges,
            !else_diverges && !else_return_diverges,
            &then_null_entry,
            &else_null_entry,
            then_unseen_nulls,
            else_unseen_nulls,
        );
        super::branch::join_branch_tail(
            then_scope.unreachable,
            has_else && else_scope.unreachable,
            then_value,
            else_value,
        )
    }
    pub(crate) fn merge_branch_bindings(
        &self,
        scope: &mut Scope,
        then_scope: &Scope,
        else_scope: &Scope,
        branches: (&[Stmt], Option<&[Stmt]>),
        narrowed: &HashSet<String>,
    ) {
        self.merge_branch_bindings_with_shadow(
            scope, then_scope, else_scope, branches, narrowed, true, None, false, false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_branch_bindings_with_shadow(
        &self,
        scope: &mut Scope,
        then_scope: &Scope,
        else_scope: &Scope,
        branches: (&[Stmt], Option<&[Stmt]>),
        narrowed: &HashSet<String>,
        allow_branch_shadow: bool,
        literal_cond: Option<bool>,
        then_diverges: bool,
        else_diverges: bool,
    ) {
        let has_else = branches.1.is_some();
        // Types can compare equal after replacing a literal function. Do not
        // carry its identity or constant result across a branch merge.
        scope.clear_ops_facts();
        scope.clear_known_strings();
        scope.clear_condition_aliases();
        // The caller passes on dynamic bindings only from continuing arms.
        scope.uncertainty |= Uncertainty {
            dynamic_bindings: false,
            ..then_scope.uncertainty | else_scope.uncertainty
        };
        // A diverging branch contributes no state to the continuation. Treat
        // its live sibling as the only arm, while retaining the parent path
        // for a one-arm `if` whose then branch can continue.
        let then_reaches = !then_scope.unreachable;
        let else_reaches = has_else && !else_scope.unreachable;
        let then_vo_reaches = then_reaches && literal_cond != Some(false) && !then_diverges;
        let else_vo_reaches = if has_else {
            else_reaches && literal_cond != Some(true) && !else_diverges
        } else {
            literal_cond != Some(true) && !else_diverges
        };
        let (then_merges, else_merges) = merging_arms(
            scope.loop_frame.is_some(),
            has_else,
            then_reaches,
            else_reaches,
        );
        if then_merges && then_scope.data_mask_env_unknown()
            || else_merges && else_scope.data_mask_env_unknown()
        {
            scope.invalidate_data_mask_env();
        }
        if scope.loop_frame.is_some() && !then_reaches && !has_else {
            return;
        }
        // Function values can have equal inferred types while denoting
        // different lexical definitions. A branch merge must not retain an
        // exact declaration target unless every reachable continuation
        // still carries that same source identity.
        let lexical_names: Vec<_> = scope.lexical_definitions.keys().cloned().collect();
        for name in lexical_names {
            let original = scope.lexical_definition(&name);
            let then_agrees = !then_reaches || then_scope.lexical_definition(&name) == original;
            let else_agrees = if has_else {
                !else_reaches || else_scope.lexical_definition(&name) == original
            } else {
                true
            };
            if !then_agrees || !else_agrees {
                scope.forget_lexical_definition(&name);
            }
        }
        if has_else && then_reaches != else_reaches {
            let continuation = if then_reaches { then_scope } else { else_scope };
            for (name, ty) in &continuation.bindings {
                if narrowed.contains(name) && continuation.narrowed_bindings.contains(name) {
                    continue;
                }
                let continuation_origin = continuation.binding_origin(name);
                let continuation_value_origin = continuation.value_origin(name).cloned();
                if scope.get(name) != Some(ty) {
                    // The continuation is the only route forward, so its
                    // provenance is a fact in the parent (same capture-
                    // insert-remark shape as `assign_replacement_target`).
                    let had_list_origin = continuation.has_list_origin(name);
                    scope.insert(name.clone(), ty.clone());
                    if had_list_origin {
                        scope.mark_list_origin(name.clone());
                    }
                    if continuation_origin != crate::use_facts::TypeOrigin::Inferred {
                        scope.set_binding_origin(name.clone(), continuation_origin);
                    }
                    if let Some(vo) = continuation_value_origin {
                        scope.set_value_origin(name.clone(), vo);
                    }
                } else {
                    if scope.binding_origin(name) != continuation_origin {
                        scope.set_binding_origin(name.clone(), continuation_origin);
                    }
                    if scope.value_origin(name) != continuation_value_origin.as_ref() {
                        match continuation_value_origin {
                            Some(vo) => scope.set_value_origin(name.clone(), vo),
                            None => scope.clear_value_origin(name),
                        }
                    }
                }
            }
            return;
        }

        // Collect the candidate names (only those that differ from the
        // parent) without holding a borrow of `scope` while we mutate it.
        let mut branch_types: HashMap<&str, (Option<&RType>, Option<&RType>)> = HashMap::new();
        for (name, t) in &then_scope.bindings {
            // Only the marker installed by `apply_narrowing` is
            // branch-local. An ordinary `Scope::insert` clears that marker,
            // so a rebinding of a narrowed name is always merged even when
            // its type is opaque during an early fixpoint iteration.
            if narrowed.contains(name) && then_scope.narrowed_bindings.contains(name) {
                continue;
            }
            match scope.get(name) {
                Some(existing) if existing == t => {}
                _ => {
                    branch_types.entry(name).or_insert((None, None)).0 = Some(t);
                }
            }
        }
        if has_else {
            for (name, t) in &else_scope.bindings {
                // See the then-branch loop: only a pure narrowing
                // refinement is branch-local.
                if narrowed.contains(name) && else_scope.narrowed_bindings.contains(name) {
                    continue;
                }
                match scope.get(name) {
                    Some(existing) if existing == t => {}
                    _ => {
                        branch_types.entry(name).or_insert((None, None)).1 = Some(t);
                    }
                }
            }
        }
        // Scope differences alone do not prove assignment: loop inference
        // can expose a body write even when the loop executes zero times.
        let definitely_rebound = if branch_types
            .values()
            .any(|(a, b)| a.is_some() && b.is_some())
        {
            let mut names = definitely_assigned_names(branches.0);
            let other = definitely_assigned_names(branches.1.unwrap_or_default());
            names.retain(|name| other.contains(name));
            names
        } else {
            HashSet::new()
        };
        for (&name, &(then_t, else_t)) in &branch_types {
            let original_origin = scope.binding_origin(name);
            let then_origin =
                if narrowed.contains(name) && then_scope.narrowed_bindings.contains(name) {
                    original_origin
                } else {
                    then_scope.binding_origin(name)
                };
            let else_origin = if !has_else
                || (narrowed.contains(name) && else_scope.narrowed_bindings.contains(name))
            {
                original_origin
            } else {
                else_scope.binding_origin(name)
            };
            let original_value_origin = scope.value_origin(name).cloned();
            let then_value_origin =
                if narrowed.contains(name) && then_scope.narrowed_bindings.contains(name) {
                    original_value_origin.as_ref()
                } else {
                    then_scope.value_origin(name)
                };
            let else_value_origin = if !has_else
                || (narrowed.contains(name) && else_scope.narrowed_bindings.contains(name))
            {
                original_value_origin.as_ref()
            } else {
                else_scope.value_origin(name)
            };
            let merged_value_origin = super::branch::join_feasible_value_origin(
                then_vo_reaches,
                else_vo_reaches,
                then_value_origin,
                else_value_origin,
            );
            let (merged, merged_origin) = match (then_t, else_t) {
                (Some(a), Some(b)) => {
                    let joined = a.clone().join(b.clone());
                    let joined_origin = then_origin.join(else_origin);
                    match scope.get(name) {
                        Some(parent) if !definitely_rebound.contains(name) => (
                            parent.clone().join(joined),
                            original_origin.join(joined_origin),
                        ),
                        _ => (joined, joined_origin),
                    }
                }
                (Some(a), None) | (None, Some(a)) => {
                    // One path keeps the parent binding, including an
                    // unchanged assignment or an implicit no-else path.
                    // If no parent binding exists, the name may be missing.
                    match scope.get(name) {
                        Some(parent) => (
                            parent.clone().join(a.clone()),
                            then_origin.join(else_origin),
                        ),
                        None if allow_branch_shadow
                            && self.single_branch_falls_back_to_base_function(name, a, scope) =>
                        {
                            let merged = a.clone().join(RType::scalar(Mode::Function));
                            scope.insert(name, merged);
                            scope.branch_only_base_shadow.insert(name.to_string());
                            continue;
                        }
                        None => (RType::unknown(), crate::use_facts::TypeOrigin::Inferred),
                    }
                }
                (None, None) => continue,
            };
            // A branch scope that does not bind the name (an implicit
            // no-`else`, or an arm that never assigns it) cannot supply a
            // non-list value at any later use — reading the name on that
            // path errors first — so absence is vacuous agreement. A branch
            // that keeps the parent binding (inherited into the clone)
            // demands the parent's marker instead.
            let then_list =
                !then_scope.bindings.contains_key(name) || then_scope.has_list_origin(name);
            let else_list =
                !else_scope.bindings.contains_key(name) || else_scope.has_list_origin(name);
            let keeps_list_origin = then_list && else_list;
            scope.insert(name, merged);
            if keeps_list_origin {
                scope.mark_list_origin(name);
            }
            if merged_origin != crate::use_facts::TypeOrigin::Inferred {
                scope.set_binding_origin(name, merged_origin);
            }
            if let Some(vo) = merged_value_origin {
                scope.set_value_origin(name, vo);
            }
        }
        // Also merge origin-only changes (where a branch reassigned a declared
        // binding to an inferred value of the exact same `RType`). Skip names
        // already finalized by `branch_types` above so we do not re-read their
        // post-merge origin as `original_origin`.
        let origin_names: HashSet<String> = scope
            .binding_origins
            .keys()
            .chain(scope.value_origins.keys())
            .filter(|name| !branch_types.contains_key(name.as_str()))
            .cloned()
            .collect();
        for name in origin_names {
            let original_origin = scope.binding_origin(&name);
            let then_origin =
                if narrowed.contains(&name) && then_scope.narrowed_bindings.contains(&name) {
                    original_origin
                } else {
                    then_scope.binding_origin(&name)
                };
            let else_origin = if !has_else
                || (narrowed.contains(&name) && else_scope.narrowed_bindings.contains(&name))
            {
                original_origin
            } else {
                else_scope.binding_origin(&name)
            };
            let joined_origin = then_origin.join(else_origin);
            if joined_origin != original_origin {
                scope.set_binding_origin(name.clone(), joined_origin);
            }
            let original_value_origin = scope.value_origin(&name).cloned();
            let then_value_origin =
                if narrowed.contains(&name) && then_scope.narrowed_bindings.contains(&name) {
                    original_value_origin.as_ref()
                } else {
                    then_scope.value_origin(&name)
                };
            let else_value_origin = if !has_else
                || (narrowed.contains(&name) && else_scope.narrowed_bindings.contains(&name))
            {
                original_value_origin.as_ref()
            } else {
                else_scope.value_origin(&name)
            };
            let merged_value_origin = super::branch::join_feasible_value_origin(
                then_vo_reaches,
                else_vo_reaches,
                then_value_origin,
                else_value_origin,
            );
            if merged_value_origin != original_value_origin {
                match merged_value_origin {
                    Some(vo) => scope.set_value_origin(name, vo),
                    None => scope.clear_value_origin(&name),
                }
            }
        }
    }

    /// Copy only the type facts produced by `apply_narrowing` from a branch
    /// known to be the sole route to the continuation. Assignments continue
    /// to use `merge_branch_bindings`; this avoids changing its established
    /// branch-merge and lazy-default semantics.
    fn copy_continuation_narrowing(
        &self,
        scope: &mut Scope,
        continuation: &Scope,
        narrowed: &HashSet<String>,
    ) {
        for name in narrowed {
            if let Some(ty) = continuation.get(name) {
                let binding_origin = continuation.binding_origin(name);
                let value_origin = continuation.value_origin(name).cloned();
                if continuation.is_default_parameter(name) {
                    scope.insert_parameter_default(name.clone(), ty.clone());
                    // Mirrors the journal walk's non-NULL guard mark (#970, #1002).
                    if BranchGuardView::new(
                        Some(ty),
                        continuation.narrowed_bindings.contains(name),
                        true,
                    )
                    .excludes_null_narrowing()
                    {
                        scope.insert_narrowed(name.clone(), ty.clone());
                    }
                } else {
                    scope.insert(name.clone(), ty.clone());
                }
                if binding_origin != crate::use_facts::TypeOrigin::Inferred {
                    scope.set_binding_origin(name.clone(), binding_origin);
                }
                if let Some(vo) = value_origin {
                    scope.set_value_origin(name.clone(), vo);
                }
            }
        }
    }
}
