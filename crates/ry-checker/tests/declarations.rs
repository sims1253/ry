//! Declaration checking through real `#|` typehint source where that adapter
//! can express the contract, and through hand-built records for vocabulary
//! no adapter produces (storage modes, unions, variadics, return constraints,
//! checked defaults, provider conflicts, and evidence kinds).

use std::path::Path;

use ry_checker::{Checker, DeclarationFindingKind, Project};
use ry_config::config::ScopedPaths;
use ry_core::ast::{Expr, Stmt};
use ry_core::declarations::{
    AssignmentSemantics, AtomicMode, DeclarationRecord, DeclarationSource, DeclarationTarget,
    DeclaredParameter, DeclaredSignature, EvaluationSemantics, EvidenceUse, ParameterForm,
    SupplyStatus, Translation, TypeExpr,
};
use ry_core::types::Mode;
use ry_core::{RParser, SourceFile, Span};

fn parse(path: &str, source: &str) -> SourceFile {
    RParser::new().unwrap().parse(path, source).unwrap()
}

fn new_project(files: &[&SourceFile], records: &[DeclarationRecord]) -> Project {
    let mut project = Project::new();
    for file in files {
        project.add_file(file.path.clone(), (*file).clone());
    }
    project.set_declaration_records(records.to_vec());
    project
}

fn named_function_span(file: &SourceFile, name: &str) -> Span {
    file.stmts
        .iter()
        .find_map(|statement| match statement {
            Stmt::Assign {
                target: Expr::Ident { name: bound, .. },
                value: Expr::Function { span, .. },
                ..
            } if bound == name => Some(*span),
            _ => None,
        })
        .expect("fixture has named top-level function")
}

fn record(
    file: &SourceFile,
    function: &str,
    parameter: (&str, AtomicMode, SupplyStatus),
    return_mode: Option<AtomicMode>,
) -> DeclarationRecord {
    let span = named_function_span(file, function);
    DeclarationRecord {
        source: DeclarationSource {
            provider: "structured-test".into(),
            provider_version: Some("1".into()),
            path: "structured-test-input".into(),
            span: Span::default(),
            raw: "structured test record".into(),
            target: DeclarationTarget {
                path: file.path.clone(),
                definition: span,
                display_name: Some(function.into()),
            },
        },
        translation: Translation::Exact(DeclaredSignature {
            parameters: vec![DeclaredParameter {
                name: parameter.0.into(),
                form: ParameterForm::Ordinary,
                supplied: parameter.2,
                evaluation: EvaluationSemantics::Promise,
                constraint: Some(TypeExpr::atomic(parameter.1)),
            }],
            return_constraint: return_mode.map(TypeExpr::atomic),
            assignment: AssignmentSemantics::EntryOnly,
        }),
        evidence: EvidenceUse::AdoptedContract,
        assumptions: vec![],
    }
}

/// Check `source` with its `#|` comments adopted, as `annotations.typehint` does.
fn check_adopted(path: &str, source: &str) -> (SourceFile, Checker) {
    let file = parse(path, source);
    let mut checker = Checker::new(&file.path);
    checker.set_declaration_records(adopted_records(&file));
    checker.check(&file);
    (file, checker)
}

fn adopted_records(file: &SourceFile) -> Vec<DeclarationRecord> {
    let scope = ScopedPaths::new(Path::new("."), &["**".into()]).unwrap();
    let records = ry_checker::typehint::read_records(file, &scope);
    // A misattached or untranslated annotation would make "no mismatch"
    // expectations pass vacuously.
    assert!(
        !records.is_empty()
            && records
                .iter()
                .all(|record| matches!(record.translation, Translation::Exact(_))),
        "{} must adopt exact typehint contracts: {records:?}",
        file.path
    );
    records
}

fn kinds(checker: &Checker) -> Vec<DeclarationFindingKind> {
    checker
        .declaration_findings()
        .iter()
        .map(|finding| finding.kind)
        .collect()
}

fn mismatch_sources<'a>(checker: &Checker, file: &'a SourceFile) -> Vec<&'a str> {
    checker
        .declaration_findings()
        .iter()
        .filter(|finding| finding.kind == DeclarationFindingKind::Mismatch)
        .map(|finding| &file.source[finding.span.start..finding.span.end])
        .collect()
}

