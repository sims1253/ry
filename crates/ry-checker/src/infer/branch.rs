//! `if` arm walking and the guard-narrowing merge of its continuation.

use super::*;

impl Checker {
    /// Walk one `if` arm. A `dead` arm is the one a literal condition never
    /// takes: it is walked as usual, so its bindings still reach the
    /// continuation, but emits nothing because R never evaluates it.
    pub(super) fn walk_if_arm(
        &mut self,
        statements: &[Stmt],
        dead: bool,
        scope: &mut Scope,
        mut returns: Option<&mut Vec<RType>>,
    ) -> Option<RType> {
        let outer = self.in_dead_arm;
        self.in_dead_arm |= dead;
        let mut tail = None;
        self.walk_block_with(statements, |checker, statement, last| {
            let value = checker.walk_stmt(statement, scope, returns.as_deref_mut());
            if last {
                tail = value;
            }
        });
        self.in_dead_arm = outer;
        tail
    }

    /// Walk one arm for [`Self::walk_journal_if`] and return its value
    /// when the `if` is walked as one.
    fn walk_journal_arm(
        &mut self,
        arm: IfArm<'_>,
        dead: bool,
        scope: &mut Scope,
        walk: &mut IfWalk<'_>,
    ) -> Option<RType> {
        // Correlated guards (`if (flag) msg <- "a"; if (flag) use(msg)`) read
        // the branch-only variable inside another conditional arm. Clear the
        // outer branch-only base-shadow marks for the arm and restore them
        // afterward so only unconditional reads at the outer level trigger
        // RY010 (#360).
        let saved_branch_shadow = std::mem::take(&mut scope.branch_only_base_shadow);
        let result = if let (IfArm::Statements(statements), IfWalk::Statement(returns)) =
            (arm, &mut *walk)
        {
            self.walk_if_arm(statements, dead, scope, returns.as_deref_mut())
        } else {
            let outer = self.in_dead_arm;
            self.in_dead_arm |= dead;
            let value = match arm {
                IfArm::Statements(statements) => self.infer_braced(statements, scope),
                IfArm::Expr(expression) => self.infer(expression, scope),
            };
            self.in_dead_arm = outer;
            Some(value)
        };
        scope.branch_only_base_shadow = saved_branch_shadow;
        result
    }

    fn arm_diverges(&self, arm: IfArm<'_>) -> bool {
        match arm {
            IfArm::Statements(statements) => self.block_diverges(statements),
            IfArm::Expr(expression) => self.expr_diverges_full(expression),
        }
    }

