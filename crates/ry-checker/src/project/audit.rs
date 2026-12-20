use super::*;

impl Project {
    /// Drift (#811) only ever removes findings. A degraded stub knows less,
    /// and knowing less can still surface a finding: a precise audited type
    /// can prove code dead (after an assertion it fails, in a branch it
    /// rules out), and an unknown type cannot. So once a degraded mark was
    /// read, check the same inputs with the audited stubs and keep only
    /// the findings both checks report, at the lower confidence.
    pub(super) fn keep_audited_findings(
        &mut self,
        diagnostics: Vec<(String, Vec<Diagnostic>)>,
    ) -> Vec<(String, Vec<Diagnostic>)> {
        if !self.degraded_use.load(Ordering::Relaxed) {
            self.audit_twin = None;
            self.audit_emit_count = 0;
            return diagnostics;
        }
        // Only paths that actually produced a diagnostic or declaration
        // finding need cross-checking against audited stubs: keeping a subset
        // of an empty set is always empty, so clean projects pay zero audit
        // twin cost even when broad stubs such as `base` are degraded (#994).
        let needed_paths: HashSet<String> = diagnostics
            .iter()
            .filter(|(_, all)| !all.is_empty())
            .map(|(path, _)| path.clone())
            .chain(
                self.declaration_findings
                    .iter()
                    .filter(|(_, findings)| !findings.is_empty())
                    .map(|(path, _)| path.clone()),
            )
            .collect();
        if needed_paths.is_empty() {
            self.audit_emit_count = 0;
            return diagnostics;
        }
        let collect_declaration_keys = |findings: &[(String, Vec<DeclarationFinding>)]| {
            findings
                .iter()
                .flat_map(|(_, findings)| findings)
                .map(|finding| {
                    (
                        finding.path.clone(),
                        finding.kind,
                        finding.span.start,
                        finding.span.end,
                    )
                })
                .collect::<HashSet<_>>()
        };
        let (audited_diagnostics, audited_declarations, audit_emitted) =
            match self.audit_twin.as_deref_mut() {
                Some(audit) => {
                    audit.audit_emit_filter = Some(needed_paths);
                    let diags = audit.check_incremental_effective();
                    let decls = collect_declaration_keys(&audit.declaration_findings);
                    (diags, decls, audit.emit_count)
                }
                None => {
                    let mut audit = Box::new(self.build_audit_twin());
                    audit.audit_emit_filter = Some(needed_paths);
                    let diags = audit.check_effective();
                    let decls = collect_declaration_keys(&audit.declaration_findings);
                    let emitted = audit.emit_count;
                    self.audit_twin = Some(audit);
                    (diags, decls, emitted)
                }
            };
        self.audit_emit_count = audit_emitted;
        let mut audited: HashMap<(String, &'static str, usize, usize), crate::Confidence> =
            HashMap::new();
        for diagnostic in audited_diagnostics.into_iter().flat_map(|(_, all)| all) {
            let key = (
                diagnostic.path,
                diagnostic.code,
                diagnostic.span.start,
                diagnostic.span.end,
            );
            let confidence = audited.entry(key).or_insert(diagnostic.confidence);
            *confidence = (*confidence).max(diagnostic.confidence);
        }
        for (_, findings) in &mut self.declaration_findings {
            findings.retain(|finding| {
                audited_declarations.contains(&(
                    finding.path.clone(),
                    finding.kind,
                    finding.span.start,
                    finding.span.end,
                ))
            });
        }
        diagnostics
            .into_iter()
            .map(|(path, all)| {
                let kept = all
                    .into_iter()
                    .filter_map(|mut diagnostic| {
                        let key = (
                            diagnostic.path.clone(),
                            diagnostic.code,
                            diagnostic.span.start,
                            diagnostic.span.end,
                        );
                        let audited = audited.get(&key)?;
                        diagnostic.confidence = diagnostic.confidence.min(*audited);
                        Some(diagnostic)
                    })
                    .collect();
                (path, kept)
            })
            .collect()
    }

    /// A fresh project over this one's inputs with the configured stubs
    /// alone, as if nothing had drifted.
    fn build_audit_twin(&self) -> Project {
        Project {
            files: self.files.clone(),
            declarations: Arc::clone(&self.declarations),
            loaded: self.declared_loaded.clone(),
            loaded_selections: self.declared_loaded_selections.clone(),
            declared_loaded: self.declared_loaded.clone(),
            declared_loaded_selections: self.declared_loaded_selections.clone(),
            bare_loaded: self.bare_loaded.clone(),
            external_bindings: self.external_bindings.clone(),
            package_facts: self.package_facts.clone(),
            imported_from: self.imported_from.clone(),
            external_s3_methods: self.external_s3_methods.clone(),
            external_s3_method_functions: self.external_s3_method_functions.clone(),
            load_bindings: self.load_bindings.clone(),
            user_stubs: Arc::clone(&self.configured_stubs),
            configured_stubs: Arc::clone(&self.configured_stubs),
            open_buffer_paths: self.open_buffer_paths.clone(),
            script_entrypoint: self.script_entrypoint.clone(),
            ..Project::default()
        }
    }
}
