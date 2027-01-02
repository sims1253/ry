use super::*;

pub(super) fn known_unclassed_vector(ty: &RType) -> bool {
    ty.length().proven_above_one() && ty.class().known() && ty.class().is_empty()
}

#[derive(Default)]
pub(crate) struct LoopExitFrame {
    breaks: Option<Box<Scope>>,
    nexts: Option<Box<Scope>>,
}

/// Accumulate alternative paths. Allocate a scope snapshot only for the first
/// transfer; later transfers join their binding types into that snapshot.
pub(crate) fn join_path(paths: &mut Option<Box<Scope>>, incoming: &Scope) {
    let Some(joined) = paths else {
        *paths = Some(Box::new(incoming.clone()));
        return;
    };
    for (name, ty) in joined.bindings.iter_mut() {
        *ty = incoming
            .get(name)
            .map_or_else(RType::unknown, |other| ty.clone().join(other.clone()));
    }
    for name in incoming.bindings.keys() {
        if !joined.bindings.contains_key(name) {
            joined.bindings.insert(name.clone(), RType::unknown());
        }
    }
    joined
        .list_origin_bindings
        .retain(|name| incoming.has_list_origin(name));
    joined
        .scalar_asserted_bindings
        .retain(|name| incoming.scalar_asserted_bindings.contains(name));
    joined
        .failed_namespaces
        .retain(|name| incoming.failed_namespaces.contains(name));
    joined
        .loop_vector_bindings
        .extend(incoming.loop_vector_bindings.iter().cloned());
    // A lexical function on either path may shadow a same-spelled flat
    // table entry. Its exact declaration target survives only when both
    // paths agree on the same definition span.
    joined
        .lexical_functions
        .extend(incoming.lexical_functions.iter().cloned());
    joined.quoted_lexical_keys |= incoming.quoted_lexical_keys;
    joined
        .lexical_definitions
        .retain(|name, definition| incoming.lexical_definition(name) == Some(*definition));
    joined
        .value_origins
        .retain(|name, origin| incoming.value_origin(name) == Some(origin));
    if !joined.binding_origins.is_empty() || !incoming.binding_origins.is_empty() {
        let origin_names: Vec<String> = joined
            .binding_origins
            .keys()
            .chain(incoming.binding_origins.keys())
            .cloned()
            .collect();
        for name in origin_names {
            let merged = joined
                .binding_origin(&name)
                .join(incoming.binding_origin(&name));
            if merged == crate::use_facts::TypeOrigin::Inferred {
                joined.binding_origins.remove(&name);
            } else {
                joined.binding_origins.insert(name, merged);
            }
        }
    }
    joined.uncertainty |= incoming.uncertainty;
    if incoming.data_mask_env_unknown() {
        joined.invalidate_data_mask_env();
    }
}

impl Checker {
    /// Facts capture only: `return()` leaves the innermost function body
    /// being recorded with this state. Discarding re-walks add nothing.
    /// A `return()` in a block that runs in another frame (`local()`, a
    /// callback, a data mask) leaves that evaluation, not the body.
    pub(crate) fn record_return_path(&mut self, scope: &Scope) {
        if self.discarding || scope.unreachable {
            return;
        }
        if let Some((frame, paths)) = self.scope_exit_paths.last_mut()
            && frame.same(scope)
        {
            join_path(paths, scope);
        }
    }

    fn unmasked_loop_transfer(&self, name: &str, scope: &Scope) -> bool {
        matches!(name, "break" | "next")
            && !scope.uncertainty.effects
            && !with_quoted(b'`', name, |escaped| {
                self.literal_bindings_may_be_shadowed_unassigned([name, escaped], scope)
            })
    }

    fn ends_loop_iteration(&self, statement: &Stmt, scope: &Scope) -> bool {
        ry_core::stack::grow(|| self.ends_loop_iteration_inner(statement, scope))
    }

    fn ends_loop_iteration_inner(&self, statement: &Stmt, scope: &Scope) -> bool {
        match statement {
            Stmt::Expr(Expr::Ident { name, .. }) => self.unmasked_loop_transfer(name, scope),
            Stmt::Expr(Expr::Block { body, .. }) => {
                body.iter().any(|s| self.ends_loop_iteration(s, scope))
            }
            Stmt::If {
                then,
                else_: Some(other),
                ..
            } => {
                then.iter().any(|s| self.ends_loop_iteration(s, scope))
                    && other.iter().any(|s| self.ends_loop_iteration(s, scope))
            }
            _ => false,
        }
    }