    /// Propagate tail unseen-exit NULL witnesses from a nested `if`'s arms
    /// up to enclosing guards. An arm's witness is forwarded only when that
    /// arm can reach its unseen tail (not already diverging), and for any
    /// name tested by this inner guard only when that arm carried `NULL` at
    /// entry. Shared by the journal walk and the test-only cloned-scope
    /// reference.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn propagate_nested_unseen_exits(
        &mut self,
        guarded_len: usize,
        narrowed: &HashSet<String>,
        then_can_reach_tail: bool,
        else_can_reach_tail: bool,
        then_null_entry: &[String],
        else_null_entry: &[String],
        then_unseen_nulls: Vec<String>,
        else_unseen_nulls: Vec<String>,
    ) {
        self.tail_unseen_exit_nulls.clear();
        if guarded_len == 0 {
            return;
        }
        let mut forward = |can_reach: bool, witnesses: Vec<String>, entry: &[String]| {
            if !can_reach {
                return;
            }
            for name in witnesses {
                let entry_ok = !narrowed.contains(&name) || entry.contains(&name);
                if entry_ok
                    && self.guarded_null_names.contains(&name)
                    && !self.tail_unseen_exit_nulls.contains(&name)
                {
                    self.tail_unseen_exit_nulls.push(name);
                }
            }
        };
        forward(then_can_reach_tail, then_unseen_nulls, then_null_entry);
        forward(else_can_reach_tail, else_unseen_nulls, else_null_entry);
    }

    fn arm_diverges_for_continuation(&self, arm: IfArm<'_>) -> bool {
        match arm {
            IfArm::Statements(statements) => self.block_diverges_for_continuation(statements),
            IfArm::Expr(expression) => {
                self.expr_diverges(expression, &mut HashSet::new(), DivergenceView::ReturnBlind)
            }
        }
    }

    /// Merge the bindings both arms of an `if` make into `scope`, wherever
    /// the `if` sits: R evaluates an arm in the enclosing frame. Returns the
    /// `if`'s value when `walk` is [`IfWalk::Value`].
    ///
    /// `literal_cond` is the value of a literal `TRUE`/`FALSE` condition;
    /// the arm it never takes contributes no loop-vector alternative and
    /// is walked without diagnostics.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_journal_if(
        &mut self,
        scope: &mut Scope,
        narrowing: &Narrowing,
        failed_ns: &Option<(String, bool)>,
        literal_cond: Option<bool>,
        then: IfArm<'_>,
        else_: Option<IfArm<'_>>,
        mut walk: IfWalk<'_>,
    ) -> Option<RType> {
        let mut narrowed = HashSet::new();
        let guarded_len = self.guarded_null_names.len();
        narrowing.collect_names(&mut self.guarded_null_names);
        let saved_executed_attachments = self.executed_attachments.clone();
        let saved_selective_bindings = self.selective_attached_bindings.clone();
        let mark = scope.begin_snapshot();
        for name in apply_narrowing_branch(scope, narrowing, NarrowingBranch::Then) {
            narrowed.insert(name.to_string());
        }
        apply_failed_namespace_branch(scope, failed_ns, NarrowingBranch::Then);
        let then_null_entry: Vec<String> = self.guarded_null_names[guarded_len..]
            .iter()
            .filter(|name| scope.get(name.as_str()).is_some_and(type_carries_null))
            .cloned()
            .collect();
        self.tail_unseen_exit_nulls.clear();
        let then_value = self.walk_journal_arm(then, literal_cond == Some(false), scope, &mut walk);
        let then_unseen_nulls = std::mem::take(&mut self.tail_unseen_exit_nulls);
        let then_executed_attachments = std::mem::replace(
            &mut self.executed_attachments,
            saved_executed_attachments.clone(),
        );
        let then_selective_bindings = std::mem::replace(
            &mut self.selective_attached_bindings,
            saved_selective_bindings.clone(),
        );
        // Moved out, not cloned: `finish_snapshot` restores the
        // field wholesale from the mark, so the taken set is the
        // arm-final state and the restore is unaffected.
        let then_failed_namespaces = std::mem::take(&mut scope.failed_namespaces);
        let mut then_delta =
            scope.finish_snapshot(mark, std::mem::take(&mut self.journal_delta_cache));
        let mark = scope.begin_snapshot();
        for name in apply_narrowing_branch(scope, narrowing, NarrowingBranch::Else) {
            narrowed.insert(name.to_string());
        }
        apply_failed_namespace_branch(scope, failed_ns, NarrowingBranch::Else);
        let else_null_entry: Vec<String> = self.guarded_null_names[guarded_len..]
            .iter()
            .filter(|name| scope.get(name.as_str()).is_some_and(type_carries_null))
            .cloned()
            .collect();
        self.tail_unseen_exit_nulls.clear();
        // Without an `else`, R returns NULL on the FALSE path.
        let else_value = match else_ {
            Some(arm) => self.walk_journal_arm(arm, literal_cond == Some(true), scope, &mut walk),
            None => Some(RType::new(Mode::Null, Length::Zero)),
        };
        let else_unseen_nulls = std::mem::take(&mut self.tail_unseen_exit_nulls);
        self.guarded_null_names.truncate(guarded_len);
        let else_executed_attachments =
            std::mem::replace(&mut self.executed_attachments, saved_executed_attachments);
        let else_selective_bindings = std::mem::replace(
            &mut self.selective_attached_bindings,
            saved_selective_bindings,
        );
        let else_failed_namespaces = std::mem::take(&mut scope.failed_namespaces);
        let mut else_delta =
            scope.finish_snapshot(mark, std::mem::take(&mut self.journal_delta_cache));
        let has_else = else_.is_some();
        let then_reaches = !then_delta.unreachable;
        let else_reaches = has_else && !else_delta.unreachable;
        // A literal condition selects one arm; the unselected side does not reach.
        let then_side_reaches = then_reaches && literal_cond != Some(false);
        let else_side_reaches = if has_else {
            else_reaches && literal_cond != Some(true)
        } else {
            literal_cond != Some(true)
        };
        match (then_side_reaches, else_side_reaches) {
            (true, false) => {
                self.executed_attachments = then_executed_attachments;
                self.selective_attached_bindings = then_selective_bindings;
            }
            (false, true) => {
                self.executed_attachments = else_executed_attachments;
                self.selective_attached_bindings = else_selective_bindings;
            }
            (true, true) => {
                self.executed_attachments = then_executed_attachments
                    .into_iter()
                    .filter_map(|(package, then_sel)| {
                        else_executed_attachments
                            .get(&package)
                            .map(|else_sel| (package, then_sel.join(else_sel)))
                    })
                    .collect();
                self.selective_attached_bindings = then_selective_bindings;
                self.selective_attached_bindings
                    .extend(else_selective_bindings);
            }
            (false, false) => {}
        }
        let value = join_branch_tail(
            then_delta.unreachable,
            has_else && else_delta.unreachable,
            then_value,
            else_value,
        );
        // Equal inferred function types do not prove equal lexical targets.
        // Drop an adopted declaration identity if any reaching branch may
        // bind the name to a different definition, even when its RType is
        // unchanged and the ordinary type merge skips that binding. A name
        // neither arm changed agrees, so only the deltas are visited: the
        // enclosing frames' definitions can number in the thousands (#697).
        let lexical_names: Vec<_> = then_delta
            .changed
            .keys()
            .chain(
                else_delta
                    .changed
                    .keys()
                    .filter(|name| !then_delta.changed.contains_key(*name)),
            )
            .filter(|name| scope.lexical_definitions.contains_key(*name))
            .cloned()
            .collect();
        for name in lexical_names {
            let original = scope.lexical_definition(&name);
            let then_agrees =
                !then_reaches || then_delta.lexical_definition(scope, &name) == original;
            let else_agrees =
                !else_reaches || else_delta.lexical_definition(scope, &name) == original;
            if !then_agrees || !else_agrees {
                scope.forget_lexical_definition(&name);
            }
        }
        let mut box_paths = Vec::new();
        if then_reaches {
            box_paths.push(Some(&then_delta));
        }
        if !has_else {
            box_paths.push(None);
        } else if else_reaches {
            box_paths.push(Some(&else_delta));
        }
        let box_provenance = box_imports::join_box_provenance(scope, &box_paths);
        let then_diverges_in_loop = scope.loop_frame.is_some() && then_delta.unreachable;
        let else_diverges_in_loop = scope.loop_frame.is_some() && else_delta.unreachable;
        // Continuation lookups may fall back to the original scope. Capture
        // those values before streaming independent binding merges into it.
        // Return-blind: else-branch narrowing of a `return`-guard must not
        // flow into continuations (`DivergenceView`).
        let then_diverges = then_diverges_in_loop || self.arm_diverges_for_continuation(then);
        let else_diverges = else_diverges_in_loop
            || else_.is_some_and(|arm| self.arm_diverges_for_continuation(arm));
        // Assertions before this `if` remain valid only if no continuing arm
        // can replace their binding. A same-typed assignment still invalidates
        // the proof, even though ordinary type merging would see no change.
        let lost_scalar_assertions: Vec<_> = scope
            .scalar_asserted_bindings
            .iter()
            .filter(|name| {
                !then_diverges
                    && !then_delta
                        .changed
                        .get(*name)
                        .is_none_or(|state| state.scalar_asserted)
                    || (has_else
                        && !else_diverges
                        && !else_delta
                            .changed
                            .get(*name)
                            .is_none_or(|state| state.scalar_asserted))
            })
            .cloned()
            .collect();
        for name in lost_scalar_assertions {
            scope.clear_scalar_asserted(&name);
        }
        // A failed-namespace fact reaches the join only if every
        // continuing arm still holds it: an arm-local clear (a call that
        // may have loaded the namespace) must not be undone by the
        // snapshot restore, and an arm-local install escapes only when
        // its sibling diverges. The base set read here is the pre-`if`
        // state again: each arm's `finish_snapshot` restored it (the
        // else mark was taken after the then restore).
        scope.failed_namespaces = join_failed_namespaces(
            &scope.failed_namespaces,
            &then_failed_namespaces,
            &else_failed_namespaces,
            then_diverges,
            else_diverges,
        );
        // A proven vector alternative survives the join when any continuing
        // arm still carries it.
        let mut vector_candidates: HashSet<String> =
            scope.loop_vector_bindings.iter().cloned().collect();
        for delta in [&then_delta, &else_delta] {
            vector_candidates.extend(
                delta
                    .changed
                    .iter()
                    .filter(|(_, state)| state.loop_vector)
                    .map(|(name, _)| name.clone()),
            );
        }
        let loop_vectors_after: HashSet<String> = vector_candidates
            .into_iter()
            .filter(|name| {
                let original = scope.loop_vector_bindings.contains(name);
                let then = then_delta
                    .changed
                    .get(name)
                    .map_or(original, |state| state.loop_vector);
                let else_path = if has_else {
                    else_delta
                        .changed
                        .get(name)
                        .map_or(original, |state| state.loop_vector)
                } else {
                    original
                };
                (!then_diverges && literal_cond != Some(false) && then)
                    || (!else_diverges && literal_cond != Some(true) && else_path)
            })
            .collect();
        let continuation = match (then_diverges, has_else, else_diverges) {
            (true, true, false) | (true, false, _) => Some(&else_delta),
            (false, true, true) => Some(&then_delta),
            _ => None,
        };
        let continuation_facts: Vec<ContinuationFact> = continuation
            .into_iter()
            .flat_map(|delta| {
                narrowed.iter().map(|name| {
                    let binding = delta.binding(scope, name, scope.get(name));
                    ContinuationFact {
                        name: name.clone(),
                        ty: binding.ty.cloned(),
                        default_parameter: binding.default_parameter,
                        guard_narrowed: binding.narrowed,
                        binding_origin: binding.binding_origin,
                        value_origin: binding.value_origin.cloned(),
                    }
                })
            })
            .collect();
        // A guard on a binding whose pre-`if` type is a union with a NULL
        // member partitions that union exactly: the guard's false path
        // holds the union-minus-NULL remainder, its true path the NULL
        // member. The merges above deliberately skip guard-narrowed
        // branch views — for open-world bindings the refinement is a
        // degrade (`NULL` -> opaque) and joining it would erase a NULL
        // member that still reaches the continuation.
        // For the representable remainder there is no such loss, so the
        // continuation installs it (issue #362): without this,
        // `where <- locate_input(input)` followed by any of the three
        // guard idioms below would keep the stale NULL member and RY001
        // would report through the guard.
        //
        // Three shapes, each gated on the EXACT refinement (the recorded
        // view equals `narrow_away_from_null` of the original, or is a
        // branch rebinding):
        //   * the guard arm exits through `return(...)` — only the false
        //     path continues (`if (is.null(where)) return(NULL)`), and
        //     the return-blind continuation view above intentionally
        //     leaves the stale union in place;
        //   * the mirror with the `else` arm returning;
        //   * both arms continue and one REBINDS the binding
        //     (`if (is.null(where)) where <- "input"`): the rebind
        //     describes the true path, the remainder the false path, so
        //     the continuation is their join without the stale parent.
        // Defaulted union parameters keep their omitted-shape semantics
        // and are excluded; unions without a NULL member have no
        // remainder to install.
        // Short-circuit: the extra full-view divergence walks only run
        // when the guard narrowed at least one binding that can yield a
        // refinement at all — a union with a NULL member or a pure-`NULL`
        // binding (the `narrow_away_from_null` member scan is that set's
        // cheap encoding), a binding an arm narrowed to an unknown
        // value, or one whose length bound an arm raised: exactly what
        // `union_guard_continuation_refinement` admits. Guard-free `if`s
        // and other guards keep their previous cost: for them it returns
        // `None` regardless of the divergence flags.
        let guard_may_refine = narrowed.iter().any(|name| {
            let original = scope.get(name);
            original.is_some_and(|original| narrow_away_from_null(original).is_some())
                || [&then_delta, &else_delta].into_iter().any(|delta| {
                    let view = delta.binding(scope, name, original);
                    let view = BranchGuardView::new(view.ty, view.narrowed, view.default_parameter);
                    view.is_unknown_narrowing()
                        || ((scope.is_default_parameter(name) || view.default_parameter)
                            && view.is_concrete_non_null_narrowing())
                        || original.is_some_and(|original| view.is_length_bound_narrowing(original))
                })
        });
        // A project `return` binding, outside the `if` or in the arm
        // itself, is an ordinary call that continues.
        let guard_may_refine =
            guard_may_refine && !ops_chooser::operator_rebound(self, "return", scope);
        let binds_return = |delta: &crate::scope_journal::BranchDelta| {
            ["return", "`return`"]
                .iter()
                .any(|name| delta.changed.contains_key(*name))
        };
        let then_return_diverges = guard_may_refine
            && !then_diverges
            && !binds_return(&then_delta)
            && self.arm_diverges(then);
        let else_return_diverges = guard_may_refine
            && !else_diverges
            && !binds_return(&else_delta)
            && else_.is_some_and(|arm| self.arm_diverges(arm));
        let union_guard_facts: Vec<(String, RType)> = if narrowed.is_empty() {
            Vec::new()
        } else {
            narrowed
                .iter()
                .filter_map(|name| {
                    let original = scope.get(name)?;
                    let original_default_parameter = scope.is_default_parameter(name);
                    let then_binding = then_delta.binding(scope, name, Some(original));
                    let else_binding = else_delta.binding(scope, name, Some(original));
                    let then_may_exit_unseen = !then_diverges
                        && !else_diverges
                        && then_null_entry.iter().any(|n| n == name)
                        && then_unseen_nulls.iter().any(|n| n == name);
                    let else_may_exit_unseen = !else_diverges
                        && !then_diverges
                        && else_null_entry.iter().any(|n| n == name)
                        && else_unseen_nulls.iter().any(|n| n == name);
                    union_guard_continuation_refinement(UnionGuardViews {
                        original,
                        then: BranchGuardView::new(
                            then_binding.ty,
                            then_binding.narrowed,
                            then_binding.default_parameter,
                        ),
                        else_: BranchGuardView::new(
                            else_binding.ty,
                            else_binding.narrowed,
                            else_binding.default_parameter,
                        ),
                        original_default_parameter,
                        then_return_diverges,
                        else_return_diverges,
                        then_may_exit_unseen,
                        else_may_exit_unseen,
                        then_reaches,
                        else_reaches,
                        has_else,
                    })
                    .map(|refined| (name.clone(), refined))
                })
                .collect()
        };
        scope.clear_ops_facts();
        scope.clear_known_strings();
        scope.clear_condition_aliases();
        scope.uncertainty |= then_delta.uncertainty.continuing(then_diverges)
            | else_delta.uncertainty.continuing(else_diverges);
        // Compute definite assignments only when both arms change a type,
        // matching the clone merge's lazy AST analysis.
        let mut definitely_rebound = None;
        // Canonical Ops facts were cleared above. The remaining raw-name
        // facts are independent, so each delta type can be consumed once.
        for from_then in [true, false] {
            let (primary, other) = if from_then {
                (&mut then_delta.changed, &mut else_delta.changed)
            } else {
                (&mut else_delta.changed, &mut then_delta.changed)
            };
            for (name, state) in primary.iter_mut() {
                if !from_then && other.contains_key(name) {
                    continue;
                }
                if scope.loop_frame.is_some() && !then_reaches && !has_else {
                    break;
                }
                let other_state = other.get_mut(name);
                let (mut then_state, mut else_state) = if from_then {
                    (Some(state), other_state)
                } else {
                    (other_state, Some(state))
                };
                let original = scope.get(name);
                let original_origin = scope.binding_origin(name);
                let original_value_origin = scope.value_origin(name).cloned();
                let base_view = || crate::scope_journal::BindingView {
                    ty: original,
                    narrowed: scope.narrowed_bindings.contains(name),
                    list_origin: scope.has_list_origin(name),
                    default_parameter: scope.is_default_parameter(name),
                    binding_origin: original_origin,
                    value_origin: original_value_origin.as_ref(),
                };
                let then_binding = then_state
                    .as_deref()
                    .map_or_else(base_view, |state| state.view());
                let else_binding = else_state
                    .as_deref()
                    .map_or_else(base_view, |state| state.view());
                if has_else && then_reaches != else_reaches {
                    let continuation = if then_reaches {
                        then_binding
                    } else {
                        else_binding
                    };
                    if narrowed.contains(name) && continuation.narrowed {
                        continue;
                    }
                    if let Some(ty) = continuation.ty {
                        let continuation_origin = continuation.binding_origin;
                        let continuation_value_origin = continuation.value_origin.cloned();
                        if original != Some(ty) {
                            let list_origin = continuation.list_origin;
                            let continuation_state = if then_reaches {
                                &mut then_state
                            } else {
                                &mut else_state
                            };
                            let ty = continuation_state
                                .as_mut()
                                .and_then(|state| state.ty.take())
                                .expect("changed continuation is owned by its delta");
                            scope.insert(name.clone(), ty);
                            if list_origin {
                                scope.mark_list_origin(name);
                            }
                            if continuation_origin != crate::use_facts::TypeOrigin::Inferred {
                                scope.set_binding_origin(name.clone(), continuation_origin);
                            }
                            if let Some(vo) = continuation_value_origin {
                                scope.set_value_origin(name.clone(), vo);
                            }
                        } else {
                            if continuation_origin != original_origin {
                                scope.set_binding_origin(name.clone(), continuation_origin);
                            }
                            if continuation_value_origin != original_value_origin {
                                match continuation_value_origin {
                                    Some(vo) => scope.set_value_origin(name.clone(), vo),
                                    None => scope.clear_value_origin(name),
                                }
                            }
                        }
                    }
                    continue;
                }
                let changed = |binding: &crate::scope_journal::BindingView<'_>| {
                    !(narrowed.contains(name) && binding.narrowed)
                        && binding.ty.is_some_and(|ty| original != Some(ty))
                };
                let arm_origin = |binding: &crate::scope_journal::BindingView<'_>| {
                    if narrowed.contains(name) && binding.narrowed {
                        original_origin
                    } else {
                        binding.binding_origin
                    }
                };
                let arm_value_origin = |binding: &crate::scope_journal::BindingView<'_>| {
                    if narrowed.contains(name) && binding.narrowed {
                        original_value_origin.clone()
                    } else {
                        binding.value_origin.cloned()
                    }
                };
                let then_changed = changed(&then_binding);
                let else_changed = has_else && changed(&else_binding);
                let then_origin = arm_origin(&then_binding);
                let else_origin = if has_else {
                    arm_origin(&else_binding)
                } else {
                    original_origin
                };
                let then_value_origin = arm_value_origin(&then_binding);
                let else_value_origin = if has_else {
                    arm_value_origin(&else_binding)
                } else {
                    original_value_origin.clone()
                };
                let merged_value_origin = join_feasible_value_origin(
                    then_side_reaches && !then_diverges,
                    else_side_reaches && !else_diverges,
                    then_value_origin.as_ref(),
                    else_value_origin.as_ref(),
                );
                let list_origin = (then_binding.ty.is_none() || then_binding.list_origin)
                    && (else_binding.ty.is_none() || else_binding.list_origin);
                let then_ty = then_changed.then(|| {
                    then_state
                        .as_mut()
                        .and_then(|state| state.ty.take())
                        .expect("changed type is owned by its delta")
                });
                let else_ty = else_changed.then(|| {
                    else_state
                        .as_mut()
                        .and_then(|state| state.ty.take())
                        .expect("changed type is owned by its delta")
                });
                let (merged, merged_origin) = match (then_ty, else_ty) {
                    (Some(a), Some(b)) => {
                        let definitely_rebound = definitely_rebound.get_or_insert_with(|| {
                            let mut names = then.definitely_assigned_names();
                            let other = else_
                                .map(IfArm::definitely_assigned_names)
                                .unwrap_or_default();
                            names.retain(|name| other.contains(name));
                            names
                        });
                        let joined = a.join(b);
                        let joined_origin = then_origin.join(else_origin);
                        match original {
                            Some(parent) if !definitely_rebound.contains(name.as_str()) => (
                                parent.clone().join(joined),
                                original_origin.join(joined_origin),
                            ),
                            _ => (joined, joined_origin),
                        }
                    }
                    (Some(a), None) | (None, Some(a)) => match original {
                        Some(parent) => (parent.clone().join(a), then_origin.join(else_origin)),
                        None if literal_cond.is_none()
                            && !then_diverges
                            && !else_diverges
                            && !then_return_diverges
                            && !else_return_diverges
                            && self.single_branch_falls_back_to_base_function(name, &a, scope) =>
                        {
                            let merged = a.join(RType::scalar(Mode::Function));
                            scope.insert(name.clone(), merged);
                            scope.branch_only_base_shadow.insert(name.clone());
                            continue;
                        }
                        None => (RType::unknown(), crate::use_facts::TypeOrigin::Inferred),
                    },
                    (None, None) => {
                        let joined_origin = then_origin.join(else_origin);
                        if joined_origin != original_origin {
                            scope.set_binding_origin(name.clone(), joined_origin);
                        }
                        if merged_value_origin != original_value_origin {
                            match merged_value_origin {
                                Some(vo) => scope.set_value_origin(name.clone(), vo),
                                None => scope.clear_value_origin(name),
                            }
                        }
                        continue;
                    }
                };

                scope.insert(name.clone(), merged);
                if list_origin {
                    scope.mark_list_origin(name);
                }
                if merged_origin != crate::use_facts::TypeOrigin::Inferred {
                    scope.set_binding_origin(name.clone(), merged_origin);
                }
                if let Some(vo) = merged_value_origin {
                    scope.set_value_origin(name.clone(), vo);
                }
            }
        }
        // Unknown is absorbing under join, so an arm the binding merge
        // takes that lost the mask's entry-time types loses them here.
        let (then_merges, else_merges) = merging_arms(
            scope.loop_frame.is_some(),
            has_else,
            then_reaches,
            else_reaches,
        );
        if then_merges && then_delta.data_mask_env_unknown
            || else_merges && else_delta.data_mask_env_unknown
        {
            scope.invalidate_data_mask_env();
        }
        for ContinuationFact {
            name,
            ty,
            default_parameter,
            guard_narrowed,
            binding_origin,
            value_origin,
        } in continuation_facts
        {
            if let Some(ty) = ty {
                if default_parameter {
                    // Keep the guard's non-NULL proof on the formal when
                    // the surviving arm narrowed it to a type NULL cannot
                    // satisfy (#970, #1002).
                    let guarded =
                        BranchGuardView::new(Some(&ty), guard_narrowed, default_parameter)
                            .excludes_null_narrowing();
                    scope.insert_parameter_default(name.clone(), ty.clone());
                    if guarded {
                        scope.insert_narrowed(name.clone(), ty);
                    }
                } else {
                    scope.insert(name.clone(), ty);
                }
                if binding_origin != crate::use_facts::TypeOrigin::Inferred {
                    scope.set_binding_origin(name.clone(), binding_origin);
                }
                if let Some(vo) = value_origin {
                    scope.set_value_origin(name, vo);
                }
            }
        }
        for (name, refined) in union_guard_facts {
            scope.insert_narrowed(name, refined);
        }
        let old_loop_vectors: Vec<_> = scope.loop_vector_bindings.iter().cloned().collect();
        for name in old_loop_vectors {
            if !loop_vectors_after.contains(&name) {
                scope.clear_loop_vector(&name);
            }
        }
        for name in loop_vectors_after {
            scope.mark_loop_vector(&name);
        }
        scope.apply_box_provenance(box_provenance);
        if has_else && then_delta.unreachable && else_delta.unreachable {
            scope.unreachable = true;
        }
        // Both deltas are dead after the merge. Retain one empty backing table
        // for the next completed branch; no binding facts survive in the cache.
        let mut cache = if then_delta.changed.capacity() >= else_delta.changed.capacity() {
            then_delta.changed
        } else {
            else_delta.changed
        };
        cache.clear();
        self.journal_delta_cache = cache;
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
        value
    }

    /// Whether assigning `name` to a non-function value `assigned` on only one
    /// branch of a non-literal `if` leaves the skipped branch resolving `name`
    /// in value position to a base function (e.g., `duckplyr`'s `rel_try()`
    /// falling back to `base::message`, #360).
    pub(super) fn single_branch_falls_back_to_base_function(
        &self,
        name: &str,
        assigned: &RType,
        scope: &Scope,
    ) -> bool {
        if assigned.mode.is_unknown()
            || type_may_be_function(assigned)
            || scope.data_mask.is_some()
            || scope.data_mask_unknown
            || scope.unseen_callee_argument
            || scope.is_parameter(name)
            || self.resolve_typeshed_value(name).is_some()
            || self.external_bindings.contains(name)
            || self.fn_table.functions.binds(name)
            || self.fn_table.known_vars.contains(name)
        {
            return false;
        }
        self.typeshed.functions.contains_key(name)
    }
}

