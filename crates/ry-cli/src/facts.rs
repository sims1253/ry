//! Versioned scope-exit evidence. This module exports the checker's snapshots;
//! it never reconstructs flow state or resolves references by spelling.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use miette::{IntoDiagnostic, Result};
use ry_checker::{ScopeRecord, ScopeRecordKind};
use ry_core::{SourceFile, Span};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{check, dump, facts_types, pipeline};

fn format_sha256(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity("sha256:".len() + digest.len() * 2);
    text.push_str("sha256:");
    for &byte in digest {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    text
}

fn digest(bytes: &[u8]) -> String {
    format_sha256(&Sha256::digest(bytes))
}

fn executable_digest() -> Result<String> {
    let mut file =
        std::fs::File::open(std::env::current_exe().into_diagnostic()?).into_diagnostic()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer).into_diagnostic()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format_sha256(&hasher.finalize()))
}

fn json_digest(value: &Value) -> String {
    digest(&serde_json::to_vec(value).expect("JSON values serialize"))
}

fn utf8_path(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| miette::miette!("dump-facts requires UTF-8 paths: {}", path.display()))
}

fn file_identity(path: &Path) -> Result<String> {
    let path = ry_config::canonical_path(path).into_diagnostic()?;
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| miette::miette!("dump-facts requires UTF-8 file paths: {}", path.display()))
}

fn sorted_sets<K: Ord + Clone + serde::Serialize, V: Ord + Clone + serde::Serialize>(
    map: &HashMap<K, std::collections::HashSet<V>>,
) -> Value {
    let sorted: BTreeMap<_, BTreeSet<_>> = map
        .iter()
        .map(|(key, values)| (key.clone(), values.iter().cloned().collect()))
        .collect();
    json!(sorted)
}

/// Hash exactly the environment supplied to Project, including the static
/// installed-package and serialized-data inventories the resolver consumed.
fn workspace_value(workspace: &ry_workspace::WorkspaceContext) -> Value {
    let loads: BTreeMap<_, _> = workspace
        .load_bindings
        .iter()
        .map(|(path, values)| (path, sorted_sets(values)))
        .collect();
    let package_facts: BTreeMap<_, _> = workspace
        .package_facts
        .iter()
        .map(|(path, facts)| {
            let prefixes: BTreeSet<_> = facts.native_routine_prefixes.iter().collect();
            let value = json!({
                "native_routine_prefixes": prefixes,
                "native_registration": facts.native_registration,
                "base_before_search_path": facts.base_before_search_path,
                "namespace_imports": facts.namespace_imports,
                "pre_attached": facts.pre_attached,
                "rcpp_modules": facts.rcpp_modules.as_ref(),
            });
            (path, value)
        })
        .collect();
    json!({
        "attached_packages": workspace.attached_packages.iter().collect::<BTreeSet<_>>(),
        "bare_bindings": sorted_sets(&workspace.bare_bindings),
        "external_bindings": sorted_sets(&workspace.external_bindings),
        "package_facts": package_facts,
        "imported_bindings": workspace.imported_bindings,
        "s3_methods": sorted_sets(&workspace.s3_methods),
        "load_bindings": loads,
        // #811: a drifted embedded stub is checked degraded.
        "degraded_stubs": workspace.stub_drift.iter().map(|(package, drift)| {
            (package, json!({"installed": drift.installed, "audited": drift.audited}))
        }).collect::<BTreeMap<_, _>>(),
        "package_collate": workspace.package_collate.as_ref().map(|collate| &collate.files),
    })
}

fn custom_typeshed_value(stubs: &BTreeMap<String, ry_typeshed::Typeshed>) -> Value {
    let mut packages = BTreeMap::new();
    for (name, stub) in stubs {
        // JSON object keys cannot encode the (generic, class) pair.
        let mut serializable = stub.clone();
        serializable.s3_methods.clear();
        let mut value = json!(serializable);
        value["s3_methods"] = json!(
            stub.s3_methods
                .iter()
                .map(|((generic, class), signature)| {
                    json!({"generic": generic, "class": class, "signature": signature})
                })
                .collect::<Vec<_>>()
        );
        packages.insert(name, value);
    }
    json!(packages)
}