    pub(crate) fn reachable_loop_assignments(
        &self,
        body: &[Stmt],
        scope: &Scope,
    ) -> HashSet<String> {
        let Some(end) = body.iter().position(|s| self.ends_loop_iteration(s, scope)) else {
            return assigned_names_in_body(body);
        };
        let mut names = assigned_names_in_body(&body[..end]);
        match &body[end] {
            Stmt::Expr(Expr::Block { body, .. }) => {
                names.extend(self.reachable_loop_assignments(body, scope))
            }
            statement => names.extend(assigned_names_in_body(std::slice::from_ref(statement))),
        }
        names
    }

    pub(crate) fn begin_loop(&mut self, inner: &mut Scope) {
        inner.clear_known_strings();
        inner.clear_condition_aliases();
        inner.loop_frame = Some(self.loop_frames.len());
        self.loop_frames.push(LoopExitFrame::default());
    }

    pub(crate) fn record_loop_transfer(&mut self, name: &str, scope: &mut Scope) -> bool {
        if !self.unmasked_loop_transfer(name, scope) {
            return false;
        }
        let Some(index) = scope.loop_frame else {
            return false;
        };
        let frame = &mut self.loop_frames[index];
        join_path(
            if name == "break" {
                &mut frame.breaks
            } else {
                &mut frame.nexts
            },
            scope,
        );
        scope.unreachable = true;
        true
    }