fn type_may_be_function(ty: &RType) -> bool {
    if ty.mode == Mode::Function {
        return true;
    }
    ty.mode == Mode::Union
        && ty
            .members
            .as_deref()
            .is_some_and(|members| members.iter().any(type_may_be_function))
}

/// Join the tail values of an `if`/`else` pair, ignoring unreachable arms.
pub(super) fn join_branch_tail(
    then_unreachable: bool,
    else_unreachable: bool,
    then_value: Option<RType>,
    else_value: Option<RType>,
) -> Option<RType> {
    match (then_unreachable, else_unreachable) {
        (true, true) => None,
        (true, false) => else_value,
        (false, true) => then_value,
        (false, false) => match (then_value, else_value) {
            (Some(a), Some(b)) => Some(a.join(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        },
    }
}

/// Keep a value origin across a branch join only when every feasible
/// continuing path agrees on the exact same origin.
pub(super) fn join_feasible_value_origin(
    then_reaches: bool,
    else_reaches: bool,
    then_origin: Option<&crate::value_origin::ValueOrigin>,
    else_origin: Option<&crate::value_origin::ValueOrigin>,
) -> Option<crate::value_origin::ValueOrigin> {
    match (then_reaches, else_reaches) {
        (true, false) => then_origin.cloned(),
        (false, true) => else_origin.cloned(),
        (true, true) => match (then_origin, else_origin) {
            (Some(a), Some(b)) if a == b => Some(a.clone()),
            _ => None,
        },
        (false, false) => None,
    }
}

/// One guard-narrowed binding as the surviving arm leaves it for the
/// code after the `if`.
struct ContinuationFact {
    name: String,
    ty: Option<RType>,
    default_parameter: bool,
    guard_narrowed: bool,
    binding_origin: crate::use_facts::TypeOrigin,
    value_origin: Option<crate::value_origin::ValueOrigin>,
}

/// One arm's recorded view of a guard-narrowed binding: the type the arm
/// left on the binding (narrowed or rebound), whether that write was a
/// narrowing refinement, and whether the binding is a defaulted
/// parameter whose recorded type only describes the omitted-argument
/// call shape.
pub(crate) struct BranchGuardView<'a> {
    pub ty: Option<&'a RType>,
    pub narrowed: bool,
    pub default_parameter: bool,
}

impl<'a> BranchGuardView<'a> {
    pub(crate) fn new(ty: Option<&'a RType>, narrowed: bool, default_parameter: bool) -> Self {
        BranchGuardView {
            ty,
            narrowed,
            default_parameter,
        }
    }

    /// The guard proved the recorded type wrong on this arm's path.
    pub(crate) fn is_unknown_narrowing(&self) -> bool {
        self.narrowed && self.ty.is_some_and(|ty| *ty == RType::unknown())
    }

    /// The guard narrowed this binding to a type NULL cannot satisfy
    /// (`is.null(x)`, `is.character(x)`, `is.numeric(x)`, ...).
    pub(crate) fn excludes_null_narrowing(&self) -> bool {
        self.narrowed && self.ty.is_some_and(guard_excludes_null)
    }

    /// The guard narrowed this binding to a concrete non-NULL mode (or
    /// union of concrete non-NULL modes). Concrete-mode length bounds also
    /// satisfy this; only unknown-mode narrowings (including opaque length
    /// bounds) are excluded.
    pub(crate) fn is_concrete_non_null_narrowing(&self) -> bool {
        self.excludes_null_narrowing() && self.ty.is_some_and(|ty| !ty.mode.is_unknown())
    }

    /// The guard only raised `original`'s length lower bound on this
    /// arm's path (`length(x) > 1L`, issue #838).
    pub(crate) fn is_length_bound_narrowing(&self, original: &RType) -> bool {
        self.narrowed
            && self.ty.is_some_and(|ty| {
                let Length::AtLeast(min) = ty.length else {
                    return false;
                };
                let mut refined = original.clone();
                refine_length_at_least(&mut refined, min) && refined == *ty
            })
    }
}

/// The exact continuation refinement a null-guard proves for one
/// narrowed binding whose type carries a NULL member (issue #362);
/// `None` when no exact refinement is representable.
///
/// The guard partitions the value: the false path holds the non-null
/// remainder (`narrow_away_from_null`), the true path the NULL member.
/// The branch merges deliberately skip guard-narrowed views — for
/// open-world bindings the refinement degrades (`NULL` to opaque) and
/// joining it would erase a NULL member that still reaches the
/// continuation — so this runs after them and installs only what is exact:
///
/// * one arm exits through `return(...)` (invisible to the return-blind
///   continuation view): the surviving arm's view is the continuation;
/// * both arms continue and one REBOUND the binding: the rebind and the
///   other arm's remainder join without the stale parent
///   (`if (is.null(where)) where <- "input"`).
///
/// A union original (the find-or-NULL call-site shape) has an exact
/// remainder, so all three shapes apply; default parameters are
/// excluded there (omitted-shape semantics). A pure-`NULL` original
/// admits the return shapes, whose remainder is opaque (the omitted-call
/// `NULL` cannot pass `if (is.null(x)) return()`, issue #692), and the
/// replacement shape, where the remainder also degrades to opaque: the
/// null arm's rebind and the degraded remainder join to `unknown` for a
/// defaulted parameter (`if (is.null(detail))
/// detail <- c(1, 5, 10)[i]` over scales' `detail = NULL` — the caller
/// may have supplied any non-null value, so the honest continuation is
/// unknown, not the merge's stale `NULL | rebind` union whose NULL
/// member RY001 would report through the guard), while a local
/// provably-`NULL` binding has no other value to degrade to and the
/// rebind alone is the continuation. Every narrowed view must equal the
/// computed remainder — never an unrelated predicate's refinement.
///
/// Any other original refines only when one arm exits through
/// `return(...)` and the guard left the surviving arm an unknown value
/// (a mode test the recorded type always passes: `y <- "a"; if
/// (is.character(y)) return(x)`, issue #692). R reaches the continuation
/// only with a value the recorded type does not describe, so it holds the
/// same unknown value.
/// Shared by the journal walk and the test-only cloned-scope reference
/// so their outcomes cannot drift.
pub(crate) fn union_guard_continuation_refinement(views: UnionGuardViews<'_>) -> Option<RType> {
    let surviving = match (views.then_return_diverges, views.else_return_diverges) {
        (true, false) => Some(&views.else_),
        (false, true) => Some(&views.then),
        _ => None,
    };
    if surviving.is_some_and(BranchGuardView::is_unknown_narrowing) {
        return Some(RType::unknown());
    }
    let defaulted = views.original_default_parameter
        || views.then.default_parameter
        || views.else_.default_parameter;
    // A `return` guard on a defaulted parameter whose surviving arm
    // narrowed it to a concrete non-NULL mode (`if (!is.character(x))
    // return()`) keeps the guard's non-NULL proof in the continuation
    // (#1002).
    if defaulted
        && let Some(view) = surviving
        && view.is_concrete_non_null_narrowing()
    {
        return view.ty.cloned();
    }
    // A `return` guard on a length bound (`if (length(x) <= 1L)
    // return(NULL)`) leaves the surviving arm's bound exact.
    if !defaulted
        && let Some(view) = surviving
        && view.is_length_bound_narrowing(views.original)
    {
        return view.ty.cloned();
    }
    if let Some(complement) = narrow_away_from_null(views.original) {
        let exact = match views.original.mode {
            Mode::Union => {
                if defaulted {
                    None
                } else {
                    union_guard_refinement_shapes(&views, complement.clone())
                }
            }
            // A pure-NULL binding: a return guard leaves only the non-NULL
            // path, whose remainder is unknown (`if (is.null(x)) return()`),
            // exactly as a `stop()` guard does. Otherwise only the
            // replacement shape refines (see the doc comment above), in
            // either guard orientation.
            Mode::Null => {
                if views.then_return_diverges != views.else_return_diverges {
                    union_guard_refinement_shapes(&views, complement.clone())
                } else if views.then_return_diverges
                    || !views.then_reaches
                    || (!views.else_reaches && views.has_else)
                {
                    None
                } else if let Some(rebound) = rebind_view_type(views.original, &views.then)
                    && is_complement_view(&complement, &views.else_)
                {
                    // The caller-supplied path holds an unmodeled value.
                    Some(if defaulted { RType::unknown() } else { rebound })
                } else if let Some(rebound) = rebind_view_type(views.original, &views.else_)
                    && is_complement_view(&complement, &views.then)
                {
                    Some(if defaulted { RType::unknown() } else { rebound })
                } else {
                    None
                }
            }
            _ => None,
        };
        if exact.is_some() {
            return exact;
        }
        // Unseen-exit fallback (#971, #1000): gated per arm on whether
        // the arm ending in an unseen call actually carries the NULL
        // member the guard eliminated, preserving the surviving arm's
        // non-NULL remainder or rebind instead of clobbering to unknown.
        if !views.then_return_diverges
            && !views.else_return_diverges
            && let Some(surviving) = unseen_exit_surviving_view(&views)
        {
            if is_complement_view(&complement, surviving) {
                if !(views.original.mode == Mode::Union && defaulted) {
                    return Some(complement);
                }
            } else if let Some(rebound) = rebind_view_type(views.original, surviving) {
                if !(views.original.mode == Mode::Union && defaulted) {
                    return Some(rebound);
                }
            } else if defaulted && surviving.is_concrete_non_null_narrowing() {
                return surviving.ty.cloned();
            }
        }
        return None;
    }
    // Unspecialized defaulted parameter (`original` is `unknown`): a
    // NULL-arm unseen exit keeps the surviving arm's `unknown` narrowing
    // so `switch()` sees the non-NULL guard mark (#970, #1000).
    if !views.then_return_diverges
        && !views.else_return_diverges
        && unseen_exit_surviving_view(&views).is_some_and(BranchGuardView::is_unknown_narrowing)
    {
        return Some(RType::unknown());
    }
    None
}

/// The surviving arm's view when exactly one arm carries a `NULL` member
/// at guard entry and at its tail unseen call, and its sibling can actually
/// reach the continuation (#971, #1000).
fn unseen_exit_surviving_view<'a>(
    views: &'a UnionGuardViews<'a>,
) -> Option<&'a BranchGuardView<'a>> {
    let then_null_exits = views.then_may_exit_unseen && (!views.has_else || views.else_reaches);
    let else_null_exits = views.else_may_exit_unseen && views.then_reaches;
    match (then_null_exits, else_null_exits) {
        (true, false) => Some(&views.else_),
        (false, true) => Some(&views.then),
        _ => None,
    }
}