pub(crate) fn source_span(source: &str, span: Span) -> Value {
    if span.start > span.end
        || span.end > source.len()
        || !source.is_char_boundary(span.start)
        || !source.is_char_boundary(span.end)
    {
        return Value::Null;
    }
    let position = |offset| {
        let before = &source[..offset];
        let line_start = before.rfind('\n').map_or(0, |index| index + 1);
        [
            before.bytes().filter(|byte| *byte == b'\n').count() + 1,
            source[line_start..offset].chars().count() + 1,
        ]
    };
    json!({
        "bytes": [span.start, span.end],
        "start": position(span.start),
        "end": position(span.end),
    })
}

/// [`source_span`] for many spans of one source: line starts are indexed
/// once instead of rescanning from the file start for each span.
pub(crate) struct SourceSpans<'s> {
    source: &'s str,
    line_starts: Vec<usize>,
}

impl<'s> SourceSpans<'s> {
    pub(crate) fn new(source: &'s str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self {
            source,
            line_starts,
        }
    }

    /// `span` as `{bytes, start, end}`, with 1-based lines and character
    /// columns; `null` when it does not fit the source.
    pub(crate) fn span(&self, span: Span) -> Value {
        let source = self.source;
        if span.start > span.end
            || span.end > source.len()
            || !source.is_char_boundary(span.start)
            || !source.is_char_boundary(span.end)
        {
            return Value::Null;
        }
        let position = |offset: usize| {
            let line = self.line_starts.partition_point(|start| *start <= offset);
            let line_start = self.line_starts[line - 1];
            [line, source[line_start..offset].chars().count() + 1]
        };
        json!({
            "bytes": [span.start, span.end],
            "start": position(span.start),
            "end": position(span.end),
        })
    }
}

fn scope_kind(kind: ScopeRecordKind) -> &'static str {
    match kind {
        ScopeRecordKind::Top => "top",
        ScopeRecordKind::Function => "function",
    }
}

fn export_scopes(file: &SourceFile, mut records: Vec<ScopeRecord>) -> Vec<Value> {
    records.sort_by_key(|record| (record.span.start, record.span.end, scope_kind(record.kind)));
    records.dedup_by(|a, b| a.kind == b.kind && a.span == b.span);
    let mut function_locals = HashMap::new();
    dump::index_scope_bodies(&file.stmts, &mut function_locals);
    let mut top_locals = HashMap::new();
    dump::collect_local_bindings(&file.stmts, &mut top_locals);
    let empty_locals = HashMap::new();
    let mut scopes = Vec::new();
    for record in records {
        let locals = match record.kind {
            ScopeRecordKind::Top => &top_locals,
            ScopeRecordKind::Function => function_locals
                .get(&record.span.start)
                .unwrap_or(&empty_locals),
        };
        let mut bindings = Vec::new();
        for (name, ty) in &record.scope.bindings {
            let parameter = record.params.iter().find(|(param, _)| param == name);
            let (kind, site_kind, site) = if let Some((_, span)) =
                parameter.filter(|_| record.scope.parameter_bindings.contains(name))
            {
                ("param", "formal", Some(*span))
            } else if let Some(span) = locals.get(name) {
                ("local", "first_assignment", Some(*span))
            } else {
                // Scope does not track provenance for every insertion.
                // assign() can shadow inherited or imported names without
                // leaving an AST assignment site in this scope.
                ("unclassified", "unavailable", None)
            };
            let span = site
                .filter(|span| span.start < span.end)
                .map(|span| source_span(&file.source, span))
                .unwrap_or(Value::Null);
            let callee_alias = record
                .scope
                .function_aliases
                .get(name)
                .map(|target| json!({"target": target, "resolution": "not_established"}));
            bindings.push(json!({
                "name": name,
                "kind": kind,
                "snapshot_kind": "scope_exit",
                "type": facts_types::export_type(ty),
                "declaration": {
                    "kind": if span.is_null() { "unavailable" } else { site_kind },
                    "span": span,
                    "defines_final_value": "not_established",
                },
                "origin": {
                    "callee_alias": callee_alias,
                    "list_derived": record.scope.list_origin_bindings.contains(name),
                    "default_parameter_derived": record.scope.default_parameter_bindings.contains(name),
                },
            }));
        }
        bindings.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        scopes.push(json!({
            "kind": scope_kind(record.kind),
            "name": record.name,
            "snapshot_kind": "scope_exit",
            "span": if record.kind == ScopeRecordKind::Top ||
                (record.span.start < record.span.end && function_locals.contains_key(&record.span.start)) {
                source_span(&file.source, record.span)
            } else { Value::Null },
            "data_mask_unknown": record.scope.data_mask_unknown,
            "search_path_unknown": record.scope.search_path_unknown,
            "bindings": bindings,
        }));
    }
    scopes
}