#[test]
fn captured_helper_effects_do_not_borrow_caller_local_proofs() {
    for (setup, body, local) in [
        (
            "h <- function() get(\"assign\")(\"f\", function(x) x, envir = .GlobalEnv)",
            "h()",
            "h <- function() 1L",
        ),
        (
            "h <- function() get(\"assign\")(\"f\", function(x) x, envir = .GlobalEnv)",
            "h()",
            "pure <- function() 1L; h <- pure",
        ),
        (
            "makeActiveBinding(\"h\", function() { get(\"assign\")(\"f\", function(x) x, envir = .GlobalEnv); 1L }, .GlobalEnv)",
            "h",
            "h <- function() 1L",
        ),
        (
            "makeActiveBinding(\"h\", function() { get(\"assign\")(\"f\", function(x) x, envir = .GlobalEnv); 1L }, .GlobalEnv)",
            "h",
            "pure <- function() 1L; h <- pure",
        ),
    ] {
        let source = format!(
            "f <- function(x) {{\n  #| x integer\n  x\n}}\n{setup}\ng <- function() {{ {body} }}\nouter <- function() {{ {local}; g(); f(\"bad\") }}\nouter()\n"
        );
        let (file, checker) = check_adopted("captured-helper-scope.R", &source);
        assert!(
            mismatch_sources(&checker, &file).is_empty(),
            "setup: {setup}, caller local: {local}, findings: {:?}",
            checker.declaration_findings()
        );
    }
}

#[test]
fn unadopted_records_preserve_ordinary_local_function_diagnostics() {
    let file = parse(
        "unadopted-effects.R",
        "f <- function(x) x\nouter <- function() { g <- function() c(TRUE, FALSE); base::identity(1L); if (g()) 1L }\nouter()\n",
    );
    let baseline = Checker::new(&file.path).check(&file).to_vec();
    assert!(baseline.iter().any(|diagnostic| diagnostic.code == "RY002"));
    for evidence in [
        EvidenceUse::DocumentationCandidate,
        EvidenceUse::RuntimeGuard,
    ] {
        let mut declaration = record(
            &file,
            "f",
            ("x", AtomicMode::Integer, SupplyStatus::Required),
            None,
        );
        declaration.evidence = evidence;
        let mut checker = Checker::new(&file.path);
        checker.set_declaration_records(vec![declaration.clone()]);
        assert_eq!(checker.check(&file), baseline, "evidence: {evidence:?}");
        assert_eq!(checker.declaration_records(), &[declaration]);
        assert!(checker.declaration_findings().is_empty());
    }
}

#[test]
fn global_helper_project_proofs_respect_unknown_current_bindings() {
    let (file, checker) = check_adopted(
        "unknown-global-helper-binding.R",
        r#"h <- function() 1L
get("assign")("h", function() get("assign")("f", function(x) x, envir = .GlobalEnv), envir = .GlobalEnv)
f <- function(x) {
  #| x integer
  x
}
g <- function() h()
g()
f("bad")
"#,
    );
    assert!(
        mismatch_sources(&checker, &file).is_empty(),
        "findings: {:?}",
        checker.declaration_findings()
    );
}

#[test]
fn captured_helper_project_proofs_respect_unknown_current_bindings() {
    let (file, checker) = check_adopted(
        "unknown-helper-binding.R",
        r#"f <- function(x) x
h <- function() 1L
outer <- function() {
    get("assign")("h", function() get("assign")("f", function(x) x, envir = parent.env(environment())), envir = .GlobalEnv)
    f <- function(x) {
        #| x integer
        x
    }
    g <- function() h()
    g()
    f("bad")
}
outer()
"#,
    );
    assert!(
        mismatch_sources(&checker, &file).is_empty(),
        "findings: {:?}",
        checker.declaration_findings()
    );
}