/// The union-original refinement shapes shared with the pure-NULL
/// replacement form's bookkeeping: see
/// [`union_guard_continuation_refinement`].
fn union_guard_refinement_shapes(views: &UnionGuardViews<'_>, complement: RType) -> Option<RType> {
    let UnionGuardViews {
        original,
        then,
        else_,
        original_default_parameter: _,
        then_return_diverges,
        else_return_diverges,
        then_may_exit_unseen: _,
        else_may_exit_unseen: _,
        then_reaches,
        else_reaches,
        has_else,
    } = views;
    let is_complement = |view: &BranchGuardView<'_>| is_complement_view(&complement, view);
    let rebind_type = |view: &BranchGuardView<'_>| rebind_view_type(original, view);
    if *then_return_diverges && !*else_return_diverges {
        // Only the false path continues.
        if is_complement(else_) {
            Some(complement)
        } else {
            rebind_type(else_)
        }
    } else if *else_return_diverges && !*then_return_diverges {
        // Only the true path continues.
        if is_complement(then) {
            Some(complement)
        } else {
            rebind_type(then)
        }
    } else if !*then_return_diverges
        && !*else_return_diverges
        && *then_reaches
        && (*else_reaches || !*has_else)
    {
        // Both paths continue: exact only when one arm rebound the
        // binding and the other holds the guard's remainder. Two pure
        // narrowings re-join to the original union, and two rebinds
        // follow the ordinary merge.
        if let Some(rebound) = rebind_type(then)
            && is_complement(else_)
        {
            Some(rebound.join(complement))
        } else if let Some(rebound) = rebind_type(else_)
            && is_complement(then)
        {
            Some(complement.join(rebound))
        } else {
            None
        }
    } else {
        None
    }
}

