#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use ry_checker::{Diagnostic, Project};
use ry_config::Config;
use ry_core::RParser;
use ry_typeshed::Typeshed;

pub fn check_files_in(
    root: &Path,
    subdir: &str,
    config: &Config,
    user_stubs: &BTreeMap<String, Typeshed>,
    files: &[(&str, &str)],
) -> Vec<(String, Diagnostic)> {
    let mut parser = RParser::new().unwrap();
    let parsed: Vec<_> = files
        .iter()
        .map(|(name, source)| {
            let path = root.join(subdir).join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, source).unwrap();
            (
                path.to_string_lossy().into_owned(),
                parser.parse(path.to_str().unwrap(), source).unwrap(),
            )
        })
        .collect();
    let context = ry_workspace::resolve_workspace_context(
        root,
        config,
        parsed.iter().map(|(_, file)| file).collect(),
        user_stubs,
    )
    .unwrap();
    let mut project = Project::new();
    for (path, file) in parsed {
        project.add_file(path, file);
    }
    if !user_stubs.is_empty() {
        project.set_user_stubs(Arc::new(user_stubs.clone()));
    }
    ry_checker::frontend::set_workspace_context(&mut project, context);
    project
        .check()
        .into_iter()
        .flat_map(|(path, diagnostics)| {
            diagnostics
                .into_iter()
                .map(move |diagnostic| (path.clone(), diagnostic))
        })
        .collect()
}

pub fn check_temp_package(
    description: &str,
    namespace: Option<&str>,
    files: &[(&str, &str)],
) -> Vec<Diagnostic> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("R")).unwrap();
    std::fs::write(dir.path().join("DESCRIPTION"), description).unwrap();
    if let Some(namespace) = namespace {
        std::fs::write(dir.path().join("NAMESPACE"), namespace).unwrap();
    }
    check_files_in(dir.path(), "R", &Config::default(), &BTreeMap::new(), files)
        .into_iter()
        .map(|(_, diagnostic)| diagnostic)
        .collect()
}