fn export_references(file: &SourceFile, facts: ry_checker::ReferenceFacts) -> (Value, Value) {
    use ry_checker::{ReferenceDefinitionKind, ReferenceResolution};
    let definitions: Vec<_> = facts
        .definitions
        .into_iter()
        .map(|definition| {
            json!({
                "id": definition.id.0,
                "name": definition.name,
                "kind": match definition.kind {
                    ReferenceDefinitionKind::Assignment => "assignment",
                    ReferenceDefinitionKind::Formal => "formal",
                },
                "scope_span": source_span(&file.source, definition.scope_span),
                "span": source_span(&file.source, definition.span),
            })
        })
        .collect();
    let references: Vec<_> = facts.references.into_iter().map(|reference| json!({
        "name": reference.name,
        "span": source_span(&file.source, reference.span),
        "snapshot_kind": "reference",
        "resolution_status": match reference.resolution {
            ReferenceResolution::Resolved => "resolved",
            ReferenceResolution::Ambiguous => "ambiguous",
            ReferenceResolution::Unresolved => "unresolved",
            ReferenceResolution::Unsupported => "unsupported",
        },
        "definition_id": reference.definition.map(|id| id.0),
        "type_at_reference": reference.type_at_reference.as_ref().map(facts_types::export_type),
        "reason": reference.reason,
        "blocker": reference.blocker.map(|blocker| json!({
            "kind": blocker.kind,
            "cause": blocker.cause,
            "span": blocker.span.map(|span| source_span(&file.source, span)),
            "scope_span": source_span(&file.source, blocker.scope_span),
        })),
    })).collect();
    (json!(definitions), json!(references))
}