/// Whether a branch view is exactly the guard's non-null remainder (a
/// narrowing whose recorded type equals `complement`).
fn is_complement_view(complement: &RType, view: &BranchGuardView<'_>) -> bool {
    view.narrowed && view.ty == Some(complement)
}

/// The type a branch REBOUND the binding to: a non-narrowing write of a
/// type different from the pre-`if` original. A same-type rebind
/// (`x <- another_locate_call()`) is deliberately NOT a rebind here:
/// installing the parent union unchanged would add no fact, and claiming
/// the guard's union-minus-NULL remainder for the false path would be
/// wrong (the re-assigned value may itself carry the NULL member).
/// Pinned by `same_type_rebind_guard_keeps_the_stale_null_member`.
fn rebind_view_type(original: &RType, view: &BranchGuardView<'_>) -> Option<RType> {
    view.ty
        .filter(|ty| !view.narrowed && *ty != original)
        .cloned()
}

/// Inputs of [`union_guard_continuation_refinement`]: the pre-`if` type,
/// each arm's recorded view, and the arm reachability facts.
pub(crate) struct UnionGuardViews<'a> {
    pub original: &'a RType,
    pub then: BranchGuardView<'a>,
    pub else_: BranchGuardView<'a>,
    /// Whether the PRE-`if` parent binding is a defaulted parameter
    /// (captured before any branch merge replaces it).
    pub original_default_parameter: bool,
    /// The then arm exits only through `return(...)` (diverges under the
    /// full view, not the return-blind continuation view).
    pub then_return_diverges: bool,
    pub else_return_diverges: bool,
    /// The arm does not provably diverge, but ends in a call to an unseen
    /// function that may never return (#971, #1000).
    pub then_may_exit_unseen: bool,
    pub else_may_exit_unseen: bool,
    pub then_reaches: bool,
    pub else_reaches: bool,
    pub has_else: bool,
}

