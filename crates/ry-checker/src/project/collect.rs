use super::*;

impl Project {
    /// Pass 1: one collection walk per uncached file harvests its functions
    /// and its `library`/`require` attachments. Files are independent, so
    /// the walks fan out on rayon's pool. Results keep file order.
    pub(super) fn collect_uncached(&mut self) -> Vec<(String, CollectedFile)> {
        let collected: Vec<_> = self
            .files
            .par_iter()
            .filter(|(path, _)| !self.collected_files.contains_key(path))
            .map(|(path, file)| {
                let mut collector = Checker::new(path);
                collector.set_user_stubs(Arc::clone(&self.user_stubs));
                collector
                    .set_package_facts(self.package_facts.get(path).cloned().unwrap_or_default());
                collector.set_external_bindings(
                    self.external_bindings
                        .get(path)
                        .cloned()
                        .unwrap_or_default(),
                );
                collector
                    .set_imported_from(self.imported_from.get(path).cloned().unwrap_or_default());
                let crate::FileAttachments {
                    all_attached: loaded,
                    attachment_selections,
                    attach_order,
                    eager_attachments,
                } = collector.collect_file_fns(file);
                let (fn_table, return_slots) = collector.into_tables();
                let collected = CollectedFile {
                    fn_table,
                    return_slots,
                    loaded,
                    attachment_selections,
                    attach_order,
                    eager_attachments,
                };
                (path.clone(), collected)
            })
            .collect();
        for (path, collected) in &collected {
            self.file_known_vars
                .insert(path.clone(), collected.fn_table.known_vars.clone());
        }
        collected
    }

    pub(super) fn cached_in_order(&self) -> impl Iterator<Item = &CollectedFile> {
        self.files
            .iter()
            .map(|(path, _)| &self.collected_files[path])
    }

    /// Merge collections in file order, so a later file's same-named
    /// function replaces the earlier one's. Attachments in any file are
    /// unioned with the declared packages.
    #[allow(clippy::type_complexity)]
    pub(super) fn merge_collected<'a>(
        &self,
        collections: impl Iterator<Item = &'a CollectedFile>,
    ) -> (
        FnTable,
        ReturnSlots,
        HashSet<String>,
        HashMap<String, ry_workspace::AttachmentSelection>,
    ) {
        let mut fn_table = FnTable::default();
        let mut return_slots = ReturnSlots::default();
        let mut loaded = self.declared_loaded.clone();
        let mut loaded_selections = HashMap::new();
        for package in &self.declared_loaded {
            let selection = self
                .declared_loaded_selections
                .get(package)
                .cloned()
                .unwrap_or(ry_workspace::AttachmentSelection::All);
            loaded_selections.insert(package.clone(), selection);
        }
        for collected in collections {
            for package in &collected.loaded {
                loaded.insert(package.clone());
                let selection = collected
                    .attachment_selections
                    .get(package)
                    .cloned()
                    .unwrap_or(ry_workspace::AttachmentSelection::All);
                loaded_selections
                    .entry(package.clone())
                    .and_modify(|existing| *existing = existing.join(&selection))
                    .or_insert(selection);
            }
            fn_table.append_collected(
                &collected.fn_table,
                &mut return_slots,
                &collected.return_slots,
            );
        }
        loaded_selections
            .retain(|_, selection| *selection != ry_workspace::AttachmentSelection::All);
        fn_table.known_vars = self.pooled_known_vars();
        (fn_table, return_slots, loaded, loaded_selections)
    }

    pub(super) fn install_and_emit(
        &mut self,
        (fn_table, return_slots, loaded, loaded_selections): (
            FnTable,
            ReturnSlots,
            HashSet<String>,
            HashMap<String, ry_workspace::AttachmentSelection>,
        ),
    ) -> Vec<(String, Vec<Diagnostic>)> {
        for (path, _) in &self.files {
            self.file_called_fns.insert(
                path.clone(),
                self.collected_files[path]
                    .fn_table
                    .call_sites
                    .keys()
                    .cloned()
                    .collect(),
            );
        }
        self.loaded = loaded;
        self.loaded_selections = loaded_selections;
        self.fn_table = fn_table;
        self.return_slots = return_slots;
        self.refine_and_emit()
    }

    fn pooled_known_vars(&self) -> HashSet<String> {
        self.file_known_vars
            .values()
            .flat_map(|known_vars| known_vars.iter().cloned())
            .collect()
    }

    pub(super) fn source_package(&self, path: &str) -> Option<&str> {
        self.package_facts.get(path)?.source_package.as_deref()
    }

    /// Each package's [`NamespacePool`]. This relies on workspace discovery
    /// attaching `source_package` only to files under the package's `R/`
    /// directory (`is_package_r_file` in ry-workspace); a test or `inst/`
    /// file tagged with it would leak its bindings back into the namespace.
    pub(super) fn namespaces(&self) -> HashMap<String, NamespacePool> {
        let mut pools: HashMap<String, NamespacePool> = HashMap::new();
        for (path, _) in &self.files {
            if let Some(package) = self.source_package(path) {
                let pool = pools.entry(package.to_string()).or_default();
                let collected = &self.collected_files[path].fn_table;
                pool.known_vars.extend(collected.known_vars.iter().cloned());
                pool.superassigned
                    .extend(collected.superassigned.iter().cloned());
                pool.masks_return |= collected.known_vars.contains("return")
                    || collected.known_vars.contains("`return`")
                    || collected.superassigned.contains("return")
                    || collected.superassigned.contains("`return`")
                    || collected.capture_writes.names.contains("return")
                    || collected.capture_writes.names.contains("`return`");
            }
        }
        pools
    }
}
