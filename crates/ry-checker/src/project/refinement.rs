use super::*;

impl Project {
    pub(super) fn build_file_search_paths(&self) -> Arc<HashMap<String, crate::FileSearchPath>> {
        Arc::new(
            self.collected_files
                .iter()
                .map(|(path, collected)| {
                    let facts = self.package_facts.get(path);
                    let has_explicit_bare = self.bare_loaded.contains_key(path);
                    let bare_loaded = Arc::new(
                        self.bare_loaded
                            .get(path)
                            .cloned()
                            .unwrap_or_else(|| self.loaded.clone()),
                    );
                    let mut bare_selections = collected.attachment_selections.clone();
                    if let Some(facts) = facts {
                        for (package, selection) in &facts.pre_attached_selections {
                            bare_selections
                                .entry(package.clone())
                                .or_insert_with(|| selection.clone());
                        }
                    }
                    if !has_explicit_bare {
                        for (package, selection) in &self.loaded_selections {
                            bare_selections
                                .entry(package.clone())
                                .or_insert_with(|| selection.clone());
                        }
                    }
                    (
                        path.clone(),
                        crate::FileSearchPath {
                            bare_loaded,
                            bare_selections: Arc::new(bare_selections),
                            attach_order: collected.attach_order.clone(),
                            eager_attachments: collected.eager_attachments.clone(),
                            namespace_imports: facts
                                .and_then(|facts| facts.namespace_imports.clone()),
                            pre_attached: facts
                                .map(|facts| facts.pre_attached.clone())
                                .unwrap_or_default(),
                            pre_attached_selections: facts
                                .map(|facts| facts.pre_attached_selections.clone())
                                .unwrap_or_default(),
                            imported_from: self
                                .imported_from
                                .get(path)
                                .cloned()
                                .unwrap_or_default(),
                        },
                    )
                })
                .collect(),
        )
    }