/// Which arms of an `if` contribute state to its continuation in the
/// binding merge: the sole continuing arm of an `if`/`else`, no arm for a
/// one-armed `if` whose then arm leaves the enclosing loop, else every arm.
pub(crate) fn merging_arms(
    in_loop: bool,
    has_else: bool,
    then_reaches: bool,
    else_reaches: bool,
) -> (bool, bool) {
    if has_else && then_reaches != else_reaches {
        (then_reaches, else_reaches)
    } else if in_loop && !then_reaches && !has_else {
        (false, false)
    } else {
        (true, true)
    }
}

/// Names assigned on every path that reaches the end of this block.
/// Loops, calls, and nested function bodies cannot establish this fact.
pub(super) fn definitely_assigned_names(body: &[Stmt]) -> HashSet<&str> {
    ry_core::stack::grow(|| definitely_assigned_names_inner(body))
}

fn definitely_assigned_names_inner(body: &[Stmt]) -> HashSet<&str> {
    let mut names = HashSet::new();
    for statement in body {
        match statement {
            Stmt::Assign {
                target: Expr::Ident { name, .. },
                ..
            } => {
                names.insert(name.as_str());
            }
            Stmt::If {
                then,
                else_: Some(other),
                ..
            } => {
                let then_names = definitely_assigned_names(then);
                let else_names = definitely_assigned_names(other);
                names.extend(
                    then_names
                        .into_iter()
                        .filter(|name| else_names.contains(name)),
                );
            }
            Stmt::Expr(Expr::Block { body, .. }) => names.extend(definitely_assigned_names(body)),
            Stmt::Return { .. } => break,
            _ => {}
        }
    }
    names
}

/// One arm of an `if`: the statements of a statement-form arm, or the
/// expression of an `if` used as a value.
#[derive(Clone, Copy)]
pub(super) enum IfArm<'a> {
    Statements(&'a [Stmt]),
    Expr(&'a Expr),
}

impl<'a> IfArm<'a> {
    fn definitely_assigned_names(self) -> HashSet<&'a str> {
        match self {
            IfArm::Statements(statements) => definitely_assigned_names(statements),
            IfArm::Expr(Expr::Block { body, .. }) => definitely_assigned_names(body),
            IfArm::Expr(_) => HashSet::new(),
        }
    }
}

/// How [`Checker::walk_journal_if`] walks the arms: as statements, which may
/// collect `return()` types, or for the value of an `if` used as one.
pub(super) enum IfWalk<'r> {
    Statement(Option<&'r mut Vec<RType>>),
    Value,
}