pub(crate) fn run_dump_facts(
    files: Vec<PathBuf>,
    project_root: Option<PathBuf>,
    format: &str,
    references: bool,
    annotations: bool,
    opacity: bool,
) -> Result<ExitCode> {
    if format != "json" {
        return Err(miette::miette!(
            "unknown --format `{format}`; only `json` is supported"
        ));
    }
    let search_start = files.first().cloned().unwrap_or_else(|| PathBuf::from("."));
    let (config_root, cfg) = match pipeline::discover_config(&search_start) {
        Ok(found) => found,
        Err(code) => return Ok(code),
    };
    let mut paths = Vec::new();
    let mut truncations = Vec::new();
    for root in &files {
        utf8_path(root)?;
        if !root.exists() {
            return Err(miette::miette!(
                "{}: no such file or directory",
                root.display()
            ));
        }
        let mut found = ry_workspace::discover_r_files(
            root,
            config_root.as_deref(),
            &cfg,
            cfg.check_test_fixtures,
        );
        if let Some((first_path, first_error)) = found.read_errors.first() {
            for (path, error) in &found.read_errors[1..] {
                crate::eprintln_safe!("ry: {}: {error}", path.display());
            }
            return Err(miette::miette!(
                "{}: dump-facts cannot export a complete file set after a directory read error: {first_error}",
                first_path.display()
            ));
        }
        if found.truncated.max_files_hit {
            return Err(miette::miette!(
                "{}: dump-facts cannot export a deterministic file set after max-files truncation; increase index.max-files or narrow the input",
                root.display()
            ));
        }
        found.truncated.oversized_files.sort();
        found.truncated.depth_pruned_dirs.sort();
        if found.truncated.any_hit() {
            check::report_truncation(&found.truncated, root);
            truncations.push(json!({
                "root": file_identity(root)?,
                "max_files_hit": found.truncated.max_files_hit,
                "oversized_files": found.truncated.oversized_files.iter().map(|(path, size)| {
                    Ok((utf8_path(path)?, size))
                }).collect::<Result<Vec<_>>>()?,
                "depth_pruned_dirs": found.truncated.depth_pruned_dirs.iter().map(|path| utf8_path(path)).collect::<Result<Vec<_>>>()?,
            }));
        }
        paths.extend(found.files);
    }
    pipeline::sort_and_deduplicate_paths(&mut paths);
    for path in &paths {
        utf8_path(path)?;
    }
    let parsed = pipeline::parse_files(&paths, None, |_, _| pipeline::FailureAction::Abort)
        .map_err(|failure| miette::miette!("{}: {}", failure.path.display(), failure.error))?;
    let mut sources = BTreeMap::new();
    let mut canonical_files = BTreeSet::new();
    for file in &parsed {
        if let Some(issue) = file.input_issues.first() {
            return Err(miette::miette!(
                "{}: dump-facts cannot export a report after an uncertain input boundary ({}: {})",
                file.path,
                issue.code,
                issue.message
            ));
        }
        // Deliberately keyed on `parse_errors` only: a recovered tree's
        // node shapes are partly invented, so its facts would be
        // fiction, while `syntax_violations` (native-pipe RHS shapes R
        // rejects) still lower to a real tree whose facts are sound.
        if !file.parse_errors.is_empty() {
            return Err(miette::miette!(
                "{}: dump-facts cannot export facts from source with syntax errors",
                file.path
            ));
        }
        // The shared parser accepts Latin-1. Facts must splice the original
        // bytes, so reject transcoded or concurrently modified input.
        let bytes = std::fs::read(&file.path).into_diagnostic()?;
        if bytes != file.source.as_bytes() {
            return Err(miette::miette!(
                "{}: dump-facts requires unchanged UTF-8 source; input is non-UTF-8 or changed while reading",
                file.path
            ));
        }
        let identity = file_identity(Path::new(&file.path))?;
        if !canonical_files.insert(identity.clone()) {
            return Err(miette::miette!(
                "dump-facts received the same physical file through multiple paths: {identity}"
            ));
        }
        sources.insert(
            file.path.clone(),
            json!({
                "path": identity,
                "source_hash": digest(&bytes),
            }),
        );
    }
    let user_stubs = pipeline::load_user_stubs(&cfg.typeshed);
    let groups = pipeline::resolve_groups(
        &parsed,
        &cfg,
        &user_stubs,
        &[project_root.as_deref(), config_root.as_deref()],
    )?;
    let build =
        json!({"version": env!("CARGO_PKG_VERSION"), "executable_hash": executable_digest()?});
    let configuration = json!({
        "root": config_root.as_deref().map(file_identity).transpose()?,
        "effective": cfg,
        // Every profile is anchored at the config root.
        "environment_roots": cfg.environments.iter().map(|_| &cfg.root).collect::<Vec<_>>(),
    });
    let typeshed = json!({
        "bundled_source": ry_typeshed::SOURCE,
        "bundled_build_hash": build["executable_hash"],
        "custom_hash": json_digest(&custom_typeshed_value(&user_stubs)),
        "custom_packages": user_stubs.keys().collect::<Vec<_>>(),
    });
    let mut contexts = Vec::new();
    let mut exported = Vec::new();
    for group in groups {
        let script_entrypoint = pipeline::script_entrypoint_for_group(&group, &cfg);
        let is_script_entrypoint = script_entrypoint.is_some();
        let input = pipeline::CheckInput::new(
            &parsed,
            &group.indices,
            &user_stubs,
            group.context,
            script_entrypoint,
        );
        let workspace = input.workspace.clone();
        let mut context_sources: Vec<_> = input
            .files
            .iter()
            .map(|(path, _)| sources[path].clone())
            .collect();
        context_sources.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        let group_source_ids: BTreeSet<String> = context_sources
            .iter()
            .filter_map(|s| s["path"].as_str().map(str::to_string))
            .collect();
        let builtin_environments: BTreeMap<_, _> = input
            .files
            .iter()
            .map(|(path, _)| {
                (
                    sources[path]["path"].as_str().expect("canonical path"),
                    ry_checker::builtin_environment_bindings(path),
                )
            })
            .collect();
        let imported = workspace.imported_bindings.clone();
        let group_files = input.files.clone();
        let records = if annotations {
            let files = group_files
                .iter()
                .map(|(_, file)| Arc::clone(file))
                .collect::<Vec<_>>();
            let adopted = pipeline::adopted_records(&files, &cfg);
            if let Some(diagnostic) = adopted.diagnostics.first() {
                // A declined attachment must not look like a complete, empty
                // annotation snapshot. Records with invalid or unsupported
                // clauses remain exportable with their explicit status.
                return Err(miette::miette!(
                    "{}: dump-facts cannot export annotations: {}: {}",
                    diagnostic.path,
                    diagnostic.code,
                    diagnostic.message
                ));
            }
            adopted.records
        } else {
            Vec::new()
        };
        let facts = pipeline::check_project_with_facts_capture(
            input,
            pipeline::CaptureOptions {
                references,
                opacity,
            },
            records.clone(),
        );
        let mut context = json!({
            "builtin_environments": builtin_environments,
            "root": file_identity(&group.resolution_root)?,
            "build": build,
            "config_hash": json_digest(&configuration),
            "typeshed": typeshed,
            "sources": context_sources,
            "workspace_hash": json_digest(&workspace_value(&workspace)),
            "degraded_scopes": workspace.degraded_scopes.iter().map(|(path, reason)| {
                Ok((utf8_path(path)?, reason.description()))
            }).collect::<Result<Vec<_>>>()?,
        });
        if is_script_entrypoint {
            let mut script_sources = Vec::new();
            for dep in &facts.script_sourced_paths {
                let id = file_identity(dep).unwrap_or_else(|_| dep.to_string_lossy().into_owned());
                if group_source_ids.contains(&id) {
                    continue;
                }
                let entry = match std::fs::metadata(dep)
                    .ok()
                    .filter(std::fs::Metadata::is_file)
                    .and_then(|_| std::fs::File::open(dep).ok())
                    .and_then(|handle| {
                        let mut bytes = Vec::new();
                        std::io::Read::read_to_end(
                            &mut std::io::Read::take(handle, 8 * 1024 * 1024 + 1),
                            &mut bytes,
                        )
                        .ok()
                        .filter(|_| bytes.len() <= 8 * 1024 * 1024)
                        .map(|_| bytes)
                    }) {
                    Some(bytes) => json!({
                        "path": id,
                        "source_hash": digest(&bytes),
                    }),
                    None => json!({
                        "path": id,
                        "missing": true,
                    }),
                };
                script_sources.push(entry);
            }
            script_sources.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            context["script_sources"] = Value::Array(script_sources);
        }
        let context_id = json_digest(&context);
        contexts.push(json!({"id": context_id, "inputs": context}));
        let mut opacity_captures: HashMap<_, _> = facts.opacity.into_iter().collect();
        let mut captures: HashMap<_, _> = facts.scopes.into_iter().collect();
        let mut reference_captures: HashMap<_, _> = facts.references.into_iter().collect();
        for (path, file) in group_files {
            if builtin_environments[sources[&path]["path"].as_str().expect("canonical path")]
                != ry_checker::builtin_environment_bindings(&path)
            {
                return Err(miette::miette!(
                    "{path}: built-in environment changed during analysis; retry dump-facts"
                ));
            }
            let scope_records = captures.remove(&path).unwrap_or_default();
            let mut exported_file = json!({
                "path": sources[&path]["path"],
                "source_hash": sources[&path]["source_hash"],
                "context_id": context_id,
                "scopes": export_scopes(&file, scope_records),
                "imports": imported.get(&path).map_or_default(|imports| imports.iter().collect::<BTreeMap<_,_>>()),
            });
            if references {
                let facts = reference_captures.remove(&path).unwrap_or_default();
                let (definitions, reference_records) = export_references(&file, facts);
                exported_file["definitions"] = definitions;
                exported_file["references"] = reference_records;
            }
            if opacity {
                let facts = opacity_captures.remove(&path).unwrap_or_default();
                exported_file["opacity"] = crate::opacity::export_file(&file.source, &facts);
            }
            if annotations {
                let attached = records
                    .iter()
                    .filter(|record| record.source.path == path)
                    .cloned()
                    .collect::<Vec<_>>();
                exported_file["annotations"] =
                    crate::facts_declarations::export_records(&file, &attached)
                        .map_err(|error| miette::miette!("{}: {error}", file.path))?;
            }
            exported.push(exported_file);
        }
    }
    exported.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    contexts.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    truncations.sort_by_key(Value::to_string);
    let schema_version = if annotations {
        3
    } else if references || opacity {
        2
    } else {
        1
    };
    let mut result = json!({
        "schema_version": schema_version,
        "producer": build,
        "coordinates": {"encoding": "utf-8", "bytes": "zero_based_half_open", "line_column": "one_based_unicode_scalar", "tab_width": 1},
        "configuration": configuration,
        "contexts": contexts,
        "discovery": {"complete": truncations.is_empty(), "truncations": truncations},
        "files": exported,
    });
    // Schema 1 is frozen; every later schema shares one root shape and the
    // flags only toggle the capabilities and per-file content they enable.
    if schema_version == 1 {
        result["snapshot_kind"] = json!("scope_exit");
    } else {
        result["scope_snapshot_kind"] = json!("scope_exit");
        result["capabilities"] = json!({
            "scope_snapshots": true,
            "reference_facts": references.then_some("same_file_ordered_prefix"),
            "reference_coverage": references.then_some("partial"),
        });
        if opacity {
            result["capabilities"]["opacity_statistics"] = json!("call_results");
        }
    }
    if annotations {
        result["annotation_snapshot_kind"] = json!("adopted_source_records");
        result["capabilities"]["annotation_records"] = json!("typehint_0.1.0_static_subset");
    }
    crate::output::writeln_stdout(&serde_json::to_string_pretty(&result).into_diagnostic()?)?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_facts_keep_their_versioned_text_encoding() {
        assert_eq!(
            super::digest(b""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            super::digest(b"abc"),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    use super::*;
    use ry_checker::Scope;
    use ry_core::{RParser, RType};

    #[test]
    fn synthetic_spans_and_scope_uncertainty_remain_explicit() {
        let file = RParser::new()
            .unwrap()
            .parse("sample.R", "x <- 1L\n")
            .unwrap();
        let mut scope = Scope::default();
        scope.data_mask_unknown = true;
        scope.search_path_unknown = true;
        scope.bindings.insert("synthetic".into(), RType::unknown());
        scope.parameter_bindings.insert("synthetic".into());
        let record = ScopeRecord {
            kind: ScopeRecordKind::Function,
            name: None,
            span: Span::default(),
            params: vec![("synthetic".into(), Span::default())],
            scope,
        };
        let output = export_scopes(&file, vec![record]);
        assert!(output[0]["span"].is_null());
        assert_eq!(output[0]["data_mask_unknown"], true);
        assert_eq!(output[0]["search_path_unknown"], true);
        let declaration = &output[0]["bindings"][0]["declaration"];
        assert_eq!(declaration["kind"], "unavailable");
        assert!(declaration["span"].is_null());
    }

    #[test]
    fn invalid_byte_boundaries_never_become_source_spans() {
        assert!(source_span("é", Span::new(1, 2, 0, 1)).is_null());
        assert!(source_span("x", Span::new(0, 2, 0, 0)).is_null());
        assert!(source_span("x", Span::new(1, 0, 0, 1)).is_null());
        assert_eq!(
            source_span("é", Span::new(0, 2, 0, 0))["end"],
            json!([1, 2])
        );
    }

    #[test]
    fn indexed_spans_match_source_span() {
        let source = "a <- 1\nnaïve <- f(x)\n\n  g()\n";
        let spans = SourceSpans::new(source);
        for start in 0..=source.len() {
            for end in start.saturating_sub(1)..=source.len() + 1 {
                let span = Span::new(start, end, 0, 0);
                assert_eq!(
                    spans.span(span),
                    source_span(source, span),
                    "{start}..{end}"
                );
            }
        }
    }
}