    /// A pass-2 checker over `fn_table` that records refinement reads.
    fn refiner(
        &self,
        fn_table: FnTable,
        return_slots: ReturnSlots,
        box_modules: &Arc<crate::box_imports::BoxModules>,
    ) -> Checker {
        let mut refiner = Checker::with_tables("__project_pass2__", fn_table, return_slots);
        refiner.set_loaded(self.loaded.clone());
        refiner.set_shared_loaded_selections(Arc::new(self.loaded_selections.clone()));
        refiner.set_user_stubs(Arc::clone(&self.user_stubs));
        refiner.set_box_modules(Arc::clone(box_modules));
        // Fallback when a function has no recorded definition file: keep base
        // ahead of every attached package, the conservative pre-#933 order.
        refiner.set_package_facts(ry_workspace::PackageFacts {
            namespace_imports: Some(BTreeMap::new()),
            ..Default::default()
        });
        refiner.set_file_search_paths(self.build_file_search_paths());
        // Pass 2 has no per-file context. Without the registrations, a
        // package's own method for a stub generic (`group_by.tbl_lazy`)
        // would be read as the stub's default-receiver return.
        refiner.set_external_s3_methods(
            self.external_s3_methods
                .values()
                .flatten()
                .cloned()
                .collect(),
        );
        refiner.set_external_s3_method_functions(
            self.external_s3_method_functions
                .values()
                .flat_map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())))
                .collect(),
        );
        refiner.refinement_dependencies = Some(HashMap::new());
        refiner
    }

    /// Returns `(direct_seeds, full_scope)` for fixpoint refinement, or `None`
    /// for a full run. `direct_seeds` contains dirty-file definitions,
    /// removed/renamed definitions, and registered S3 methods; `full_scope`
    /// extends it with observed callers, including forwarding and S3 metadata
    /// dependencies.
    pub(super) fn compute_fixpoint_scope(&self) -> Option<(HashSet<String>, HashSet<String>)> {
        if !self.has_prev_emit || self.refinement_discovered_attachments {
            return None;
        }
        // Package signatures and export selections affect return types.
        if self
            .prev_loaded
            .as_ref()
            .is_some_and(|prev| prev != &self.loaded)
            || self
                .prev_loaded_selections
                .as_ref()
                .is_some_and(|prev| prev != &self.loaded_selections)
        {
            return None;
        }
        // A new callable can resolve an unknown callback or alias, and no
        // observed dependency records the earlier lookup miss.
        let prev = &self.prev_tables;
        if self.callable_names_changed()
            || prev.callable_vars != self.fn_table.callable_vars
            || prev.s4_inventory != *self.fn_table.functions.s4()
            || prev.s7_operators != self.fn_table.s7_operators.fingerprint()
            || prev.escaped_operator_names != self.fn_table.has_escaped_operator_names
            || prev.escaped_slot_names != self.fn_table.has_escaped_slot_names
            || prev.may_install_bindings != self.fn_table.may_install_bindings
            || prev.runtime_dispatch != self.fn_table.r6.runtime_dispatch
            || prev.arithmetic_method_uses
                != TableSnapshot::has_arithmetic_method_uses(&self.fn_table)
            || prev.members != self.fn_table.member_fingerprint()
            // A registration changes another file's method frame.
            || prev.registered_s3_methods != self.fn_table.registered_s3_methods
            || prev.s3_methods != TableSnapshot::s3_method_map(&self.fn_table)
        {
            return None;
        }
        if self.dirty_paths.is_empty() {
            return Some((HashSet::new(), HashSet::new()));
        }
        // Functions defined in dirty files, plus definitions removed or
        // renamed by those edits, seed the affected set.
        let mut seeds = self.invalidated_fns.clone();
        // Any file's write can withdraw a registered method's dispatch
        // bindings (#348).
        seeds.extend(
            self.fn_table
                .functions
                .names()
                .filter(|name| {
                    self.fn_table
                        .registered_s3_methods
                        .contains(crate::infer::semantic_argument_name(name))
                })
                .cloned(),
        );
        for dirty_path in &self.dirty_paths {
            if let Some(collected) = self.collected_files.get(dirty_path) {
                seeds.extend(collected.fn_table.functions.names().cloned());
            }
        }
        let full_scope = self.with_refinement_callers(seeds.clone());
        Some((seeds, full_scope))
    }

    fn with_refinement_callers(&self, mut affected: HashSet<String>) -> HashSet<String> {
        let methods = crate::fixpoint::s3_evaluation_methods(&self.fn_table);
        let mut callers: HashMap<&str, HashSet<&str>> = HashMap::new();
        for (caller, dependencies) in &self.refinement_dependencies {
            for dependency in dependencies {
                callers.entry(dependency).or_default().insert(caller);
            }
        }
        // Evaluation metadata is propagated outside the body read recorder.
        // Include these edges even before any quoting/injection is present.
        for call in &self.fn_table.forwarded_calls {
            if self
                .fn_table
                .functions
                .select(Callee::parse(&call.stub_callee))
                .is_some()
                && self.fn_table.functions.binds(&call.caller)
            {
                callers
                    .entry(&call.callee)
                    .or_default()
                    .insert(&call.caller);
            }
        }
        for (generic, methods) in &methods {
            for method in methods {
                callers.entry(method).or_default().insert(generic);
            }
        }
        let mut pending: Vec<_> = affected.iter().cloned().collect();
        while let Some(callee) = pending.pop() {
            for caller in callers.get(callee.as_str()).into_iter().flatten() {
                if affected.insert(caller.to_string()) {
                    pending.push(caller.to_string());
                }
            }
        }
        affected
    }

    fn callable_names_changed(&self) -> bool {
        self.fn_table.functions.len() != self.prev_fn_returns.len()
            || self
                .fn_table
                .functions
                .names()
                .any(|name| !self.prev_fn_returns.contains_key(name))
    }

    /// Whether a file reads or calls any affected function.
    fn file_depends_on(&self, path: &str, affected: &HashSet<String>) -> bool {
        self.file_called_fns
            .get(path)
            .into_iter()
            .chain(self.file_read_fns.get(path))
            .flatten()
            .any(|callee| affected.contains(callee))
    }

    /// Expand a set of changed callees through the cached reverse call graph.
    /// Syntactic calls and observed callable reads are collected per file,
    /// so every function in a dependent file is a conservative caller.
    /// Repeating to a fixpoint reaches callers in other files transitively.
    fn with_transitive_callers(&self, mut affected: HashSet<String>) -> HashSet<String> {
        let mut changed = true;
        while changed {
            changed = false;
            for (path, collected) in &self.collected_files {
                if !self.file_depends_on(path, &affected) {
                    continue;
                }
                for caller in collected.fn_table.functions.names() {
                    changed |= affected.insert(caller.clone());
                }
            }
        }
        affected
    }

    pub(super) fn build_box_modules(&self) -> Arc<crate::box_imports::BoxModules> {
        // Box overlays are keyed by physical identity. A native path keeps
        // a lossy display path from colliding with a distinct Unicode module;
        // unsaved buffers use their logical path.
        let mut box_sources = HashMap::new();
        if self.has_box_imports() {
            for path in &self.open_buffer_paths {
                if let Some(identity) = crate::box_imports::path_identity(Path::new(path)) {
                    box_sources.insert(identity, None);
                }
            }
            for (path, file) in &self.files {
                let path = file.native_path.as_deref().unwrap_or(Path::new(path));
                if let Some(identity) = crate::box_imports::path_identity(path) {
                    box_sources.insert(identity, Some(Arc::clone(file)));
                }
            }
        }
        Arc::new(crate::box_imports::BoxModules::new(box_sources))
    }

    pub(super) fn refine_and_emit(&mut self) -> Vec<(String, Vec<Diagnostic>)> {
        // Pass 2 and pass 3 share one module inventory per run.
        let box_modules = self.build_box_modules();
        // Pass 2. Compute the scope before moving the tables into the
        // refiner, because `fn_table` records S3 generic-to-method edges.
        let mut fixpoint_scope = self.compute_fixpoint_scope();
        let mut prev_degraded_use = if fixpoint_scope.is_none() {
            self.degraded_use.swap(false, Ordering::Relaxed)
        } else {
            self.degraded_use.load(Ordering::Relaxed)
        };
        let fn_table = std::mem::take(&mut self.fn_table);
        let return_slots = std::mem::take(&mut self.return_slots);
        let mut refiner = self.refiner(fn_table, return_slots, &box_modules);

        // Only a scoped run reuses the previous refined returns. A full run
        // starts from fresh collection, like a cold check, because old
        // metadata can belong to a replaced or shadowed definition and
        // recursive returns can preserve an old seed.
        let mut computed_signatures = if let Some((ref seeds, ref scope)) = fixpoint_scope {
            refiner.seed_return_types(&self.prev_fn_returns, seeds);
            refiner.seed_caller_visible_signatures(&self.prev_fn_signatures, scope);
            let prune = crate::fixpoint::PruneConfig {
                seeds,
                prev_returns: &self.prev_fn_returns,
                prev_signatures: &self.prev_fn_signatures,
                prev_dependencies: &self.refinement_dependencies,
            };
            refiner.run_fixpoint_with_pruning(Some(scope), Some(prune))
        } else {
            refiner.run_fixpoint_with_pruning(None, None)
        };
        let refiner_attachments_changed =
            *refiner.loaded != self.loaded || *refiner.loaded_selections != self.loaded_selections;
        if fixpoint_scope.is_some() && refiner_attachments_changed {
            // Alias-based library/require calls can change every bare lookup.
            // Rebuild from collection: widening the seeded scope could retain
            // stale recursive returns or argument evaluation metadata.
            #[cfg(test)]
            let attempted_counts = std::mem::take(&mut refiner.refinement_counts);
            let (table, slots, _, _) = self.merge_collected(self.cached_in_order());
            refiner = self.refiner(table, slots, &box_modules);
            prev_degraded_use |= self.degraded_use.swap(false, Ordering::Relaxed);
            computed_signatures = refiner.run_fixpoint_with_pruning(None, None);
            #[cfg(test)]
            for (name, count) in attempted_counts {
                *refiner.refinement_counts.entry(name).or_default() += count;
            }
            fixpoint_scope = None;
        }
        self.refinement_discovered_attachments =
            *refiner.loaded != self.loaded || *refiner.loaded_selections != self.loaded_selections;
        if fixpoint_scope.is_none() {
            self.refinement_dependencies.clear();
        }
        self.refinement_dependencies
            .extend(refiner.refinement_dependencies.take().unwrap());
        self.refinement_dependencies
            .retain(|name, _| refiner.fn_table.functions.binds(name));
        // Build complete CallerVisibleSignatures for every live function:
        // reuse cached entries from pruning and `prev_fn_signatures` for
        // functions outside the refinement scope, cloning `UserFn` lazily
        // only when computing a fresh signature.
        let current_signatures: HashMap<String, CallerVisibleSignature> = {
            let names: Vec<String> = refiner.fn_table.functions.names().cloned().collect();
            let scoped_set = fixpoint_scope.as_ref().map(|(_, scope)| scope);
            let mut sigs = HashMap::with_capacity(names.len());
            for name in names {
                if let Some(sig) = computed_signatures.remove(&name) {
                    sigs.insert(name, sig);
                } else if scoped_set.is_some_and(|scope| !scope.contains(&name))
                    && let Some(prev_sig) = self.prev_fn_signatures.get(&name)
                {
                    let mut sig = prev_sig.clone();
                    let params = &refiner.fn_table.functions[&name].params;
                    if sig.parameters != *params {
                        sig.parameters = params.clone();
                    }
                    sigs.insert(name, sig);
                } else {
                    let function = refiner.fn_table.functions[&name].clone();
                    sigs.insert(name, refiner.caller_visible_signature(&function));
                }
            }
            sigs
        };
        #[cfg(test)]
        {
            self.last_refinement_counts = std::mem::take(&mut refiner.refinement_counts);
        }
        let (fn_table, return_slots) = refiner.into_tables();
        self.fn_table = fn_table;
        self.return_slots = return_slots;

        // Re-emit only files whose diagnostics can have changed.
        let loaded_changed = self
            .prev_loaded
            .as_ref()
            .is_none_or(|prev| prev != &self.loaded)
            || self
                .prev_loaded_selections
                .as_ref()
                .is_none_or(|prev| prev != &self.loaded_selections);

        // Compute functions whose return type or complete caller-visible
        // signature changed. Snapshots are keyed by name because slot
        // indices shift when functions are inserted or removed.
        let directly_changed_fns: HashSet<String> = self
            .fn_table
            .functions
            .live()
            .filter_map(|(name, function)| {
                let current_return = self.return_slots.0.get(function.return_slot);
                let return_changed = self
                    .prev_fn_returns
                    .get(name)
                    .is_none_or(|previous| current_return != Some(previous));
                let signature_changed = self
                    .prev_fn_signatures
                    .get(name)
                    .is_none_or(|previous| current_signatures.get(name) != Some(previous));
                (return_changed || signature_changed).then(|| name.clone())
            })
            .collect();

        // Map changed S3 and S4 methods to their generic names so callers of
        // those generics re-emit without invalidating unrelated files.
        // Live entries in `invalidated_fns` were already compared above in
        // `directly_changed_fns`, so signature-stable body edits do not
        // re-emit callers; only removed/renamed definitions stay seeded.
        let mut changed_seeds: HashSet<String> = directly_changed_fns
            .iter()
            .cloned()
            .chain(
                self.invalidated_fns
                    .iter()
                    .filter(|name| !self.fn_table.functions.binds(name))
                    .cloned(),
            )
            .collect();
        if !directly_changed_fns.is_empty() {
            let mut s3_generics_by_slot: HashMap<usize, Vec<&str>> = HashMap::new();
            for ((generic, _), &slot) in &self.fn_table.s3_methods {
                s3_generics_by_slot
                    .entry(slot)
                    .or_default()
                    .push(generic.as_str());
            }
            for name in &directly_changed_fns {
                if let Some(function) = self.fn_table.functions.live_named(name)
                    && let Some(generics) = s3_generics_by_slot.get(&function.return_slot)
                {
                    for &generic in generics {
                        changed_seeds.insert(generic.to_string());
                    }
                }
            }
            for (generic, methods) in crate::fixpoint::s3_evaluation_methods(&self.fn_table) {
                if methods.iter().any(|m| directly_changed_fns.contains(m)) {
                    changed_seeds.insert(generic);
                }
            }
            for name in &directly_changed_fns {
                for generic in self.fn_table.functions.s4().generics_for_method(name) {
                    changed_seeds.insert(generic.to_string());
                }
            }
        }
        let changed_fns = self.with_transitive_callers(changed_seeds);

        let tables = TableSnapshot::of(&self.fn_table, self.namespaces());
        let mut must_emit: HashSet<&str> = if !self.has_prev_emit
            || loaded_changed
            || self.prev_tables != tables
            || self.callable_names_changed()
        {
            self.files.iter().map(|(p, _)| p.as_str()).collect()
        } else {
            let mut dirty: HashSet<&str> = self.dirty_paths.iter().map(|s| s.as_str()).collect();
            for (path, diags) in &self.diagnostics {
                if diags
                    .iter()
                    .any(|d| d.related.iter().any(|r| self.dirty_paths.contains(&r.path)))
                {
                    dirty.insert(path.as_str());
                }
            }
            for (path, _) in &self.files {
                if self.file_depends_on(path, &changed_fns) {
                    dirty.insert(path.as_str());
                }
            }
            dirty
        };
        for stale in &self.audit_stale_paths {
            must_emit.insert(stale.as_str());
        }

        // Pass 3. Each emitter shares the refined tables through an `Arc`.
        // Pass 3 never mutates them.
        let fn_table = Arc::new(std::mem::take(&mut self.fn_table));
        let package_known_vars = Arc::new(fn_table.known_vars.clone());
        let namespaces: HashMap<&str, SharedNamespacePool> = tables
            .namespaces
            .iter()
            .map(|(package, pool)| {
                let shared = (
                    Arc::new(pool.known_vars.clone()),
                    Arc::new(pool.superassigned.clone()),
                );
                (package.as_str(), shared)
            })
            .collect();
        let return_masked_packages: Arc<HashSet<String>> = Arc::new(
            tables
                .namespaces
                .iter()
                .filter(|(_, pool)| pool.masks_return)
                .map(|(package, _)| package.clone())
                .collect(),
        );
        let return_slots = Arc::new(std::mem::take(&mut self.return_slots));
        let loaded = Arc::new(std::mem::take(&mut self.loaded));
        let loaded_selections = Arc::new(std::mem::take(&mut self.loaded_selections));
        let user_stubs = Arc::clone(&self.user_stubs);
        let declarations = Arc::clone(&self.declarations);

        let emit_indices: Vec<usize> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, (path, _))| {
                let wanted = self.capture_references
                    || self.capture_opacity
                    || must_emit.contains(path.as_str());
                wanted
                    && self
                        .audit_emit_filter
                        .as_ref()
                        .is_none_or(|filter| filter.contains(path.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        let next_audit_stale_paths: HashSet<String> = match &self.audit_emit_filter {
            Some(filter) => self
                .files
                .iter()
                .filter(|(path, _)| {
                    must_emit.contains(path.as_str()) && !filter.contains(path.as_str())
                })
                .map(|(path, _)| path.clone())
                .collect(),
            None => HashSet::new(),
        };
        self.emit_count = emit_indices.len();
        // Only a full pass-2 + pass-3 run re-observes every degraded stub
        // read. On a partial run, keep any earlier degraded mark so unchanged
        // files still get cross-checked.
        if prev_degraded_use && (fixpoint_scope.is_some() || emit_indices.len() < self.files.len())
        {
            self.degraded_use.store(true, Ordering::Relaxed);
        }
        let capture_scopes = self.capture_scopes;
        let capture_references = self.capture_references;
        let capture_opacity = self.capture_opacity;

        let mut names_by_slot: HashMap<usize, Vec<&String>> = HashMap::new();
        for (name, function) in fn_table.functions.live() {
            names_by_slot
                .entry(function.return_slot)
                .or_default()
                .push(name);
        }
        let file_search_paths = self.build_file_search_paths();
        let per_file: Vec<FileEmission> = emit_indices
            .par_iter()
            .map(|&i| {
                let (path, file) = &self.files[i];
                let mut emitter = Checker::with_shared_tables(
                    path,
                    Arc::clone(&fn_table),
                    Arc::clone(&return_slots),
                );
                emitter.set_shared_declarations(Arc::clone(&declarations));
                let namespace = self
                    .source_package(path)
                    .and_then(|package| namespaces.get(package));
                emitter.set_shared_known_vars(Arc::clone(
                    namespace.map_or(&package_known_vars, |(known_vars, _)| known_vars),
                ));
                emitter.set_namespace_superassigned(
                    namespace.map(|(_, superassigned)| Arc::clone(superassigned)),
                );
                emitter.set_return_masked_packages(Arc::clone(&return_masked_packages));
                emitter.set_shared_loaded(Arc::clone(&loaded));
                emitter.set_shared_loaded_selections(Arc::clone(&loaded_selections));
                if let Some(bare) = self.bare_loaded.get(path) {
                    emitter.set_bare_loaded(bare.clone());
                } else {
                    // Direct Project users only have the declared set;
                    // CLI installs precise per-file paths above.
                    emitter.set_bare_loaded(loaded.as_ref().clone());
                    emitter.set_bare_selections(Arc::clone(&loaded_selections));
                }
                emitter.set_user_stubs(Arc::clone(&user_stubs));
                emitter.set_box_modules(Arc::clone(&box_modules));
                emitter.set_external_bindings(
                    self.external_bindings
                        .get(path)
                        .cloned()
                        .unwrap_or_default(),
                );
                emitter
                    .set_package_facts(self.package_facts.get(path).cloned().unwrap_or_default());
                emitter
                    .set_imported_from(self.imported_from.get(path).cloned().unwrap_or_default());
                emitter.set_file_search_paths(Arc::clone(&file_search_paths));
                emitter.set_external_s3_methods(
                    self.external_s3_methods
                        .get(path)
                        .cloned()
                        .unwrap_or_default(),
                );
                emitter.set_external_s3_method_functions(
                    self.external_s3_method_functions
                        .get(path)
                        .cloned()
                        .unwrap_or_default(),
                );
                emitter
                    .set_load_bindings(self.load_bindings.get(path).cloned().unwrap_or_default());
                if capture_scopes {
                    emitter.enable_scope_capture();
                }
                if capture_references {
                    emitter.enable_reference_capture();
                }
                if capture_opacity {
                    emitter.enable_opacity_capture();
                }
                *emitter.refinement_reads.get_mut() = Some(Vec::new());
                emitter.emit_diagnostics(file);
                let read_slots: HashSet<_> = emitter
                    .refinement_reads
                    .get_mut()
                    .take()
                    .unwrap()
                    .into_iter()
                    .collect();
                let read_fns = read_slots
                    .iter()
                    .filter_map(|slot| names_by_slot.get(slot))
                    .flatten()
                    .map(|name| (*name).clone())
                    .collect();
                let records = emitter.take_scope_records();
                let references = emitter.take_reference_facts();
                let opacity = emitter.take_opacity(&file.stmts);
                FileEmission {
                    index: i,
                    path: path.clone(),
                    diagnostics: emitter.take_diagnostics(),
                    declaration_findings: emitter.take_declaration_findings(),
                    scopes: records,
                    references,
                    opacity,
                    read_fns,
                }
            })
            .collect();

        // Every emitter is dropped, so `unwrap_or_clone` does not clone.
        self.fn_table = Arc::unwrap_or_clone(fn_table);
        self.return_slots = Arc::unwrap_or_clone(return_slots);
        self.loaded = Arc::unwrap_or_clone(loaded);
        self.loaded_selections = Arc::unwrap_or_clone(loaded_selections);

        let mut per_file = per_file;
        for emission in &mut per_file {
            self.file_read_fns.insert(
                emission.path.clone(),
                std::mem::take(&mut emission.read_fns),
            );
        }
        if capture_scopes {
            self.scope_records = per_file
                .iter_mut()
                .map(|emission| (emission.path.clone(), std::mem::take(&mut emission.scopes)))
                .collect();
        }

        if capture_opacity {
            self.opacity = per_file
                .iter_mut()
                .filter_map(|emission| Some((emission.path.clone(), emission.opacity.take()?)))
                .collect();
        }

        if capture_references {
            self.reference_facts = per_file
                .iter_mut()
                .map(|emission| {
                    (
                        emission.path.clone(),
                        std::mem::take(&mut emission.references),
                    )
                })
                .collect();
        }

        // Files outside the emit set reuse their previous results, looked
        // up by path: repeated linear scans would make an unchanged project
        // check quadratic in its file count. A path added twice shares one
        // cache entry, so its second copy falls back to empty results.
        let mut cached_diagnostics: HashMap<_, _> =
            std::mem::take(&mut self.diagnostics).into_iter().collect();
        let mut cached_findings: HashMap<_, _> = std::mem::take(&mut self.declaration_findings)
            .into_iter()
            .collect();
        // `per_file` follows `emit_indices`, which is in file order.
        let mut emitted = per_file.into_iter().peekable();
        let (result, declaration_findings): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .enumerate()
            .map(|(index, (path, _))| {
                let (diagnostics, findings) =
                    match emitted.next_if(|emission| emission.index == index) {
                        Some(emission) => (emission.diagnostics, emission.declaration_findings),
                        None => (
                            cached_diagnostics.remove(path).unwrap_or_default(),
                            cached_findings.remove(path).unwrap_or_default(),
                        ),
                    };
                ((path.clone(), diagnostics), (path.clone(), findings))
            })
            .unzip();
        self.declaration_findings = declaration_findings;

        self.prev_loaded = Some(self.loaded.clone());
        self.prev_loaded_selections = Some(self.loaded_selections.clone());
        self.has_prev_emit = true;
        self.prev_tables = tables;
        self.prev_fn_returns = self
            .fn_table
            .functions
            .live()
            .map(|(name, uf)| (name.clone(), self.return_slots.get(uf.return_slot)))
            .collect();
        self.prev_fn_signatures = current_signatures;
        self.dirty_paths.clear();
        self.audit_stale_paths = next_audit_stale_paths;
        self.invalidated_fns.clear();
        self.reordered = false;

        self.diagnostics = result.clone();
        result
    }
}
