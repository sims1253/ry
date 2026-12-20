use super::*;

/// Resolve method identities once; only their parameter metadata changes
/// during refinement. Include every dot prefix because generic names may
/// themselves contain dots.
pub(crate) fn s3_evaluation_methods(table: &FnTable) -> HashMap<String, Vec<String>> {
    let mut by_generic: HashMap<&str, HashSet<usize>> = HashMap::new();
    for (name, function) in table.functions.live() {
        let name = semantic_argument_name(name);
        for (dot, _) in name.match_indices('.') {
            if dot + 1 < name.len() {
                by_generic
                    .entry(&name[..dot])
                    .or_default()
                    .insert(function.return_slot);
            }
        }
    }
    for ((generic, _), slot) in &table.s3_methods {
        by_generic.entry(generic).or_default().insert(*slot);
    }
    let by_slot: HashMap<_, _> = table
        .functions
        .live()
        .map(|(name, function)| (function.return_slot, name))
        .collect();
    table
        .functions
        .live()
        .filter_map(|(name, function)| {
            let dispatch = usemethod_generic_name(&function.body)?;
            if semantic_argument_name(name) != dispatch {
                return None;
            }
            let methods = by_generic
                .get(dispatch.as_str())
                .into_iter()
                .flatten()
                .filter_map(|slot| by_slot.get(slot).map(|name| (*name).clone()))
                .collect();
            Some((name.clone(), methods))
        })
        .collect()
}