    pub(crate) fn finish_loop(
        &mut self,
        scope: &mut Scope,
        inner: Scope,
        always_true: bool,
        entered: bool,
    ) {
        scope.clear_known_strings();
        scope.clear_condition_aliases();
        let frame = self.loop_frames.pop().expect("active loop frame");
        let has_transfer = frame.breaks.is_some() || frame.nexts.is_some();
        // A finite loop whose entry is not established may run zero times
        // (`for (i in seq_len(0))`, `while (FALSE)`), so its entry state
        // is an exit path even without a break or next.
        let joins_paths = has_transfer || !(always_true || entered);
        let body_unreachable = inner.unreachable;
        // An unmodelled path may mutate bindings or control syntax before
        // leaving the loop. A previously recorded safe break cannot erase it.
        scope.uncertainty |= inner.uncertainty;
        let mut exits = frame.breaks;
        if joins_paths && inner.uncertainty.effects {
            join_path(&mut exits, &inner);
        }
        if joins_paths {
            // A literal-TRUE loop can leave only through break. Finite loops
            // can also finish after the body or a next; their initial state
            // remains possible unless entry was established.
            if !always_true {
                // Unknown-effect paths were already included above.
                if !inner.unreachable && !inner.uncertainty.effects {
                    join_path(&mut exits, &inner);
                }
                if let Some(next) = &frame.nexts {
                    join_path(&mut exits, next);
                }
                if !entered {
                    // A name unbound before the loop has no value on the
                    // zero-iteration path, so reading it there errors
                    // first. As for an `if` arm that never binds it, that
                    // path agrees with the other exits' list origin.
                    let unbound_lists: Vec<String> = exits
                        .iter()
                        .flat_map(|exit| exit.list_origin_bindings.iter())
                        .filter(|name| scope.get(name).is_none())
                        .cloned()
                        .collect();
                    join_path(&mut exits, scope);
                    if let Some(exit) = exits.as_mut() {
                        exit.list_origin_bindings.extend(unbound_lists);
                    }
                }
            }
        }
        let exits = if joins_paths {
            exits.map(|exit| *exit)
        } else {
            Some(inner)
        };
        let reaches = exits.is_some() && !(always_true && !has_transfer && body_unreachable);
        if let Some(mut exit) = exits {
            // A failed-namespace fact survives the loop only if the
            // joined exit state still holds it (and, for a loop that may
            // not run at all, the entry state held it too).
            if entered {
                // Sound wholesale because the fact keys on a literal
                // package name: any iteration that could load it cleared
                // it from the joined exit state.
                scope.failed_namespaces = std::mem::take(&mut exit.failed_namespaces);
            } else {
                scope
                    .failed_namespaces
                    .retain(|name| exit.failed_namespaces.contains(name));
            }
            let scalar_before = scope.scalar_asserted_bindings.clone();
            let vector_before = scope.loop_vector_bindings.clone();
            let origins_before = scope.binding_origins.clone();
            let value_origins_before = scope.value_origins.clone();
            scope.uncertainty |= exit.uncertainty;
            if exit.data_mask_env_unknown() {
                scope.invalidate_data_mask_env();
            }
            let exit_origins = exit.binding_origins;
            let exit_value_origins = exit.value_origins;
            for (binding, ty) in exit.bindings {
                let list_origin = exit.list_origin_bindings.contains(&binding);
                let exit_origin = exit_origins
                    .get(&binding)
                    .copied()
                    .unwrap_or(crate::use_facts::TypeOrigin::Inferred);
                let origin = if entered {
                    exit_origin
                } else {
                    let entry_origin = origins_before
                        .get(&binding)
                        .copied()
                        .unwrap_or(crate::use_facts::TypeOrigin::Inferred);
                    entry_origin.join(exit_origin)
                };
                let scalar_asserted = scalar_before.contains(&binding)
                    && exit.scalar_asserted_bindings.contains(&binding);
                // A possibly empty loop keeps the entry value's vector path.
                let loop_vector = exit.loop_vector_bindings.contains(&binding)
                    || (!entered
                        && (vector_before.contains(&binding)
                            || scope.get(&binding).is_some_and(known_unclassed_vector)));
                let lexical = exit.lexical_functions.contains(&binding)
                    || (!entered && scope.is_lexical_function(&binding));
                let definition =
                    exit.lexical_definitions
                        .get(&binding)
                        .copied()
                        .filter(|definition| {
                            entered || scope.lexical_definition(&binding) == Some(*definition)
                        });
                let value_origin = exit_value_origins
                    .get(&binding)
                    .cloned()
                    .filter(|origin| entered || value_origins_before.get(&binding) == Some(origin));
                scope.insert(binding.clone(), ty);
                if origin != crate::use_facts::TypeOrigin::Inferred {
                    scope.set_binding_origin(binding.clone(), origin);
                }
                if let Some(vo) = value_origin {
                    scope.set_value_origin(binding.clone(), vo);
                }
                if list_origin {
                    scope.mark_list_origin(binding.clone());
                }
                if scalar_asserted {
                    scope.mark_scalar_asserted(&binding);
                }
                if loop_vector {
                    scope.mark_loop_vector(&binding);
                }
                if let Some(definition) = definition {
                    scope.mark_lexical_function(binding, definition);
                } else if lexical {
                    scope.mark_lexical_callable(binding);
                }
            }
        }
        if always_true && !reaches {
            scope.unreachable = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escaped_slot_scope() -> Scope {
        let mut scope = Scope::default();
        scope.insert(r"`@\x3c-`", RType::unknown());
        // Sticky evidence remains after removal, independently of a source AST.
        scope.bindings.clear();
        assert!(scope.uncertainty.escaped_slot_names);
        scope
    }

    #[test]
    fn escaped_slot_flag_survives_loop_path_joins_without_bindings() {
        let mut paths = None;
        join_path(&mut paths, &Scope::default());
        join_path(&mut paths, &escaped_slot_scope());
        join_path(&mut paths, &Scope::default());
        let joined = paths.unwrap();
        assert!(joined.uncertainty.escaped_slot_names);
        assert!(joined.bindings.is_empty());
    }

    #[test]
    fn escaped_slot_flag_survives_loop_body_break_and_next_exits() {
        for (body_flag, break_flag, next_flag) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let mut checker = Checker::new("slot-loop-state.R");
            let mut scope = Scope::default();
            let inner = if body_flag {
                escaped_slot_scope()
            } else {
                Scope::default()
            };
            checker.loop_frames.push(LoopExitFrame {
                // In the body case, a separate unmarked break is the selected
                // exit. The inner flag must survive even when its state is not.
                breaks: (body_flag || break_flag).then(|| {
                    Box::new(if break_flag {
                        escaped_slot_scope()
                    } else {
                        Scope::default()
                    })
                }),
                nexts: next_flag.then(|| Box::new(escaped_slot_scope())),
            });
            checker.finish_loop(&mut scope, inner, body_flag || break_flag, true);
            assert!(scope.uncertainty.escaped_slot_names);
            assert!(scope.bindings.is_empty());
            assert!(!checker.fn_table.has_escaped_slot_names);
            assert!(checker.has_explicit_operator_mask("@<-", "`@<-`", &scope));
        }
    }
}