#[test]
fn adopted_entry_and_return_are_independent_and_rebinding_is_ordinary() {
    let file = parse(
        "entry.R",
        "f <- function(x) { x <- \"rebound\"; x }\ng <- function(x) { x }\nh <- function(x) { \"result\" }\n",
    );
    let mut checker = Checker::new(&file.path);
    checker.enable_scope_capture();
    checker.set_declaration_records(vec![
        record(
            &file,
            "f",
            ("x", AtomicMode::Integer, SupplyStatus::Required),
            None,
        ),
        record(
            &file,
            "g",
            ("x", AtomicMode::Integer, SupplyStatus::Required),
            Some(AtomicMode::Integer),
        ),
        record(
            &file,
            "h",
            ("x", AtomicMode::Integer, SupplyStatus::Required),
            Some(AtomicMode::Integer),
        ),
    ]);
    checker.check(&file);
    let scopes = checker.take_scope_records();
    let rebound = scopes
        .iter()
        .find(|scope| scope.name.as_deref() == Some("f"))
        .unwrap();
    assert_eq!(rebound.scope.bindings["x"].mode, Mode::Character);
    let adopted = scopes
        .iter()
        .find(|scope| scope.name.as_deref() == Some("g"))
        .unwrap();
    assert_eq!(adopted.scope.bindings["x"].mode, Mode::Integer);
    // `g`'s independent return is unknown; its declaration cannot prove
    // itself correct or incorrect. `h`'s literal return is a proven clash.
    let findings = checker.declaration_findings();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, DeclarationFindingKind::Mismatch);
    assert!(findings[0].message.contains("return of `h`"));
}

#[test]
fn call_matching_respects_names_defaults_missing_and_dots() {
    let file = parse(
        "calls.R",
        "f <- function(longname, ..., y = 2L) { longname }\nf(long = \"bad\")\nf(1L, y = \"bad\")\nf(y = 2L, longname = 1L)\nf(1L, extra = \"anything\")\nf(, y = 2L)\n",
    );
    let mut declaration = record(
        &file,
        "f",
        ("longname", AtomicMode::Integer, SupplyStatus::Required),
        None,
    );
    let Translation::Exact(signature) = &mut declaration.translation else {
        unreachable!();
    };
    signature.parameters.push(DeclaredParameter {
        name: "...".into(),
        form: ParameterForm::Variadic,
        supplied: SupplyStatus::Unknown,
        evaluation: EvaluationSemantics::Promise,
        constraint: Some(TypeExpr::atomic(AtomicMode::Integer)),
    });
    signature.parameters.push(DeclaredParameter {
        name: "y".into(),
        form: ParameterForm::Ordinary,
        supplied: SupplyStatus::Defaulted,
        evaluation: EvaluationSemantics::Promise,
        constraint: Some(TypeExpr::atomic(AtomicMode::Integer)),
    });
    let mut checker = Checker::new(&file.path);
    checker.enable_scope_capture();
    checker.set_declaration_records(vec![declaration]);
    checker.check(&file);
    let function_scope = checker
        .take_scope_records()
        .into_iter()
        .find(|record| record.name.as_deref() == Some("f"))
        .unwrap();
    assert_eq!(function_scope.scope.bindings["y"].mode, Mode::Integer);
    assert!(
        function_scope
            .scope
            .default_parameter_bindings
            .contains("y")
    );
    let findings = checker.declaration_findings();
    assert_eq!(
        findings
            .iter()
            .filter(|finding| finding.kind == DeclarationFindingKind::Mismatch)
            .count(),
        2
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("longname"))
    );
    assert!(
        findings
            .iter()
            .any(|finding| finding.message.contains("formal `y`"))
    );
    assert!(findings.iter().any(|finding| {
        finding.kind == DeclarationFindingKind::Partial && finding.message.contains("variadic")
    }));
}

#[test]
fn default_mismatch_is_separate_from_omission_and_known_call_mismatch() {
    let file = parse(
        "defaults.R",
        "f <- function(x = \"wrong\") { x }\nf()\nf(1L)\nf(\"wrong\")\n",
    );
    let mut checker = Checker::new(&file.path);
    checker.set_declaration_records(vec![record(
        &file,
        "f",
        ("x", AtomicMode::Integer, SupplyStatus::Defaulted),
        None,
    )]);
    checker.check(&file);
    let mismatches: Vec<_> = checker
        .declaration_findings()
        .iter()
        .filter(|finding| finding.kind == DeclarationFindingKind::Mismatch)
        .collect();
    assert_eq!(mismatches.len(), 2);
    assert!(
        mismatches
            .iter()
            .any(|finding| finding.message.contains("default for `x`"))
    );
    assert!(
        mismatches
            .iter()
            .any(|finding| finding.message.contains("formal `x`"))
    );
}