/// Strongly connected components of a dependency graph, each listed after
/// every component it depends on. Iterative Tarjan: call chains in large
/// packages are deeper than a recursive walk should go.
fn components_after_dependencies(dependencies: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let unvisited = usize::MAX;
    let mut order = vec![unvisited; dependencies.len()];
    let mut low = vec![0; dependencies.len()];
    let mut on_stack = vec![false; dependencies.len()];
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let mut next = 0;
    for root in 0..dependencies.len() {
        if order[root] != unvisited {
            continue;
        }
        let mut frames = vec![(root, 0)];
        order[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(frame) = frames.last_mut() {
            let node = frame.0;
            if let Some(&target) = dependencies[node].get(frame.1) {
                frame.1 += 1;
                if order[target] == unvisited {
                    order[target] = next;
                    low[target] = next;
                    next += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    frames.push((target, 0));
                } else if on_stack[target] {
                    low[node] = low[node].min(order[target]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == order[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                component.sort_unstable();
                components.push(component);
            }
        }
    }
    components
}

/// Raise `parameter`'s NSE flags to the inherited ones. Returns whether any
/// flag changed.
fn inherit_nse_flags(
    parameter: &mut UserParam,
    quoting: bool,
    defused: bool,
    injection: Option<InjectionMode>,
) -> bool {
    let mut changed = false;
    if quoting && !parameter.quoting {
        parameter.quoting = true;
        changed = true;
    }
    if defused && !parameter.defused {
        parameter.defused = true;
        changed = true;
    }
    if injection > parameter.injection {
        parameter.injection = injection;
        changed = true;
    }
    changed
}

/// Snapshot inputs enabling sound Pass-2 transitive fixpoint pruning (#1025).
/// Only `seeds` (and their recursive SCC partners) start uncomputed; callers
/// stay seeded at `prev_returns` until a callee's refined return type or
/// converged [`CallerVisibleSignature`] actually differs from the snapshot.
pub(crate) struct PruneConfig<'a> {
    pub(crate) seeds: &'a HashSet<String>,
    pub(crate) prev_returns: &'a HashMap<String, RType>,
    pub(crate) prev_signatures: &'a HashMap<String, CallerVisibleSignature>,
    pub(crate) prev_dependencies: &'a HashMap<String, HashSet<String>>,
}

fn find_cycle_members(
    start: usize,
    target: usize,
    deps: &[Vec<usize>],
    active: &[bool],
) -> Option<Vec<usize>> {
    // Fast-path direct mutual recursion without allocating DFS state.
    if deps[start].binary_search(&target).is_ok() {
        return Some(vec![target, start]);
    }
    let mut visited = HashSet::from([start]);
    let mut parent: HashMap<usize, usize> = HashMap::new();
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if node == target {
            let mut cycle = vec![target];
            let mut cur = target;
            while cur != start {
                cur = parent[&cur];
                cycle.push(cur);
            }
            return Some(cycle);
        }
        for &next in &deps[node] {
            if active[next] && visited.insert(next) {
                parent.insert(next, node);
                stack.push(next);
            }
        }
    }
    None
}

impl Checker {
    // Pass 2: refine all function return types until convergence. S3
    // methods sit in `functions` under their full name, with
    // `s3_methods` pointing at the same return slot, so refinement covers
    // their bodies too.
    pub(crate) fn run_fixpoint(&mut self) {
        self.run_fixpoint_scoped(None);
    }

    /// Run the fixpoint, refining only functions in `scope` when given.
    /// Functions outside the scope keep their seeded return type, so the
    /// set must include every function whose definition or callees
    /// changed.
    pub(crate) fn run_fixpoint_scoped(&mut self, scope: Option<&HashSet<String>>) {
        self.run_fixpoint_with_pruning(scope, None);
    }

    /// Run the fixpoint with optional transitive caller pruning. Returns
    /// complete [`CallerVisibleSignature`]s computed during end-of-pass
    /// pruning checks when `prune` is `Some`, or an empty map when `prune`
    /// is `None`.
    ///
    /// When `prune` is `None`, every function in `scope` (or all functions
    /// when `scope` is `None`) starts at bottom (not computed): a call to
    /// such a function makes its path unreachable, so recursion keeps its base
    /// case. When `prune` is `Some`, only `seeds` and their recursive SCC
    /// partners start at bottom; other in-scope callers keep their seeded
    /// return types until a callee changes or a new cycle closes through them.
    /// The first pass visits pending functions in name order to observe their
    /// reads; later passes visit strongly connected components of that read
    /// graph callee-first, so acyclic chains settle in one pass and only
    /// recursive components iterate.
    pub(crate) fn run_fixpoint_with_pruning(
        &mut self,
        scope: Option<&HashSet<String>>,
        prune: Option<PruneConfig<'_>>,
    ) -> HashMap<String, CallerVisibleSignature> {
        if scope.is_some_and(|s| s.is_empty()) {
            return HashMap::new();
        }
        if self.fn_table.functions.s4().defines_method(|_| true) {
            let typeshed = &self.typeshed;
            Arc::make_mut(&mut self.fn_table)
                .functions
                .seed_s4_parameters(|name| {
                    typeshed
                        .functions
                        .get(name)
                        .map(|sig| sig.params.as_slice())
                });
        }
        let prev_discarding = self.discarding;
        self.discarding = true;
        let mut names: Vec<_> = self.fn_table.functions.names().cloned().collect();
        names.sort_unstable();
        let name_to_index: HashMap<&str, usize> = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.as_str(), index))
            .collect();
        let slots: Vec<_> = names
            .iter()
            .map(|name| self.fn_table.functions[name].return_slot)
            .collect();
        let active: Vec<_> = names
            .iter()
            .map(|name| scope.is_none_or(|scope| scope.contains(name)))
            .collect();
        let mut owners = vec![Vec::new(); self.return_slots.0.len()];
        for (index, slot) in slots.iter().enumerate() {
            owners[*slot].push(index);
        }
        let methods = s3_evaluation_methods(&self.fn_table);

        let mut prev_deps: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
        let mut prev_callers_by_idx: Vec<HashSet<usize>> = vec![HashSet::new(); names.len()];
        let mut prev_scc_of = vec![0usize; names.len()];
        let mut prev_scc_members: Vec<Vec<usize>> = Vec::new();
        let mut pruned = vec![false; names.len()];
        let mut visited = vec![false; names.len()];
        let mut sig_dirty = vec![false; names.len()];
        let mut last_checked_sigs: Vec<Option<CallerVisibleSignature>> = vec![None; names.len()];
        let mut computed_signatures: HashMap<String, CallerVisibleSignature> = HashMap::new();

        let mut pending: std::collections::BTreeSet<_> = if let Some(ref cfg) = prune {
            for (caller, deps) in cfg.prev_dependencies {
                if let Some(&caller_idx) = name_to_index.get(caller.as_str()) {
                    for dep in deps {
                        if let Some(&dep_idx) = name_to_index.get(dep.as_str()) {
                            prev_deps[caller_idx].push(dep_idx);
                            prev_callers_by_idx[dep_idx].insert(caller_idx);
                        }
                    }
                }
            }
            for call in &self.fn_table.forwarded_calls {
                if self
                    .fn_table
                    .functions
                    .select(Callee::parse(&call.stub_callee))
                    .is_some()
                    && let (Some(&caller_idx), Some(&callee_idx)) = (
                        name_to_index.get(call.caller.as_str()),
                        name_to_index.get(call.callee.as_str()),
                    )
                {
                    prev_deps[caller_idx].push(callee_idx);
                    prev_callers_by_idx[callee_idx].insert(caller_idx);
                }
            }
            for (generic, generic_methods) in &methods {
                if let Some(&generic_idx) = name_to_index.get(generic.as_str()) {
                    for method in generic_methods {
                        if let Some(&method_idx) = name_to_index.get(method.as_str()) {
                            prev_deps[generic_idx].push(method_idx);
                            prev_callers_by_idx[method_idx].insert(generic_idx);
                        }
                    }
                }
            }
            for deps in &mut prev_deps {
                deps.sort_unstable();
                deps.dedup();
            }
            prev_scc_members = components_after_dependencies(&prev_deps);
            for (scc_id, members) in prev_scc_members.iter().enumerate() {
                for &member in members {
                    prev_scc_of[member] = scc_id;
                }
            }
            let mut initial = std::collections::BTreeSet::new();
            for index in 0..names.len() {
                if active[index] && cfg.seeds.contains(&names[index]) {
                    let scc = prev_scc_of[index];
                    for &member in &prev_scc_members[scc] {
                        if active[member] {
                            initial.insert(member);
                        }
                    }
                }
            }
            for index in 0..names.len() {
                pruned[index] = active[index] && !initial.contains(&index);
            }
            initial
        } else {
            (0..names.len()).filter(|&index| active[index]).collect()
        };

        self.uncomputed_returns = pending.iter().map(|&index| slots[index]).collect();
        let mut callers: Vec<HashSet<usize>> = vec![HashSet::new(); self.return_slots.0.len()];
        let mut reads = Vec::new();
        let mut evaluation_pending = true;
        let mut passes = 0;

        let wake_target = |target: usize,
                           active: &[bool],
                           pruned: &mut [bool],
                           prev_scc_of: &[usize],
                           prev_scc_members: &[Vec<usize>],
                           slots: &[usize],
                           uncomputed: &mut FxSet<usize>,
                           pending: &mut std::collections::BTreeSet<usize>,
                           current_component: Option<(usize, &[usize])>,
                           queue: Option<&mut std::collections::BTreeSet<usize>>|
         -> usize {
            if !active[target] {
                return 0;
            }
            let mut unpruned_into_queue = 0;
            let mut queue = queue;
            if pruned[target] {
                let scc = prev_scc_of[target];
                for &member in &prev_scc_members[scc] {
                    if active[member] && pruned[member] {
                        pruned[member] = false;
                        uncomputed.insert(slots[member]);
                        if let Some((id, component_of)) = current_component
                            && component_of[member] == id
                            && let Some(ref mut q) = queue
                        {
                            if q.insert(member) {
                                unpruned_into_queue += 1;
                            }
                        } else {
                            pending.insert(member);
                        }
                    }
                }
            } else if let Some((id, component_of)) = current_component
                && component_of[target] == id
                && let Some(ref mut q) = queue
            {
                q.insert(target);
            } else {
                pending.insert(target);
            }
            unpruned_into_queue
        };

        while passes < MAX_FIXPOINT_DEPTH && (!pending.is_empty() || evaluation_pending) {
            passes += 1;
            let attached_before = (
                self.loaded.len(),
                self.bare_loaded.len(),
                self.loaded_selections.clone(),
                self.bare_selections.clone(),
            );
            let components: Vec<Vec<usize>> = if passes == 1 {
                pending.iter().map(|&index| vec![index]).collect()
            } else {
                let mut dependencies = vec![Vec::new(); names.len()];
                for (slot, readers) in callers.iter().enumerate() {
                    for &reader in readers {
                        dependencies[reader].extend(&owners[slot]);
                    }
                }
                components_after_dependencies(&dependencies)
            };
            let mut component_of = vec![usize::MAX; names.len()];
            for (id, component) in components.iter().enumerate() {
                for &index in component {
                    component_of[index] = id;
                }
            }
            for (id, component) in components.iter().enumerate() {
                let mut queue: std::collections::BTreeSet<_> = component
                    .iter()
                    .copied()
                    .filter(|index| pending.remove(index))
                    .collect();
                let mut budget = MAX_FIXPOINT_DEPTH * component.len();
                loop {
                    let mut changed = Vec::new();
                    let mut woke_cycle = false;
                    // Termination bound for a recursive component.
                    let widen = budget == 0 && !queue.is_empty();
                    if widen {
                        queue.clear();
                        for &member in component {
                            if self.store_return(slots[member], RType::unknown()) {
                                changed.push((member, slots[member]));
                            }
                        }
                    } else if let Some(index) = queue.pop_first() {
                        budget -= 1;
                        visited[index] = true;
                        sig_dirty[index] = true;
                        computed_signatures.remove(&names[index]);
                        *self.refinement_reads.get_mut() = Some(std::mem::take(&mut reads));
                        let result = self.refine_fn_return(&names[index]);
                        reads = self.refinement_reads.get_mut().take().unwrap();
                        if prune.is_some() {
                            for &dependency in &reads {
                                for &dep_idx in &owners[dependency] {
                                    // Record newly observed edges before cycle
                                    // detection so cycles formed through edited
                                    // or freshly added functions are caught.
                                    let inserted = match prev_deps[index].binary_search(&dep_idx) {
                                        Ok(_) => false,
                                        Err(pos) => {
                                            prev_deps[index].insert(pos, dep_idx);
                                            true
                                        }
                                    };
                                    prev_callers_by_idx[dep_idx].insert(index);
                                    if (pruned[dep_idx] || inserted)
                                        && let Some(cycle) =
                                            find_cycle_members(dep_idx, index, &prev_deps, &active)
                                    {
                                        // Newly formed cycle with a pruned or
                                        // newly connected member: wipe every
                                        // active cycle member back to bottom
                                        // so stale values cannot self-justify.
                                        woke_cycle = true;
                                        for member in cycle {
                                            if active[member] {
                                                pruned[member] = false;
                                                self.uncomputed_returns.insert(slots[member]);
                                                pending.insert(member);
                                            }
                                        }
                                        self.uncomputed_returns.insert(slots[index]);
                                        pending.insert(index);
                                    }
                                }
                            }
                        }
                        let read_bottom = reads
                            .iter()
                            .any(|slot| self.uncomputed_returns.contains(slot));
                        for dependency in reads.drain(..) {
                            callers[dependency].insert(index);
                        }
                        if woke_cycle {
                            continue;
                        }
                        // Without a returning path through computed callees,
                        // the return stays bottom.
                        if let Some(result) = result.or_else(|| (!read_bottom).then(RType::unknown))
                            && self.store_return(slots[index], result)
                        {
                            changed.push((index, slots[index]));
                        }
                    } else {
                        // Members still at bottom only reach each other.
                        // Before the read graph is known, revisit them in the
                        // next pass; afterwards no path returns a known value.
                        let stuck: Vec<usize> = component
                            .iter()
                            .copied()
                            .filter(|&member| self.uncomputed_returns.contains(&slots[member]))
                            .collect();
                        if passes == 1 {
                            pending.extend(stuck);
                            break;
                        }
                        if stuck.is_empty() {
                            break;
                        }
                        for member in stuck {
                            self.store_return(slots[member], RType::unknown());
                            changed.push((member, slots[member]));
                        }
                    }
                    for (source_idx, slot) in changed {
                        let return_matches_baseline = prune.as_ref().is_some_and(|cfg| {
                            !self.uncomputed_returns.contains(&slot)
                                && cfg
                                    .prev_returns
                                    .get(&names[source_idx])
                                    .is_some_and(|base| self.return_slots.0.get(slot) == Some(base))
                        });
                        if prune.is_some() {
                            // Always wake this run's readers (e.g. an edited
                            // seed caller visited earlier in the same pass
                            // while this callee was still bottom). Only skip
                            // prior-run callers when the return matches baseline.
                            let mut targets: HashSet<usize> =
                                callers[slot].iter().copied().collect();
                            if !return_matches_baseline {
                                targets.extend(prev_callers_by_idx[source_idx].iter().copied());
                            }
                            for caller in targets {
                                let added = wake_target(
                                    caller,
                                    &active,
                                    &mut pruned,
                                    &prev_scc_of,
                                    &prev_scc_members,
                                    &slots,
                                    &mut self.uncomputed_returns,
                                    &mut pending,
                                    (!widen).then_some((id, &component_of)),
                                    (!widen).then_some(&mut queue),
                                );
                                // Credit budget for newly unpruned members so
                                // wake volume does not trigger premature widening.
                                budget += added * MAX_FIXPOINT_DEPTH;
                            }
                        } else {
                            for &caller in &callers[slot] {
                                if component_of[caller] != id {
                                    pending.insert(caller);
                                } else if !widen {
                                    queue.insert(caller);
                                }
                            }
                        }
                    }
                    if widen {
                        break;
                    }
                }
            }
            let attachments_changed = attached_before.0 != self.loaded.len()
                || attached_before.1 != self.bare_loaded.len()
                || attached_before.2 != self.loaded_selections
                || attached_before.3 != self.bare_selections;
            let metadata_changed = if evaluation_pending || attachments_changed {
                let mut changed = self.propagate_s3_generic_evaluation(&methods);
                changed.extend(self.propagate_forwarded_evaluation());
                changed
            } else {
                HashSet::new()
            };
            // Returns do not affect argument evaluation metadata. Once the
            // latter converges, only an attachment can invalidate it.
            evaluation_pending = !metadata_changed.is_empty();
            // A parameter's evaluation mode can affect its own body as well
            // as callers, even when its return slot has not changed yet.
            for slot in metadata_changed {
                if prune.is_some() {
                    for &index in &owners[slot] {
                        if active[index] && !pruned[index] {
                            pending.insert(index);
                        }
                    }
                    for &caller in &callers[slot] {
                        if active[caller] && !pruned[caller] {
                            pending.insert(caller);
                        }
                    }
                } else {
                    pending.extend(owners[slot].iter().filter(|&&index| active[index]));
                    pending.extend(callers[slot].iter().copied());
                }
            }
            // Inference can discover library()/require() through an alias.
            // Attaching a package changes bare-name resolution for every body.
            if attachments_changed {
                for index in 0..names.len() {
                    if active[index] {
                        pruned[index] = false;
                        pending.insert(index);
                    }
                }
            }
            // Once returns and metadata have settled under pruning, check
            // every visited function's complete CallerVisibleSignature against
            // its snapshot. This catches non-return changes (divergence, force
            // propagation, outward writes, masked return, converged NSE flags)
            // without falsely waking callers mid-propagation.
            if let Some(ref cfg) = prune
                && pending.is_empty()
                && !evaluation_pending
            {
                let to_check: Vec<usize> =
                    (0..names.len()).filter(|&index| sig_dirty[index]).collect();
                for index in to_check {
                    sig_dirty[index] = false;
                    let function = self.fn_table.functions[&names[index]].clone();
                    let sig = self.caller_visible_signature(&function);
                    let baseline = last_checked_sigs[index]
                        .as_ref()
                        .or_else(|| cfg.prev_signatures.get(&names[index]));
                    let sig_changed = baseline != Some(&sig);
                    last_checked_sigs[index] = Some(sig.clone());
                    computed_signatures.insert(names[index].clone(), sig);
                    if sig_changed {
                        let mut targets: HashSet<usize> =
                            callers[slots[index]].iter().copied().collect();
                        targets.extend(prev_callers_by_idx[index].iter().copied());
                        for caller in targets {
                            if active[caller] {
                                wake_target(
                                    caller,
                                    &active,
                                    &mut pruned,
                                    &prev_scc_of,
                                    &prev_scc_members,
                                    &slots,
                                    &mut self.uncomputed_returns,
                                    &mut pending,
                                    None,
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }
        tracing::debug!(
            passes,
            scoped = scope.is_some(),
            pruned = prune.is_some(),
            converged = pending.is_empty() && !evaluation_pending,
            "fixpoint finished"
        );
        // Bottom slots are stored as unknown; only the marker is dropped.
        self.uncomputed_returns.clear();
        if let Some(dependencies) = &mut self.refinement_dependencies {
            // Slots are local to the rebuilt table. Persist owning names, and
            // retain reads from every round rather than only the final pass.
            // Under pruning, keep previous entries for functions that were
            // never visited.
            for (index, name) in names.iter().enumerate() {
                if active[index] && (prune.is_none() || visited[index]) {
                    dependencies.insert(name.clone(), HashSet::new());
                }
            }
            for (slot, readers) in callers.iter().enumerate() {
                for &reader in readers {
                    if let Some(reads) = dependencies.get_mut(&names[reader]) {
                        reads.extend(owners[slot].iter().map(|index| names[*index].clone()));
                    }
                }
            }
        }
        self.discarding = prev_discarding;
        computed_signatures
    }

    /// Store a computed return. Leaving bottom counts as a change even when
    /// the stored placeholder already equals the result.
    fn store_return(&mut self, slot: usize, result: RType) -> bool {
        let was_bottom = self.uncomputed_returns.remove(&slot);
        if self.return_slots.0.get(slot) == Some(&result) {
            return was_bottom;
        }
        Arc::make_mut(&mut self.return_slots).set(slot, result);
        true
    }

    pub(crate) fn record_signature_read(&self, slot: usize) {
        if let Some(reads) = self.refinement_reads.borrow_mut().as_mut() {
            reads.push(slot);
        }
    }

    pub(crate) fn read_return_slot(&self, slot: usize) -> RType {
        self.record_signature_read(slot);
        self.return_slots.get(slot)
    }

    /// A generic must allow the quoting, defusing, and injection behavior of
    /// its known methods. Union their parameter metadata because any selected
    /// method may capture the supplied arguments: `UseMethod()` passes the
    /// generic's promises on unevaluated, so `{{ col }}` in a method defuses
    /// the generic's actual.
    fn propagate_s3_generic_evaluation(
        &mut self,
        methods: &HashMap<String, Vec<String>>,
    ) -> HashSet<usize> {
        let mut inherited = Vec::new();
        for (name, method_names) in methods {
            let generic = &self.fn_table.functions[name];
            // A statement before `UseMethod()` that may read a formal,
            // directly or through a default, can force the caller's argument
            // before a method defuses it (#774).
            let preamble = generic
                .body
                .split_last()
                .map(|(_, preamble)| preamble)
                .unwrap_or_default();
            let read = collect::formals_read_by(preamble, &generic.source_params);
            let dots = generic
                .params
                .iter()
                .position(|parameter| parameter.name == "...");
            for method_name in method_names {
                let method = &self.fn_table.functions[method_name];
                for parameter in &method.params {
                    if !parameter.quoting && !parameter.defused && parameter.injection.is_none() {
                        continue;
                    }
                    let target = match generic
                        .params
                        .iter()
                        .position(|generic_parameter| generic_parameter.name == parameter.name)
                    {
                        // A method formal with the same name is matched by
                        // that generic formal, regardless of its position.
                        Some(position) => Some(position),
                        // A named method formal absent from the generic is
                        // supplied through the generic's dots, as in
                        // `generic(x, ...)` / `generic.class(x, column, ...)`.
                        None => dots,
                    };
                    if let Some(target) = target
                        && !read.contains(&generic.params[target].name.as_str())
                    {
                        inherited.push((
                            name.clone(),
                            target,
                            parameter.quoting,
                            parameter.defused,
                            parameter.injection,
                        ));
                    }
                }
            }
        }

        let table = Arc::make_mut(&mut self.fn_table);
        let mut changed = HashSet::new();
        for (generic, position, quoting, defused, injection) in inherited {
            let slot = table.functions[&generic].return_slot;
            if let Some(parameter) = table
                .functions
                .live_mut(&generic)
                .and_then(|function| function.params.get_mut(position))
                && inherit_nse_flags(parameter, quoting, defused, injection)
            {
                changed.insert(slot);
            }
        }
        changed
    }

    /// Propagate user-NSE metadata across direct formal forwarding.
    ///
    /// `ForwardedCall` holds only identifier arguments. `callee(p + 1)` and
    /// `callee(f(p))` evaluate `p` before the callee can capture it.
    fn propagate_forwarded_evaluation(&mut self) -> HashSet<usize> {
        let mut inherited = Vec::new();
        // Per caller formal: each forwarding call to a project function, and
        // whether the formal it reaches is only tested with `missing()`.
        let mut probes: HashMap<(String, String), Vec<(usize, bool)>> = HashMap::new();

        for call in &self.fn_table.forwarded_calls {
            let Some(caller) = self.fn_table.functions.live_named(&call.caller) else {
                continue;
            };

            // Forwarding and direct calls use the same package provenance
            // when selecting a collected definition.
            let user_callee = self.fn_table.functions.select_in(
                Callee::parse(&call.stub_callee),
                caller.source_package.as_deref(),
            );
            let stub_callee = self.resolve_typeshed_sig(&call.stub_callee);
            if user_callee.is_none() && stub_callee.is_none() {
                for (_, source) in &call.arguments {
                    if let Some(source) = source
                        && caller.params.iter().any(|param| param.name == *source)
                    {
                        inherited.push((
                            call.caller.clone(),
                            source.clone(),
                            false,
                            false,
                            Some(InjectionMode::Full),
                        ));
                    }
                }
                continue;
            }

            let names: Vec<&str> = if let Some(callee) = user_callee {
                callee
                    .params
                    .iter()
                    .map(|param| param.name.as_str())
                    .collect()
            } else {
                stub_callee
                    .as_ref()
                    .unwrap()
                    .params
                    .iter()
                    .map(|param| param.name.as_str())
                    .collect()
            };
            let bindings = infer::match_source_names(
                &names,
                call.arguments.iter().map(|(name, _)| name.as_deref()),
            );
            for (index, (_, source)) in call.arguments.iter().enumerate() {
                let Some(source) = source else {
                    continue;
                };
                let target = if source == "..." {
                    bindings.dots
                } else {
                    bindings.param_for_arg[index].or(bindings.dots)
                };
                let Some(target) = target else {
                    continue;
                };
                if let Some(callee) = user_callee
                    && source != "..."
                {
                    probes
                        .entry((call.caller.clone(), source.clone()))
                        .or_default()
                        .push((call.call_start, callee.params[target].missing_only));
                }
                // Capturing a promise does not imply quoting every caller expression:
                // mixed-use wrappers still need diagnostics inside their arguments.
                let inherits_quoting = if let Some(callee) = user_callee {
                    callee.params[target].quoting
                } else {
                    stub_callee.as_ref().is_some_and(|sig| {
                        matches!(
                            sig.eval.get(names[target]),
                            Some(EvalMode::QuotedExpression | EvalMode::QuotedSymbol)
                        )
                    })
                };
                // Dots capture is modeled as defusing, so its direct
                // arguments stay opaque when `...` is forwarded.
                let inherits_defusing = source == "..."
                    && if let Some(callee) = user_callee {
                        callee.params[target].defused
                    } else {
                        stub_callee.as_ref().is_some_and(|sig| {
                            matches!(
                                sig.eval.get(names[target]),
                                Some(EvalMode::DataMask | EvalMode::TidySelect)
                            )
                        })
                    };
                let inherits_injection = if let Some(callee) = user_callee {
                    callee.params[target].injection
                } else {
                    stub_callee
                        .as_ref()
                        .and_then(|sig| sig.injection.get(names[target]).copied())
                };
                if (inherits_quoting || inherits_defusing || inherits_injection.is_some())
                    && caller.params.iter().any(|param| param.name == *source)
                {
                    inherited.push((
                        call.caller.clone(),
                        source.clone(),
                        inherits_quoting,
                        inherits_defusing,
                        inherits_injection,
                    ));
                }
            }
        }

        // A validator such as `check_not_missing(col)` only tests whether
        // `col` was supplied, so the caller's first use is the next one.
        for ((caller, parameter), calls) in probes {
            // `f(col, col)` reaches two formals: skip the call only if both
            // are missing-only.
            let mut by_call: HashMap<usize, bool> = HashMap::new();
            for (start, only) in calls {
                *by_call.entry(start).or_insert(true) &= only;
            }
            let skipped: Vec<usize> = by_call
                .into_iter()
                .filter_map(|(start, only)| only.then_some(start))
                .collect();
            if let Some(function) = self.fn_table.functions.live_named(&caller)
                && !skipped.is_empty()
                && function
                    .params
                    .iter()
                    .any(|param| param.name == parameter && !param.defused)
                && collect::parameter_is_defused(
                    &function.body,
                    &parameter,
                    &skipped,
                    &self.user_stubs,
                )
            {
                inherited.push((caller, parameter, false, true, None));
            }
        }

        let table = Arc::make_mut(&mut self.fn_table);
        let mut changed = HashSet::new();
        for (caller, parameter, quoting, defused, injection) in inherited {
            let slot = table.functions[&caller].return_slot;
            if let Some(parameter) = table
                .functions
                .live_mut(&caller)
                .and_then(|function| function.params.iter_mut().find(|p| p.name == parameter))
                && inherit_nse_flags(parameter, quoting, defused, injection)
            {
                changed.insert(slot);
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ry_core::RParser;

    fn collected(source: &str) -> Checker {
        let file = RParser::new().unwrap().parse("fixpoint.R", source).unwrap();
        let mut checker = Checker::new("fixpoint.R");
        checker.collect_file_fns(&file);
        checker
    }

    // Full sweeps to convergence are an independent scheduling oracle.
    // Comparing complete signatures catches skipped metadata edges as well
    // as returns.
    fn full_sweep(checker: &mut Checker) {
        checker.discarding = true;
        let mut names: Vec<_> = checker.fn_table.functions.names().cloned().collect();
        names.sort_unstable();
        let methods = s3_evaluation_methods(&checker.fn_table);
        checker.uncomputed_returns = names
            .iter()
            .map(|name| checker.fn_table.functions[name].return_slot)
            .collect();
        for _ in 0..100 {
            let mut changed = false;
            for name in &names {
                *checker.refinement_reads.get_mut() = Some(Vec::new());
                let result = checker.refine_fn_return(name);
                let reads = checker.refinement_reads.get_mut().take().unwrap();
                let bottom = reads
                    .iter()
                    .any(|slot| checker.uncomputed_returns.contains(slot));
                if let Some(result) = result.or_else(|| (!bottom).then(RType::unknown)) {
                    changed |=
                        checker.store_return(checker.fn_table.functions[name].return_slot, result);
                }
            }
            changed |= !checker.propagate_s3_generic_evaluation(&methods).is_empty();
            changed |= !checker.propagate_forwarded_evaluation().is_empty();
            if !changed {
                // Returns still at bottom never produce a known value.
                if checker.uncomputed_returns.is_empty() {
                    checker.discarding = false;
                    return;
                }
                checker.uncomputed_returns.clear();
            }
        }
        panic!("full sweep did not converge");
    }

    fn compare(source: &str) -> (Checker, Checker) {
        let mut scheduled = collected(source);
        let mut swept = collected(source);
        scheduled.run_fixpoint();
        full_sweep(&mut swept);
        assert_eq!(scheduled.return_slots.0, swept.return_slots.0);
        for (name, function) in scheduled.fn_table.functions.live() {
            assert_eq!(
                function.params, swept.fn_table.functions[name].params,
                "{name}"
            );
        }
        (scheduled, swept)
    }

    #[test]
    fn stable_functions_are_not_refined_again() {
        let mut source = String::new();
        for index in 0..100 {
            source.push_str(&format!("stable{index} <- function() 1L\n"));
        }
        source.push_str("aa <- function() bb()\nbb <- function() cc()\ncc <- function() dd()\ndd <- function() 1L\n");
        let (scheduled, swept) = compare(&source);
        assert_eq!(scheduled.refinement_counts["stable0"], 1);
        assert_eq!(scheduled.refinement_counts["aa"], 2);
        let visits = |checker: &Checker| checker.refinement_counts.values().sum::<usize>();
        assert_eq!(visits(&scheduled), 107);
        assert_eq!(visits(&swept), 520);
    }

    #[test]
    fn scoped_refinement_finishes_metadata_outside_its_body_scope() {
        let mut checker = collected(
            "a <- function(x) b(x)\nb <- function(x) cc(x)\ncc <- function(x) substitute(x)\nstable <- function() 1L",
        );
        checker.run_fixpoint_scoped(Some(&HashSet::from(["stable".to_string()])));
        assert!(checker.fn_table.functions["a"].params[0].quoting);
        assert!(!checker.refinement_counts.contains_key("a"));
    }

    #[test]
    fn replacing_a_function_discards_its_old_forwarding() {
        let first = "capture <- function(x) substitute(x)\nf <- function(x) capture(x)\n";
        let second = "f <- function(x) x";
        let mut same_file = collected(&format!("{first}{second}"));
        same_file.run_fixpoint();
        assert!(!same_file.fn_table.functions["f"].params[0].quoting);

        let mut combined = collected(first);
        let replacement = collected(second);
        Arc::make_mut(&mut combined.fn_table).append_collected(
            &replacement.fn_table,
            Arc::make_mut(&mut combined.return_slots),
            &replacement.return_slots,
        );
        combined.run_fixpoint();
        assert!(!combined.fn_table.functions["f"].params[0].quoting);
    }

    #[test]
    fn deep_chains_converge_in_either_name_order() {
        for descending in [false, true] {
            let name = |index: usize| {
                let index = if descending { 20 - index } else { index };
                format!("f{index:02}")
            };
            let mut source = String::new();
            for index in 0..20 {
                source.push_str(&format!(
                    "{} <- function() {}()\n",
                    name(index),
                    name(index + 1)
                ));
            }
            source.push_str(&format!("{} <- function() 1L\n", name(20)));
            let (scheduled, _) = compare(&source);
            let top = &scheduled.fn_table.functions[&name(0)];
            assert_eq!(
                scheduled.return_slots.get(top.return_slot).mode,
                Mode::Integer
            );
            // One discovery visit, then one callee-first visit.
            assert!(
                scheduled
                    .refinement_counts
                    .values()
                    .all(|&count| count <= 2)
            );
        }
    }

    #[test]
    fn recursion_keeps_its_base_case() {
        let (scheduled, _) = compare(
            "f <- function(n) if (n == 0L) 'oops' else f(n - 1L)\n\
             g <- function(n) { if (n == 0L) return(1L); h(n - 1L) }\n\
             h <- function(n) g(n)\n\
             loop <- function() loop()\n\
             uses_loop <- function(x) if (x) loop() else 1L\n\
             count <- function(n) if (n == 0L) 0L else count(n - 1L) + 1L",
        );
        let returns = |name: &str| {
            scheduled
                .return_slots
                .get(scheduled.fn_table.functions[name].return_slot)
        };
        assert_eq!(returns("f").mode, Mode::Character);
        assert_eq!(returns("g").mode, Mode::Integer);
        assert_eq!(returns("h").mode, Mode::Integer);
        assert_eq!(returns("count").mode, Mode::Integer);
        // A component with no returning path leaves bottom as unknown.
        assert_eq!(returns("loop"), RType::unknown());
        assert_eq!(returns("uses_loop"), RType::unknown());
        assert!(scheduled.uncomputed_returns.is_empty());
    }

    #[test]
    fn non_converging_recursion_widens_to_unknown() {
        // Each round nests the column schema one level deeper.
        let mut checker = collected("grow <- function(x) if (x) list(a = grow(x)) else 1L");
        checker.run_fixpoint();
        let grow = &checker.fn_table.functions["grow"];
        assert_eq!(checker.return_slots.get(grow.return_slot), RType::unknown());
        assert_eq!(checker.refinement_counts["grow"], MAX_FIXPOINT_DEPTH);
    }

    #[test]
    fn metadata_callbacks_dispatch_and_cycles_match_full_sweeps() {
        for source in [
            "setClass('Widget', slots = c(value = 'numeric'))\nsetMethod('labels', signature('Widget'), function(object) zz_leaf())\naa <- function() labels(new('Widget'))\nzz_leaf <- function() 'ok'",
            "aa <- function() map_int(1L, function(x) 1L)\nzz <- function() library(purrr)",
            "a <- function(x) b(x)\nb <- function(x) cc(x)\ncc <- function(x) substitute(x)",
            "a <- function(...) b(...)\nb <- function(...) cc(...)\ncc <- function(...) dplyr::mutate(df, ...)",
            "a <- function(x) b(x)\nb <- function(x) cc(x)\ncc <- function(x) rlang::inject(x)",
            "a <- function() lapply(1:3, b)\nb <- function(x) cc()\ncc <- function() 1L",
            "a <- function() g(structure(1L, class = 'foo'))\ng <- function(x) UseMethod('g')\ng.foo <- function(x) z()\nz <- function() 1L",
            "a <- function(x) g(x)\ng <- function(x) UseMethod('g')\ng.foo <- function(x) z(x)\nz <- function(x) substitute(x)",
            "a <- function(x) b(x)\nb <- function(x) if (x) a(x) else 1L",
            "a <- function() b()()\nb <- function() function() cc()\ncc <- function() 1L",
            "a <- function() b(1L)\nb <- function(x) if (missing(x)) 1L else cc()\ncc <- function() 1L",
        ] {
            compare(source);
        }
    }

    #[test]
    fn missing_only_validator_call_is_not_a_first_use() {
        let (checker, _) = compare(
            "check <- function(x, arg = substitute(x), envir = environment()) {\n\
               if (missing(x)) stop(arg)\n\
             }\n\
             forces <- function(x) { if (missing(x)) stop(); x }\n\
             checked <- function(col) { check(col); substitute(col) }\n\
             forced <- function(col) { forces(col); substitute(col) }\n\
             unknown <- function(col) { validate(col); substitute(col) }\n\
             curried <- function(col) { check(col)(col); substitute(col) }\n\
             dispatch <- function(x) UseMethod(\"dispatch\")\n",
        );
        let param = |name: &str| &checker.fn_table.functions[name].params[0];
        assert!(param("check").missing_only && !param("forces").missing_only);
        assert!(!param("dispatch").missing_only);
        assert!(param("checked").defused);
        assert!(!param("forced").defused);
        assert!(!param("unknown").defused);
        assert!(!param("curried").defused);
    }
}