/// The public view a CLI or editor check shows for a plainly annotated
/// function: one RY114 for the bad actual and no per-formal RY115 notes.
#[test]
fn plain_annotated_function_reports_only_its_bad_actual() {
    let file = parse(
        "plain.R",
        "f <- function(x, y = 1L) {\n  #| x integer\n  #| y integer\n  x\n}\nf(1L)\nf(\"bad\", y = 2L)\n",
    );
    let mut project = new_project(&[&file], &adopted_records(&file));
    let mut diagnostics = project.check();
    ry_checker::append_declaration_diagnostics(&mut diagnostics, project.declaration_findings());
    let shown = diagnostics
        .iter()
        .flat_map(|(_, diagnostics)| diagnostics)
        .map(|diagnostic| {
            (
                diagnostic.code,
                &file.source[diagnostic.span.start..diagnostic.span.end],
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(shown, vec![("RY114", "\"bad\"")]);
}

#[test]
fn supplied_only_constraint_checks_only_explicit_actuals() {
    let (file, checker) = check_adopted(
        "supplied-only.R",
        "f <- function(x = \"default\") {\n  #| x integer\n  x\n}\nf()\nf(1L)\nf(\"wrong\")\n",
    );
    // The omitted default is not a supplied actual, and a supplied-only
    // constraint establishes no body type, which is not an incomplete check.
    assert_eq!(kinds(&checker), vec![DeclarationFindingKind::Mismatch]);
    assert_eq!(mismatch_sources(&checker, &file), vec!["\"wrong\""]);
}

#[test]
fn authored_default_is_checked_even_when_every_call_supplies_a_valid_actual() {
    let file = parse(
        "default-all-supplied.R",
        "f <- function(x = \"wrong\") { x }\nf(1L)\n",
    );
    let mut checker = Checker::new(&file.path);
    checker.set_declaration_records(vec![record(
        &file,
        "f",
        ("x", AtomicMode::Integer, SupplyStatus::Defaulted),
        None,
    )]);
    checker.check(&file);
    assert_eq!(kinds(&checker), vec![DeclarationFindingKind::Mismatch]);
    assert!(
        checker.declaration_findings()[0]
            .message
            .contains("default for `x`")
    );
}

#[test]
fn eager_top_level_call_never_borrows_a_later_same_name_contract() {
    let (file, checker) = check_adopted(
        "top-level-order.R",
        "f <- function(x) { x }\nf(\"text\")\nf <- function(x) {\n  #| x integer\n  x\n}\nf(\"text\")\n",
    );
    assert_eq!(kinds(&checker), vec![DeclarationFindingKind::Mismatch]);
    let after = file.source.rfind("f(\"text\")").unwrap();
    assert!(checker.declaration_findings()[0].span.start >= after);
}

#[test]
fn sequential_top_level_literals_keep_each_adopted_call_contract() {
    for (second, both) in [
        ("f <- function(x) { x }", false),
        ("f <- function(x) {\n  #| x character\n  x\n}", true),
    ] {
        let source =
            format!("f <- function(x) {{\n  #| x integer\n  x\n}}\nf(\"bad\")\n{second}\nf(1L)\n");
        let (file, checker) = check_adopted("sequential-top.R", &source);
        let first_call = file.source.find("f(\"bad\")").unwrap() + "f(".len();
        let second_call = file.source.find("f(1L)").unwrap() + "f(".len();
        let calls = checker
            .declaration_findings()
            .iter()
            .filter(|finding| finding.kind == DeclarationFindingKind::Mismatch)
            .map(|finding| finding.span.start)
            .collect::<Vec<_>>();
        let expected = if both {
            vec![first_call, second_call]
        } else {
            vec![first_call]
        };
        assert_eq!(calls, expected, "{source}");
    }
}

#[test]
fn sequential_nested_literals_keep_each_adopted_call_contract() {
    for (second, both) in [
        ("inner <- function(x) { x }", false),
        (
            "inner <- function(x) {\n    #| x character\n    x\n  }",
            true,
        ),
    ] {
        let source = format!(
            "outer <- function() {{\n  inner <- function(x) {{\n    #| x integer\n    x\n  }}\n  inner(\"bad\")\n  {second}\n  inner(1L)\n}}\nouter()\n"
        );
        let (file, checker) = check_adopted("sequential-nested.R", &source);
        let first_call = file.source.find("inner(\"bad\")").unwrap() + "inner(".len();
        let second_call = file.source.find("inner(1L)").unwrap() + "inner(".len();
        let calls = checker
            .declaration_findings()
            .iter()
            .filter(|finding| finding.kind == DeclarationFindingKind::Mismatch)
            .map(|finding| finding.span.start)
            .collect::<Vec<_>>();
        let expected = if both {
            vec![first_call, second_call]
        } else {
            vec![first_call]
        };
        assert_eq!(calls, expected, "{source}");
    }
}

#[test]
fn function_position_skips_nested_nonfunction_but_not_same_environment_overwrite() {
    let (_, nested) = check_adopted(
        "nested-nonfunction.R",
        "f <- function(x) {\n  #| x integer\n  x\n}\nouter <- function() { f <- 1L; f(\"bad\") }\nouter()\n",
    );
    assert_eq!(kinds(&nested), vec![DeclarationFindingKind::Mismatch]);

    let (_, overwritten) = check_adopted(
        "same-environment.R",
        "f <- function(x) {\n  #| x integer\n  x\n}\nf <- 1L\nf(\"bad\")\n",
    );
    assert!(!kinds(&overwritten).contains(&DeclarationFindingKind::Mismatch));

    for shadow in [
        "f <- function(x) { x }",
        "f <- if (flag) function(x) { x } else 1L",
    ] {
        let source = format!(
            "f <- function(x) {{\n  #| x integer\n  x\n}}\nouter <- function(flag) {{ {shadow}; f(\"bad\") }}\nouter(TRUE)\n"
        );
        let (_, checker) = check_adopted("possible-local-shadow.R", &source);
        assert!(
            !kinds(&checker).contains(&DeclarationFindingKind::Mismatch),
            "shadow: {shadow}, findings: {:?}",
            checker.declaration_findings()
        );
    }
}

#[test]
fn deferred_body_cannot_use_a_captured_global_literal_after_global_rebinding() {
    for replacement in ["f <- function(x) { x }", "f <- 1L"] {
        let source = format!(
            "f <- function(x) {{\n  #| x integer\n  x\n}}\nouter <- function() {{ f(\"bad\") }}\n{replacement}\nouter()\n"
        );
        let (_, checker) = check_adopted("deferred-global-rebind.R", &source);
        assert!(
            !kinds(&checker).contains(&DeclarationFindingKind::Mismatch),
            "replacement: {replacement}, findings: {:?}",
            checker.declaration_findings()
        );
    }
}

#[test]
fn nested_closure_reads_live_enclosing_environment() {
    for (rebind, expected) in [
        ("f <- function(x) { x }", vec![]),
        ("", vec![DeclarationFindingKind::Mismatch]),
    ] {
        let source = format!(
            "outer <- function() {{\n  f <- function(x) {{\n    #| x integer\n    x\n  }}\n  inner <- function() {{ f(\"bad\") }}\n  {rebind}\n  inner()\n}}\nouter()\n"
        );
        let (_, checker) = check_adopted("nested-environment.R", &source);
        assert_eq!(kinds(&checker), expected, "rebind: {rebind}");
    }
}

#[test]
fn captured_global_contract_is_invalidated_by_executed_write_positions() {
    for write in [
        "invisible(f <- function(x) { x })",
        "if ({ f <- function(x) { x }; TRUE }) 1L",
        "for (f in list(function(x) { x })) 1L",
        "(f <- function(x) { x })",
        "{ f <- function(x) { x } }",
    ] {
        let source = format!(
            "f <- function(x) {{\n  #| x integer\n  x\n}}\nouter <- function() {{ f(\"bad\") }}\n{write}\nouter()\n"
        );
        let (_, checker) = check_adopted("capture-write-positions.R", &source);
        assert!(
            !kinds(&checker).contains(&DeclarationFindingKind::Mismatch),
            "write: {write}, findings: {:?}",
            checker.declaration_findings()
        );
    }
}
